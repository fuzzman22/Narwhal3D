// SPDX-License-Identifier: GPL-3.0-or-later
//! Dependency-free native file and confirmation dialogs behind a bounded C ABI.

#[cfg(any(windows, test))]
mod default_extension;
#[cfg(test)]
mod dialog_regressions;
#[cfg(any(windows, test))]
mod dialog_start;
#[cfg(target_os = "linux")]
mod fonts;
pub use narwhal_platform_host as host;
#[cfg(target_os = "linux")]
mod portal;

use std::collections::VecDeque;
#[cfg(any(windows, target_os = "macos"))]
use std::ffi::c_void;
use std::mem::{align_of, size_of};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::slice;
use std::str;
#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub const ABI_VERSION: u32 = 1;
pub const STATUS_OK: i32 = 0;
pub const STATUS_CANCEL: i32 = 1;
pub const STATUS_UNAVAILABLE: i32 = 2;
pub const STATUS_ERROR: i32 = 3;

const ERROR_NONE: u32 = 0;
const ERROR_INVALID_ARGUMENT: u32 = 1;
const ERROR_LIMIT_EXCEEDED: u32 = 2;
const ERROR_INVALID_UTF8: u32 = 3;
const ERROR_EMBEDDED_NUL: u32 = 4;
#[cfg(windows)]
const ERROR_INVALID_WINDOW: u32 = 5;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
const ERROR_SYSTEM: u32 = 6;
const ERROR_INVALID_TOKEN: u32 = 7;
#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
const ERROR_PENDING_FULL: u32 = 8;
#[cfg(windows)]
const ERROR_INVALID_PATH_ENCODING: u32 = 9;
const ERROR_PANIC: u32 = 10;

pub const DIALOG_OPEN: u32 = 1;
pub const DIALOG_SAVE: u32 = 2;
pub const CHOICE_NONE: u32 = 0;
pub const CHOICE_YES: u32 = 1;
pub const CHOICE_NO: u32 = 2;
pub const CHOICE_CANCEL: u32 = 3;

const MAX_TITLE_BYTES: usize = 4 * 1024;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_START_PATH_BYTES: usize = 128 * 1024;
const MAX_FILTERS: usize = 64;
const MAX_FILTER_FIELD_BYTES: usize = 4 * 1024;
const MAX_FILTER_UTF16_UNITS: usize = 64 * 1024;
const MAX_OUTPUT_BYTES: usize = 512 * 1024;
#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
const MAX_PENDING_RESULTS: usize = 32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NarwhalUtf8Slice {
    pub data: *const u8,
    pub length: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NarwhalFilterPairV1 {
    pub struct_size: u32,
    pub abi_version: u32,
    pub description: NarwhalUtf8Slice,
    pub glob: NarwhalUtf8Slice,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NarwhalFileDialogRequestV1 {
    pub struct_size: u32,
    pub abi_version: u32,
    pub dialog_kind: u32,
    pub reserved: u32,
    pub owner_window: usize,
    pub title: NarwhalUtf8Slice,
    pub start_path: NarwhalUtf8Slice,
    pub filters: *const NarwhalFilterPairV1,
    pub filter_count: usize,
    pub output: *mut u8,
    pub output_capacity: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NarwhalDialogResultV1 {
    pub struct_size: u32,
    pub abi_version: u32,
    pub status: i32,
    pub error_code: u32,
    pub system_error: u32,
    pub selected_filter_index: u32,
    pub required_capacity: usize,
    pub written_length: usize,
    pub retry_token: u64,
}

impl NarwhalDialogResultV1 {
    fn new() -> Self {
        Self {
            struct_size: size_of::<Self>() as u32,
            abi_version: ABI_VERSION,
            status: STATUS_ERROR,
            error_code: ERROR_INVALID_ARGUMENT,
            system_error: 0,
            selected_filter_index: 0,
            required_capacity: 0,
            written_length: 0,
            retry_token: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NarwhalMessageBoxRequestV1 {
    pub struct_size: u32,
    pub abi_version: u32,
    pub reserved0: u32,
    pub reserved1: u32,
    pub owner_window: usize,
    pub title: NarwhalUtf8Slice,
    pub message: NarwhalUtf8Slice,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NarwhalMessageBoxResultV1 {
    pub struct_size: u32,
    pub abi_version: u32,
    pub status: i32,
    pub choice: u32,
    pub error_code: u32,
    pub system_error: u32,
}

impl NarwhalMessageBoxResultV1 {
    fn new() -> Self {
        Self {
            struct_size: size_of::<Self>() as u32,
            abi_version: ABI_VERSION,
            status: STATUS_ERROR,
            choice: CHOICE_NONE,
            error_code: ERROR_INVALID_ARGUMENT,
            system_error: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AbiError(u32);

fn valid_object_pointer<T>(pointer: *const T) -> bool {
    !pointer.is_null() && (pointer as usize).is_multiple_of(align_of::<T>())
}

unsafe fn utf8_slice<'a>(value: NarwhalUtf8Slice, maximum: usize) -> Result<&'a str, AbiError> {
    if value.length > maximum || value.length > isize::MAX as usize {
        return Err(AbiError(ERROR_LIMIT_EXCEEDED));
    }
    if value.length == 0 {
        return Ok("");
    }
    if value.data.is_null() {
        return Err(AbiError(ERROR_INVALID_ARGUMENT));
    }
    // SAFETY: The C ABI requires `data` to reference `length` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(value.data, value.length) };
    let text = str::from_utf8(bytes).map_err(|_| AbiError(ERROR_INVALID_UTF8))?;
    if text.as_bytes().contains(&0) {
        return Err(AbiError(ERROR_EMBEDDED_NUL));
    }
    Ok(text)
}

#[cfg(any(windows, test))]
fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(any(windows, test))]
fn common_dialog_status(accepted: bool, extended_error: u32) -> i32 {
    if accepted {
        STATUS_OK
    } else if extended_error == 0 {
        STATUS_CANCEL
    } else {
        STATUS_ERROR
    }
}

#[cfg(any(windows, test))]
fn message_box_status_choice(selected: i32) -> (i32, u32) {
    match selected {
        6 => (STATUS_OK, CHOICE_YES),
        7 => (STATUS_OK, CHOICE_NO),
        2 => (STATUS_CANCEL, CHOICE_CANCEL),
        _ => (STATUS_ERROR, CHOICE_NONE),
    }
}

unsafe fn build_filter_block(
    filters: *const NarwhalFilterPairV1,
    count: usize,
) -> Result<Vec<u16>, AbiError> {
    if count > MAX_FILTERS {
        return Err(AbiError(ERROR_LIMIT_EXCEEDED));
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    if !valid_object_pointer(filters)
        || count > isize::MAX as usize / size_of::<NarwhalFilterPairV1>()
    {
        return Err(AbiError(ERROR_INVALID_ARGUMENT));
    }
    // SAFETY: The C ABI requires `filters` to reference `count` readable records.
    let pairs = unsafe { slice::from_raw_parts(filters, count) };
    let mut block = Vec::new();
    for pair in pairs {
        if pair.struct_size as usize != size_of::<NarwhalFilterPairV1>()
            || pair.abi_version != ABI_VERSION
        {
            return Err(AbiError(ERROR_INVALID_ARGUMENT));
        }
        // SAFETY: Each nested slice is governed by the same C ABI contract.
        let description = unsafe { utf8_slice(pair.description, MAX_FILTER_FIELD_BYTES) }?;
        // SAFETY: Each nested slice is governed by the same C ABI contract.
        let glob = unsafe { utf8_slice(pair.glob, MAX_FILTER_FIELD_BYTES) }?;
        // Win32 alternatives use semicolons; callers also supply ASCII whitespace.
        // Rust excludes vertical tab from is_ascii_whitespace, so include it explicitly.
        let glob = glob
            .split(|c: char| c.is_ascii_whitespace() || c == '\x0b' || c == ';')
            .filter(|pattern| !pattern.is_empty())
            .collect::<Vec<_>>()
            .join(";");
        if description.is_empty() || glob.is_empty() {
            return Err(AbiError(ERROR_INVALID_ARGUMENT));
        }
        block.extend(description.encode_utf16());
        block.push(0);
        block.extend(glob.encode_utf16());
        block.push(0);
        if block.len() + 1 > MAX_FILTER_UTF16_UNITS {
            return Err(AbiError(ERROR_LIMIT_EXCEEDED));
        }
    }
    block.push(0);
    Ok(block)
}

#[derive(Clone)]
struct PendingResult {
    token: u64,
    path: Vec<u8>,
}

static PENDING: OnceLock<Mutex<VecDeque<PendingResult>>> = OnceLock::new();
#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn pending_results() -> &'static Mutex<VecDeque<PendingResult>> {
    PENDING.get_or_init(|| Mutex::new(VecDeque::new()))
}

#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
fn next_token() -> u64 {
    loop {
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        if token != 0 {
            return token;
        }
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
fn retain_path(path: Vec<u8>) -> Result<u64, AbiError> {
    let mut pending = pending_results()
        .lock()
        .map_err(|_| AbiError(ERROR_PANIC))?;
    if pending.len() >= MAX_PENDING_RESULTS {
        return Err(AbiError(ERROR_PENDING_FULL));
    }
    let token = next_token();
    pending.push_back(PendingResult { token, path });
    Ok(token)
}

unsafe fn copy_bytes(output: *mut u8, capacity: usize, bytes: &[u8]) -> Result<bool, AbiError> {
    let required = bytes
        .len()
        .checked_add(1)
        .ok_or(AbiError(ERROR_LIMIT_EXCEEDED))?;
    if required > MAX_OUTPUT_BYTES || capacity > MAX_OUTPUT_BYTES {
        return Err(AbiError(ERROR_LIMIT_EXCEEDED));
    }
    if capacity < required {
        if capacity != 0 && output.is_null() {
            return Err(AbiError(ERROR_INVALID_ARGUMENT));
        }
        return Ok(false);
    }
    if output.is_null() {
        return Err(AbiError(ERROR_INVALID_ARGUMENT));
    }
    // SAFETY: The caller supplied at least `required` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len());
        output.add(bytes.len()).write(0);
    }
    Ok(true)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
unsafe fn finish_selected_path(
    path: String,
    output: *mut u8,
    capacity: usize,
    filter_index: u32,
    result: &mut NarwhalDialogResultV1,
) -> Result<(), AbiError> {
    let bytes = path.into_bytes();
    result.required_capacity = bytes.len() + 1;
    result.selected_filter_index = filter_index;
    // SAFETY: `copy_bytes` validates the caller-owned destination contract.
    if unsafe { copy_bytes(output, capacity, &bytes) }? {
        result.written_length = bytes.len();
    } else {
        result.retry_token = retain_path(bytes)?;
    }
    result.status = STATUS_OK;
    result.error_code = ERROR_NONE;
    Ok(())
}

fn set_dialog_error(result: &mut NarwhalDialogResultV1, error: AbiError) {
    result.status = STATUS_ERROR;
    result.error_code = error.0;
}

fn set_message_error(result: &mut NarwhalMessageBoxResultV1, error: AbiError) {
    result.status = STATUS_ERROR;
    result.error_code = error.0;
}

#[cfg(windows)]
mod windows {
    use super::*;

    type Hwnd = *mut c_void;

    const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_NOREADONLYRETURN: u32 = 0x0000_8000;
    const OFN_EXPLORER: u32 = 0x0008_0000;
    use super::dialog_start::FILE_BUFFER_UNITS;

    const MB_YESNOCANCEL: u32 = 0x0000_0003;
    const MB_ICONQUESTION: u32 = 0x0000_0020;
    const MB_TASKMODAL: u32 = 0x0000_2000;

    #[repr(C)]
    struct OpenFileNameW {
        struct_size: u32,
        owner_window: Hwnd,
        instance: *mut c_void,
        filter: *const u16,
        custom_filter: *mut u16,
        max_custom_filter: u32,
        filter_index: u32,
        file: *mut u16,
        max_file: u32,
        file_title: *mut u16,
        max_file_title: u32,
        initial_dir: *const u16,
        title: *const u16,
        flags: u32,
        file_offset: u16,
        file_extension: u16,
        default_extension: *const u16,
        custom_data: isize,
        hook: *mut c_void,
        template_name: *const u16,
        reserved: *mut c_void,
        reserved2: u32,
        flags_ex: u32,
    }

    const _: () = assert!(
        size_of::<OpenFileNameW>() == if usize::BITS == 64 { 152 } else { 88 },
        "OPENFILENAMEW layout does not match Win32"
    );

    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(value: *mut OpenFileNameW) -> i32;
        fn GetSaveFileNameW(value: *mut OpenFileNameW) -> i32;
        fn CommDlgExtendedError() -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(window: Hwnd) -> i32;
        fn MessageBoxW(owner_window: Hwnd, text: *const u16, caption: *const u16, kind: u32)
            -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLastError() -> u32;
    }

    fn owner_handle(value: usize) -> Result<Hwnd, AbiError> {
        let owner = value as Hwnd;
        if value != 0 {
            // SAFETY: IsWindow treats the value as an opaque handle and does not dereference it.
            if unsafe { IsWindow(owner) } == 0 {
                return Err(AbiError(ERROR_INVALID_WINDOW));
            }
        }
        Ok(owner)
    }

    pub(super) fn show_file_dialog(
        kind: u32,
        owner_value: usize,
        title: &str,
        start_path: &str,
        filters: &[u16],
    ) -> Result<(i32, Option<String>, u32, u32), AbiError> {
        let owner = owner_handle(owner_value)?;
        let title = wide_nul(title);
        let (start_path, mut file) =
            dialog_start::buffers(kind, start_path, std::path::Path::new(start_path).is_dir())?;
        // Keep the backing allocation alive through GetSaveFileNameW. Explorer-style
        // dialogs update this default when the selected concrete file type changes.
        let default_extension = default_extension::from_filters(kind, filters);
        let mut value = OpenFileNameW {
            struct_size: size_of::<OpenFileNameW>() as u32,
            owner_window: owner,
            instance: ptr::null_mut(),
            filter: if filters.is_empty() {
                ptr::null()
            } else {
                filters.as_ptr()
            },
            custom_filter: ptr::null_mut(),
            max_custom_filter: 0,
            filter_index: 1,
            file: file.as_mut_ptr(),
            max_file: FILE_BUFFER_UNITS as u32,
            file_title: ptr::null_mut(),
            max_file_title: 0,
            initial_dir: if start_path.len() == 1 {
                ptr::null()
            } else {
                start_path.as_ptr()
            },
            title: if title.len() == 1 {
                ptr::null()
            } else {
                title.as_ptr()
            },
            flags: OFN_EXPLORER
                | OFN_NOCHANGEDIR
                | OFN_PATHMUSTEXIST
                | if kind == DIALOG_OPEN {
                    OFN_FILEMUSTEXIST
                } else {
                    OFN_OVERWRITEPROMPT | OFN_NOREADONLYRETURN
                },
            file_offset: 0,
            file_extension: 0,
            default_extension: default_extension
                .as_ref()
                .map_or(ptr::null(), |extension| extension.as_ptr()),
            custom_data: 0,
            hook: ptr::null_mut(),
            template_name: ptr::null(),
            reserved: ptr::null_mut(),
            reserved2: 0,
            flags_ex: 0,
        };
        // SAFETY: OPENFILENAMEW and all pointed-to buffers remain live for the synchronous call.
        let accepted = unsafe {
            if kind == DIALOG_OPEN {
                GetOpenFileNameW(&mut value)
            } else {
                GetSaveFileNameW(&mut value)
            }
        };
        if accepted == 0 {
            // SAFETY: CommDlgExtendedError has no preconditions after a common-dialog failure.
            let error = unsafe { CommDlgExtendedError() };
            return Ok((
                common_dialog_status(false, error),
                None,
                value.filter_index,
                error,
            ));
        }
        let end = file
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(file.len());
        let path =
            String::from_utf16(&file[..end]).map_err(|_| AbiError(ERROR_INVALID_PATH_ENCODING))?;
        Ok((STATUS_OK, Some(path), value.filter_index, 0))
    }

    pub(super) fn show_message_box(
        owner_value: usize,
        title: &str,
        message: &str,
    ) -> Result<(i32, u32, u32), AbiError> {
        let owner = owner_handle(owner_value)?;
        let title = wide_nul(title);
        let message = wide_nul(message);
        let mut flags = MB_YESNOCANCEL | MB_ICONQUESTION;
        if owner.is_null() {
            flags |= MB_TASKMODAL;
        }
        // SAFETY: The UTF-16 buffers are NUL terminated and remain live for the synchronous call.
        let selected = unsafe { MessageBoxW(owner, message.as_ptr(), title.as_ptr(), flags) };
        let (status, choice) = message_box_status_choice(selected);
        let system_error = if selected == 0 {
            // SAFETY: GetLastError has no preconditions.
            unsafe { GetLastError() }
        } else {
            0
        };
        Ok((status, choice, system_error))
    }
}

/// Native macOS dialogs through AppKit and the Objective-C runtime.
///
/// The ABI is the same as on Windows: a synchronous call that fills a bounded
/// caller-owned result. AppKit is not thread safe, so a call from a non-main
/// thread reports `STATUS_UNAVAILABLE` instead of risking a crash. The Win32
/// owner-window handle has no macOS meaning here; the panels are app-modal.
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::ffi::{c_char, CStr, CString};
    use std::path::Path;

    type Id = *mut c_void;
    type Sel = *const c_void;

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}
    #[link(name = "Foundation", kind = "framework")]
    extern "C" {}

    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
        fn pthread_main_np() -> i32;
    }

    fn class(name: &str) -> Id {
        let name = CString::new(name).expect("class name");
        // SAFETY: objc_getClass only reads a NUL-terminated class name.
        unsafe { objc_getClass(name.as_ptr()) }
    }

    fn selector(name: &str) -> Sel {
        let name = CString::new(name).expect("selector");
        // SAFETY: sel_registerName only reads a NUL-terminated selector name.
        unsafe { sel_registerName(name.as_ptr()) }
    }

    /// Pops the autorelease pool exactly once, even on an early return.
    struct Pool(*mut c_void);
    impl Pool {
        fn new() -> Self {
            // SAFETY: the runtime owns the handle until the matching pop.
            Self(unsafe { objc_autoreleasePoolPush() })
        }
    }
    impl Drop for Pool {
        fn drop(&mut self) {
            // SAFETY: the handle came from the matching push and is popped once.
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }

    fn on_main_thread() -> bool {
        // SAFETY: pthread_main_np has no preconditions.
        unsafe { pthread_main_np() == 1 }
    }

    // objc_msgSend must be called through a pointer with the callee's exact
    // signature. Each helper below is one such signature.
    unsafe fn send_id(object: Id, name: &str) -> Id {
        let send: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `object` is a live Objective-C object and the selector's
        // return/argument types match `Id`.
        unsafe { send(object, selector(name)) }
    }

    unsafe fn send_id_arg(object: Id, name: &str, argument: Id) -> Id {
        let send: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: as above; the method takes one object argument.
        unsafe { send(object, selector(name), argument) }
    }

    unsafe fn send_string_class(object: Id, name: &str, argument: *const c_char) -> Id {
        let send: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: the method takes one C string argument that outlives the call.
        unsafe { send(object, selector(name), argument) }
    }

    unsafe fn send_void(object: Id, name: &str) {
        let send: unsafe extern "C" fn(Id, Sel) =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `object` is live and the selector returns nothing.
        unsafe { send(object, selector(name)) }
    }

    unsafe fn send_void_id(object: Id, name: &str, argument: Id) {
        let send: unsafe extern "C" fn(Id, Sel, Id) =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: as above; the method takes one object argument.
        unsafe { send(object, selector(name), argument) }
    }

    /// Whether an object implements a selector, so optional/deprecated AppKit
    /// methods are never sent blindly (an unknown selector raises and aborts).
    unsafe fn responds(object: Id, name: &str) -> bool {
        let send: unsafe extern "C" fn(Id, Sel, Sel) -> bool =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: both selectors are registered names and `object` is live.
        unsafe { send(object, selector("respondsToSelector:"), selector(name)) }
    }

    unsafe fn send_void_bool(object: Id, name: &str, argument: bool) {
        // BOOL is one byte on every supported Objective-C runtime.
        let send: unsafe extern "C" fn(Id, Sel, bool) =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: as above; the method takes one BOOL argument.
        unsafe { send(object, selector(name), argument) }
    }

    unsafe fn send_integer(object: Id, name: &str) -> isize {
        let send: unsafe extern "C" fn(Id, Sel) -> isize =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `object` is live and the selector returns an NSInteger.
        unsafe { send(object, selector(name)) }
    }

    unsafe fn send_cstring(object: Id, name: &str) -> *const c_char {
        let send: unsafe extern "C" fn(Id, Sel) -> *const c_char =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        // SAFETY: `object` is live and the selector returns a borrowed C string.
        unsafe { send(object, selector(name)) }
    }

    fn ns_string(text: &str) -> Option<Id> {
        let text = CString::new(text).ok()?;
        // SAFETY: the C string outlives the call; the returned NSString is autoreleased.
        let value =
            unsafe { send_string_class(class("NSString"), "stringWithUTF8String:", text.as_ptr()) };
        (!value.is_null()).then_some(value)
    }

    fn ns_array(items: &[String]) -> Option<Id> {
        // SAFETY: every object is autoreleased in the caller's pool.
        unsafe {
            let array = send_id(class("NSMutableArray"), "array");
            if array.is_null() {
                return None;
            }
            for item in items {
                let text = ns_string(item)?;
                send_void_id(array, "addObject:", text);
            }
            Some(array)
        }
    }

    /// (description, glob patterns) decoded from the shared UTF-16 block.
    /// Mirrors `portal::decode_filters`; that module is Linux-only.
    fn decode_filters(block: &[u16]) -> Vec<(String, Vec<String>)> {
        block
            .split(|unit| *unit == 0)
            .map(String::from_utf16_lossy)
            .collect::<Vec<_>>()
            .chunks(2)
            .filter(|pair| pair.len() == 2 && !pair[0].is_empty() && !pair[1].is_empty())
            .map(|pair| {
                (
                    pair[0].clone(),
                    pair[1].split(';').map(str::to_owned).collect(),
                )
            })
            .collect()
    }

    /// 1-based index of the first matching filter, mirroring Win32.
    fn filter_index(path: &Path, filters: &[(String, Vec<String>)]) -> u32 {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        filters
            .iter()
            .position(|(_, globs)| {
                globs.iter().any(|glob| {
                    let glob = glob.to_lowercase();
                    glob == "*"
                        || glob == "*.*"
                        || glob
                            .strip_prefix('*')
                            .is_some_and(|tail| name.ends_with(tail))
                })
            })
            .map_or(0, |index| index as u32 + 1)
    }

    /// Concrete extensions the save panel may append, in filter order.
    fn extensions(filters: &[(String, Vec<String>)]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (_, globs) in filters {
            for glob in globs {
                let pattern = glob.trim();
                let tail = pattern.strip_prefix('*').unwrap_or(pattern);
                let Some(extension) = tail.strip_prefix('.') else {
                    continue;
                };
                if !extension.is_empty()
                    && extension.chars().all(|c| c.is_ascii_alphanumeric())
                    && !out.iter().any(|seen| seen.eq_ignore_ascii_case(extension))
                {
                    out.push(extension.to_string());
                }
            }
        }
        out
    }

    /// (folder, file name) from the ABI start path.
    fn split_start(start: &str) -> (Option<std::path::PathBuf>, Option<String>) {
        if start.is_empty() {
            return (None, None);
        }
        let path = std::path::PathBuf::from(start);
        if path.is_dir() {
            return (Some(path), None);
        }
        (
            path.parent()
                .filter(|parent| parent.is_dir())
                .map(Path::to_path_buf),
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        )
    }

    pub(super) fn show_file_dialog(
        kind: u32,
        owner_value: usize,
        title: &str,
        start_path: &str,
        filter_block: &[u16],
    ) -> Result<(i32, Option<String>, u32, u32), AbiError> {
        let _ = owner_value;
        if !on_main_thread() {
            return Ok((STATUS_UNAVAILABLE, None, 0, 0));
        }
        let _pool = Pool::new();
        let filters = decode_filters(filter_block);
        // SAFETY: every object is autoreleased in `_pool`, stays live until the
        // blocking `runModal` returns, and each selector is an AppKit method
        // with the signature the matching helper assumes.
        let selected = unsafe {
            let _application = send_id(class("NSApplication"), "sharedApplication");
            let panel = if kind == DIALOG_OPEN {
                send_id(class("NSOpenPanel"), "openPanel")
            } else {
                send_id(class("NSSavePanel"), "savePanel")
            };
            if panel.is_null() {
                return Err(AbiError(ERROR_SYSTEM));
            }
            if let Some(text) = ns_string(title) {
                send_void_id(panel, "setTitle:", text);
            }
            let (folder, name) = split_start(start_path);
            if let Some(folder) = folder {
                if let Some(text) = ns_string(&folder.to_string_lossy()) {
                    let url = send_id_arg(class("NSURL"), "fileURLWithPath:", text);
                    if !url.is_null() && responds(panel, "setDirectoryURL:") {
                        send_void_id(panel, "setDirectoryURL:", url);
                    }
                }
            }
            if kind == DIALOG_SAVE {
                if let Some(name) = name {
                    if let Some(text) = ns_string(&name) {
                        if responds(panel, "setNameFieldStringValue:") {
                            send_void_id(panel, "setNameFieldStringValue:", text);
                        }
                    }
                }
                if responds(panel, "setCanCreateDirectories:") {
                    send_void_bool(panel, "setCanCreateDirectories:", true);
                }
                if responds(panel, "setExtensionHidden:") {
                    send_void_bool(panel, "setExtensionHidden:", false);
                }
            } else {
                send_void_bool(panel, "setCanChooseFiles:", true);
                send_void_bool(panel, "setCanChooseDirectories:", false);
                send_void_bool(panel, "setAllowsMultipleSelection:", false);
                if responds(panel, "setResolvesAliases:") {
                    send_void_bool(panel, "setResolvesAliases:", true);
                }
            }
            let allowed = extensions(&filters);
            if !allowed.is_empty() && responds(panel, "setAllowedFileTypes:") {
                if let Some(array) = ns_array(&allowed) {
                    send_void_id(panel, "setAllowedFileTypes:", array);
                }
            }
            let response = send_integer(panel, "runModal");
            if response != 1 {
                None
            } else {
                let url = send_id(panel, "URL");
                let path = if url.is_null() {
                    std::ptr::null()
                } else {
                    let path = send_id(url, "path");
                    if path.is_null() {
                        std::ptr::null()
                    } else {
                        send_cstring(path, "UTF8String")
                    }
                };
                if path.is_null() {
                    return Err(AbiError(ERROR_SYSTEM));
                }
                Some(CStr::from_ptr(path).to_string_lossy().into_owned())
            }
        };
        match selected {
            None => Ok((STATUS_CANCEL, None, 0, 0)),
            Some(path) => {
                let index = filter_index(Path::new(&path), &filters);
                Ok((STATUS_OK, Some(path), index, 0))
            }
        }
    }

    pub(super) fn show_message_box(
        owner_value: usize,
        title: &str,
        message: &str,
    ) -> Result<(i32, u32, u32), AbiError> {
        let _ = owner_value;
        if !on_main_thread() {
            return Ok((STATUS_UNAVAILABLE, CHOICE_NONE, 0));
        }
        let _pool = Pool::new();
        // SAFETY: the alert is autoreleased in `_pool` and each selector is a
        // documented NSAlert method with the helper's signature.
        let response = unsafe {
            let _application = send_id(class("NSApplication"), "sharedApplication");
            let alert = send_id(class("NSAlert"), "new");
            if alert.is_null() {
                return Err(AbiError(ERROR_SYSTEM));
            }
            if let Some(text) = ns_string(title) {
                send_void_id(alert, "setMessageText:", text);
            }
            if let Some(text) = ns_string(message) {
                send_void_id(alert, "setInformativeText:", text);
            }
            for label in ["Yes", "No", "Cancel"] {
                let Some(text) = ns_string(label) else {
                    continue;
                };
                let button = send_id_arg(alert, "addButtonWithTitle:", text);
                if label == "Cancel" && !button.is_null() {
                    if let Some(escape) = ns_string("\u{1b}") {
                        send_void_id(button, "setKeyEquivalent:", escape);
                    }
                }
            }
            let response = send_integer(alert, "runModal");
            send_void(alert, "release");
            response
        };
        let (status, choice) = match response {
            1000 => (STATUS_OK, CHOICE_YES),
            1001 => (STATUS_OK, CHOICE_NO),
            1002 => (STATUS_CANCEL, CHOICE_CANCEL),
            _ => (STATUS_ERROR, CHOICE_NONE),
        };
        Ok((status, choice, 0))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn block(pairs: &[(&str, &str)]) -> Vec<u16> {
            let mut out = Vec::new();
            for (description, glob) in pairs {
                out.extend(description.encode_utf16());
                out.push(0);
                out.extend(glob.encode_utf16());
                out.push(0);
            }
            out.push(0);
            out
        }

        #[test]
        fn filters_decode_extensions_and_indexes_like_win32() {
            let filters =
                decode_filters(&block(&[("Models", "*.3dm"), ("Pictures", "*.png;*.JPG")]));
            assert_eq!(
                filters,
                vec![
                    ("Models".to_string(), vec!["*.3dm".to_string()]),
                    (
                        "Pictures".to_string(),
                        vec!["*.png".to_string(), "*.JPG".to_string()]
                    ),
                ]
            );
            assert_eq!(extensions(&filters), vec!["3dm", "png", "JPG"]);
            assert_eq!(filter_index(Path::new("/x/a.3DM"), &filters), 1);
            assert_eq!(filter_index(Path::new("/x/b.jpg"), &filters), 2);
            assert_eq!(filter_index(Path::new("/x/c.step"), &filters), 0);
            assert!(decode_filters(&[0]).is_empty());
        }

        #[test]
        fn wildcard_only_filters_add_no_extension() {
            let filters = decode_filters(&block(&[("All files", "*.*"), ("Any", "*")]));
            assert!(extensions(&filters).is_empty());
            assert_eq!(filter_index(Path::new("/x/no-extension"), &filters), 1);
        }

        #[test]
        fn off_main_thread_reports_unavailable_without_touching_appkit() {
            std::thread::spawn(|| {
                assert_eq!(
                    show_file_dialog(DIALOG_OPEN, 0, "Open", "", &[]).unwrap(),
                    (STATUS_UNAVAILABLE, None, 0, 0)
                );
                assert_eq!(
                    show_message_box(0, "Question", "Continue?").unwrap(),
                    (STATUS_UNAVAILABLE, CHOICE_NONE, 0)
                );
            })
            .join()
            .unwrap();
        }
    }
}

/// System font file lookup through CoreText on macOS.
#[cfg(target_os = "macos")]
mod macos_fonts {
    use std::ffi::{c_char, c_void, CStr, CString};

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFURLRef = *const c_void;
    type CTFontRef = *const c_void;
    type CFIndex = isize;
    type CFStringEncoding = u32;

    const CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
    const CF_URL_POSIX_PATH_STYLE: CFIndex = 0;

    #[link(name = "CoreText", kind = "framework")]
    extern "C" {
        static kCTFontURLAttribute: CFStringRef;
        fn CTFontCreateWithName(name: CFStringRef, size: f64, matrix: *const c_void) -> CTFontRef;
        fn CTFontCopyAttribute(font: CTFontRef, attribute: CFStringRef) -> CFTypeRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            allocator: CFTypeRef,
            text: *const c_char,
            encoding: CFStringEncoding,
        ) -> CFStringRef;
        fn CFURLCopyFileSystemPath(url: CFURLRef, style: CFIndex) -> CFStringRef;
        fn CFStringGetLength(text: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(
            length: CFIndex,
            encoding: CFStringEncoding,
        ) -> CFIndex;
        fn CFStringGetCString(
            text: CFStringRef,
            buffer: *mut c_char,
            capacity: CFIndex,
            encoding: CFStringEncoding,
        ) -> u8;
        fn CFRelease(value: CFTypeRef);
    }

    /// The file backing a family name, or None when CoreText has no such font.
    pub fn system_lookup(family: &str) -> Option<std::path::PathBuf> {
        let family = CString::new(family).ok()?;
        // SAFETY: every CoreFoundation value below is created here, used only while
        // live, and released exactly once; buffers are sized from the API's own
        // length query and the C string is NUL terminated.
        unsafe {
            let name = CFStringCreateWithCString(
                std::ptr::null(),
                family.as_ptr(),
                CF_STRING_ENCODING_UTF8,
            );
            if name.is_null() {
                return None;
            }
            let font = CTFontCreateWithName(name, 12.0, std::ptr::null());
            CFRelease(name);
            if font.is_null() {
                return None;
            }
            let url = CTFontCopyAttribute(font, kCTFontURLAttribute);
            CFRelease(font);
            if url.is_null() {
                return None;
            }
            let path = CFURLCopyFileSystemPath(url, CF_URL_POSIX_PATH_STYLE);
            CFRelease(url);
            if path.is_null() {
                return None;
            }
            let capacity =
                CFStringGetMaximumSizeForEncoding(CFStringGetLength(path), CF_STRING_ENCODING_UTF8)
                    + 1;
            let mut buffer = vec![0 as c_char; usize::try_from(capacity).unwrap_or(1024)];
            let written =
                CFStringGetCString(path, buffer.as_mut_ptr(), capacity, CF_STRING_ENCODING_UTF8)
                    != 0;
            CFRelease(path);
            written.then(|| {
                std::path::PathBuf::from(
                    CStr::from_ptr(buffer.as_ptr())
                        .to_string_lossy()
                        .into_owned(),
                )
            })
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn a_system_font_resolves_to_an_existing_file() {
            let path = super::system_lookup("Helvetica").expect("Helvetica is installed");
            assert!(path.is_file(), "{path:?}");
        }
    }
}

unsafe fn file_dialog_impl(
    request: *const NarwhalFileDialogRequestV1,
    result: *mut NarwhalDialogResultV1,
) -> i32 {
    if !valid_object_pointer(result) {
        return STATUS_ERROR;
    }
    let mut output = NarwhalDialogResultV1::new();
    if !valid_object_pointer(request) {
        // SAFETY: `result` was checked for null and alignment; writability is the caller contract.
        unsafe { ptr::write(result, output) };
        return STATUS_ERROR;
    }
    // SAFETY: Readability of a correctly aligned request record is the caller contract.
    let request = unsafe { ptr::read(request) };
    if request.struct_size as usize != size_of::<NarwhalFileDialogRequestV1>()
        || request.abi_version != ABI_VERSION
        || !matches!(request.dialog_kind, DIALOG_OPEN | DIALOG_SAVE)
        || request.reserved != 0
    {
        // SAFETY: Writability of the result record is the caller contract.
        unsafe { ptr::write(result, output) };
        return STATUS_ERROR;
    }
    let prepared = (|| {
        // SAFETY: Nested input slices are governed by the C ABI contract.
        let title = unsafe { utf8_slice(request.title, MAX_TITLE_BYTES) }?;
        // SAFETY: Nested input slices are governed by the C ABI contract.
        let start_path = unsafe { utf8_slice(request.start_path, MAX_START_PATH_BYTES) }?;
        // SAFETY: The filter array is governed by the C ABI contract.
        let filters = unsafe { build_filter_block(request.filters, request.filter_count) }?;
        if request.output_capacity > MAX_OUTPUT_BYTES
            || (request.output_capacity != 0 && request.output.is_null())
        {
            return Err(AbiError(if request.output_capacity > MAX_OUTPUT_BYTES {
                ERROR_LIMIT_EXCEEDED
            } else {
                ERROR_INVALID_ARGUMENT
            }));
        }
        Ok((title, start_path, filters))
    })();
    match prepared {
        Err(error) => set_dialog_error(&mut output, error),
        Ok((title, start_path, filters)) => {
            #[cfg(windows)]
            match windows::show_file_dialog(
                request.dialog_kind,
                request.owner_window,
                title,
                start_path,
                &filters,
            ) {
                Err(error) => set_dialog_error(&mut output, error),
                Ok((STATUS_CANCEL, _, filter_index, _)) => {
                    output.status = STATUS_CANCEL;
                    output.error_code = ERROR_NONE;
                    output.selected_filter_index = filter_index;
                }
                Ok((STATUS_ERROR, _, filter_index, system_error)) => {
                    output.status = STATUS_ERROR;
                    output.error_code = ERROR_SYSTEM;
                    output.system_error = system_error;
                    output.selected_filter_index = filter_index;
                }
                Ok((STATUS_OK, Some(path), filter_index, _)) => {
                    // SAFETY: The caller-owned output contract was validated above.
                    if let Err(error) = unsafe {
                        finish_selected_path(
                            path,
                            request.output,
                            request.output_capacity,
                            filter_index,
                            &mut output,
                        )
                    } {
                        set_dialog_error(&mut output, error);
                    }
                }
                _ => set_dialog_error(&mut output, AbiError(ERROR_SYSTEM)),
            }
            #[cfg(target_os = "linux")]
            {
                let _ = request.owner_window;
                let decoded = portal::decode_filters(&filters);
                match portal::show_file_dialog(
                    request.dialog_kind == DIALOG_SAVE,
                    title,
                    start_path,
                    &decoded,
                ) {
                    Err(portal::PortalError::Unavailable) => {
                        output.status = STATUS_UNAVAILABLE;
                        output.error_code = ERROR_NONE;
                    }
                    Err(portal::PortalError::Failed) => {
                        set_dialog_error(&mut output, AbiError(ERROR_SYSTEM))
                    }
                    Ok(None) => {
                        output.status = STATUS_CANCEL;
                        output.error_code = ERROR_NONE;
                    }
                    Ok(Some(path)) => {
                        let index = portal::filter_index(std::path::Path::new(&path), &decoded);
                        // SAFETY: The caller-owned output contract was validated above.
                        if let Err(error) = unsafe {
                            finish_selected_path(
                                path,
                                request.output,
                                request.output_capacity,
                                index,
                                &mut output,
                            )
                        } {
                            set_dialog_error(&mut output, error);
                        }
                    }
                }
            }
            #[cfg(target_os = "macos")]
            {
                match macos::show_file_dialog(
                    request.dialog_kind,
                    request.owner_window,
                    title,
                    start_path,
                    &filters,
                ) {
                    Err(error) => set_dialog_error(&mut output, error),
                    Ok((STATUS_UNAVAILABLE, _, _, _)) => {
                        output.status = STATUS_UNAVAILABLE;
                        output.error_code = ERROR_NONE;
                    }
                    Ok((STATUS_CANCEL, _, filter_index, _)) => {
                        output.status = STATUS_CANCEL;
                        output.error_code = ERROR_NONE;
                        output.selected_filter_index = filter_index;
                    }
                    Ok((STATUS_ERROR, _, filter_index, system_error)) => {
                        output.status = STATUS_ERROR;
                        output.error_code = ERROR_SYSTEM;
                        output.system_error = system_error;
                        output.selected_filter_index = filter_index;
                    }
                    Ok((STATUS_OK, Some(path), filter_index, _)) => {
                        // SAFETY: The caller-owned output contract was validated above.
                        if let Err(error) = unsafe {
                            finish_selected_path(
                                path,
                                request.output,
                                request.output_capacity,
                                filter_index,
                                &mut output,
                            )
                        } {
                            set_dialog_error(&mut output, error);
                        }
                    }
                    _ => set_dialog_error(&mut output, AbiError(ERROR_SYSTEM)),
                }
            }
            #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
            {
                let _ = (title, start_path, filters, request.owner_window);
                output.status = STATUS_UNAVAILABLE;
                output.error_code = ERROR_NONE;
            }
        }
    }
    let status = output.status;
    // SAFETY: Writability of the result record is the caller contract.
    unsafe { ptr::write(result, output) };
    status
}

unsafe fn message_box_impl(
    request: *const NarwhalMessageBoxRequestV1,
    result: *mut NarwhalMessageBoxResultV1,
) -> i32 {
    if !valid_object_pointer(result) {
        return STATUS_ERROR;
    }
    let mut output = NarwhalMessageBoxResultV1::new();
    if !valid_object_pointer(request) {
        // SAFETY: Writability of the result record is the caller contract.
        unsafe { ptr::write(result, output) };
        return STATUS_ERROR;
    }
    // SAFETY: Readability of a correctly aligned request record is the caller contract.
    let request = unsafe { ptr::read(request) };
    if request.struct_size as usize != size_of::<NarwhalMessageBoxRequestV1>()
        || request.abi_version != ABI_VERSION
        || request.reserved0 != 0
        || request.reserved1 != 0
    {
        // SAFETY: Writability of the result record is the caller contract.
        unsafe { ptr::write(result, output) };
        return STATUS_ERROR;
    }
    let prepared = (|| {
        // SAFETY: Nested input slices are governed by the C ABI contract.
        let title = unsafe { utf8_slice(request.title, MAX_TITLE_BYTES) }?;
        // SAFETY: Nested input slices are governed by the C ABI contract.
        let message = unsafe { utf8_slice(request.message, MAX_MESSAGE_BYTES) }?;
        Ok((title, message))
    })();
    match prepared {
        Err(error) => set_message_error(&mut output, error),
        Ok((title, message)) => {
            #[cfg(windows)]
            match windows::show_message_box(request.owner_window, title, message) {
                Err(error) => set_message_error(&mut output, error),
                Ok((status, choice, system_error)) => {
                    output.status = status;
                    output.choice = choice;
                    output.error_code = if status == STATUS_ERROR {
                        ERROR_SYSTEM
                    } else {
                        ERROR_NONE
                    };
                    output.system_error = system_error;
                }
            }
            #[cfg(target_os = "macos")]
            {
                match macos::show_message_box(request.owner_window, title, message) {
                    Err(error) => set_message_error(&mut output, error),
                    Ok((status, choice, system_error)) => {
                        output.status = status;
                        output.choice = choice;
                        output.error_code = if status == STATUS_ERROR {
                            ERROR_SYSTEM
                        } else {
                            ERROR_NONE
                        };
                        output.system_error = system_error;
                    }
                }
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                let _ = (title, message, request.owner_window);
                output.status = STATUS_UNAVAILABLE;
                output.error_code = ERROR_NONE;
            }
        }
    }
    let status = output.status;
    // SAFETY: Writability of the result record is the caller contract.
    unsafe { ptr::write(result, output) };
    status
}

unsafe fn copy_result_impl(
    token: u64,
    output_pointer: *mut u8,
    capacity: usize,
    result: *mut NarwhalDialogResultV1,
) -> i32 {
    if !valid_object_pointer(result) {
        return STATUS_ERROR;
    }
    let mut output = NarwhalDialogResultV1::new();
    if token == 0 || capacity > MAX_OUTPUT_BYTES || (capacity != 0 && output_pointer.is_null()) {
        output.error_code = if capacity > MAX_OUTPUT_BYTES {
            ERROR_LIMIT_EXCEEDED
        } else if token == 0 {
            ERROR_INVALID_TOKEN
        } else {
            ERROR_INVALID_ARGUMENT
        };
        // SAFETY: Writability of the result record is the caller contract.
        unsafe { ptr::write(result, output) };
        return STATUS_ERROR;
    }
    let mut pending = match pending_results().lock() {
        Ok(value) => value,
        Err(_) => {
            output.error_code = ERROR_PANIC;
            // SAFETY: Writability of the result record is the caller contract.
            unsafe { ptr::write(result, output) };
            return STATUS_ERROR;
        }
    };
    let Some(index) = pending.iter().position(|item| item.token == token) else {
        output.error_code = ERROR_INVALID_TOKEN;
        // SAFETY: Writability of the result record is the caller contract.
        unsafe { ptr::write(result, output) };
        return STATUS_ERROR;
    };
    let bytes = &pending[index].path;
    output.required_capacity = bytes.len() + 1;
    output.retry_token = token;
    // SAFETY: `copy_bytes` validates the caller-owned destination contract.
    match unsafe { copy_bytes(output_pointer, capacity, bytes) } {
        Ok(false) => {
            output.status = STATUS_OK;
            output.error_code = ERROR_NONE;
        }
        Ok(true) => {
            output.status = STATUS_OK;
            output.error_code = ERROR_NONE;
            output.written_length = bytes.len();
            output.retry_token = 0;
            pending.remove(index);
        }
        Err(error) => set_dialog_error(&mut output, error),
    }
    let status = output.status;
    // SAFETY: Writability of the result record is the caller contract.
    unsafe { ptr::write(result, output) };
    status
}

/// Writes the font file path for a family name (UTF-8, NUL-terminated) into
/// caller-owned storage. `STATUS_OK`: written; `STATUS_UNAVAILABLE`: no system
/// font (use the built-in font); `STATUS_ERROR`: invalid input, or `capacity`
/// too small (then `*required` holds the needed size including the NUL).
///
/// # Safety
///
/// `family` must satisfy its declared length; `output` must reference
/// `capacity` writable bytes; `required` must be a writable `usize`.
#[no_mangle]
pub unsafe extern "C" fn narwhal_platform_font_path_v1(
    family: NarwhalUtf8Slice,
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        font_path_impl(family, output, capacity, required)
    }))
    .unwrap_or(STATUS_ERROR)
}

unsafe fn font_path_impl(
    family: NarwhalUtf8Slice,
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> i32 {
    if !valid_object_pointer(required) {
        return STATUS_ERROR;
    }
    // SAFETY: The family slice is governed by the C ABI contract.
    let Ok(family) = (unsafe { utf8_slice(family, MAX_TITLE_BYTES) }) else {
        return STATUS_ERROR;
    };
    #[cfg(target_os = "linux")]
    let found = fonts::system_lookup(family);
    #[cfg(target_os = "macos")]
    let found = macos_fonts::system_lookup(family);
    // No font lookup on other platforms yet: report it as unavailable.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let found: Option<std::path::PathBuf> = {
        let _ = family;
        None
    };
    let Some(path) = found else {
        // SAFETY: `required` was checked above.
        unsafe { required.write(0) };
        return STATUS_UNAVAILABLE;
    };
    let bytes = path.to_string_lossy().into_owned().into_bytes();
    // SAFETY: `required` was checked above.
    unsafe { required.write(bytes.len() + 1) };
    // SAFETY: `copy_bytes` validates the caller-owned destination contract.
    match unsafe { copy_bytes(output, capacity, &bytes) } {
        Ok(true) => STATUS_OK,
        _ => STATUS_ERROR,
    }
}

#[no_mangle]
pub extern "C" fn narwhal_platform_core_abi_version() -> u32 {
    ABI_VERSION
}

/// Opens one native file dialog on Windows or macOS and writes only to caller-owned storage.
///
/// # Safety
///
/// `request` must reference a readable `NarwhalFileDialogRequestV1` whose nested
/// pointers satisfy their declared lengths. `result` must reference one writable,
/// correctly aligned `NarwhalDialogResultV1`; `request.output`, when non-null,
/// must reference `output_capacity` writable bytes for the synchronous call.
#[no_mangle]
pub unsafe extern "C" fn narwhal_platform_file_dialog_v1(
    request: *const NarwhalFileDialogRequestV1,
    result: *mut NarwhalDialogResultV1,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        file_dialog_impl(request, result)
    }))
    .unwrap_or(STATUS_ERROR)
}

/// Copies a retained path into caller-owned storage without reopening its dialog.
///
/// # Safety
///
/// `result` must reference one writable, correctly aligned
/// `NarwhalDialogResultV1`. When `capacity` is nonzero, `output` must reference
/// at least `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn narwhal_platform_dialog_result_copy_v1(
    token: u64,
    output: *mut u8,
    capacity: usize,
    result: *mut NarwhalDialogResultV1,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        copy_result_impl(token, output, capacity, result)
    }))
    .unwrap_or(STATUS_ERROR)
}

#[no_mangle]
pub extern "C" fn narwhal_platform_dialog_result_discard_v1(token: u64) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if token == 0 {
            return STATUS_ERROR;
        }
        let Ok(mut pending) = pending_results().lock() else {
            return STATUS_ERROR;
        };
        let Some(index) = pending.iter().position(|item| item.token == token) else {
            return STATUS_ERROR;
        };
        pending.remove(index);
        STATUS_OK
    }))
    .unwrap_or(STATUS_ERROR)
}

/// Opens one native Yes/No/Cancel message box on Windows or macOS.
///
/// # Safety
///
/// `request` must reference a readable `NarwhalMessageBoxRequestV1` whose nested
/// pointers satisfy their declared lengths. `result` must reference one writable,
/// correctly aligned `NarwhalMessageBoxResultV1`.
#[no_mangle]
pub unsafe extern "C" fn narwhal_platform_message_box_v1(
    request: *const NarwhalMessageBoxRequestV1,
    result: *mut NarwhalMessageBoxResultV1,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        message_box_impl(request, result)
    }))
    .unwrap_or(STATUS_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice(text: &[u8]) -> NarwhalUtf8Slice {
        NarwhalUtf8Slice {
            data: text.as_ptr(),
            length: text.len(),
        }
    }

    fn pair(description: &[u8], glob: &[u8]) -> NarwhalFilterPairV1 {
        NarwhalFilterPairV1 {
            struct_size: size_of::<NarwhalFilterPairV1>() as u32,
            abi_version: ABI_VERSION,
            description: slice(description),
            glob: slice(glob),
        }
    }

    #[test]
    fn strict_utf8_and_embedded_nul_are_rejected() {
        let invalid = [0xf0, 0x28, 0x8c, 0x28];
        // SAFETY: Test slices remain live for the calls.
        assert_eq!(
            unsafe { utf8_slice(slice(&invalid), 10) },
            Err(AbiError(ERROR_INVALID_UTF8))
        );
        // SAFETY: Test slices remain live for the calls.
        assert_eq!(
            unsafe { utf8_slice(slice(b"a\0b"), 10) },
            Err(AbiError(ERROR_EMBEDDED_NUL))
        );
        // SAFETY: Test slices remain live for the calls.
        assert_eq!(
            unsafe { utf8_slice(slice("résumé".as_bytes()), 20) },
            Ok("résumé")
        );
    }

    #[test]
    fn utf16_preserves_unicode_and_quotes() {
        let input = "C:\\設計\\'quoted name'\\part.3dm";
        let wide = wide_nul(input);
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(String::from_utf16(&wide[..wide.len() - 1]).unwrap(), input);
    }

    #[test]
    fn filter_block_has_pair_nuls_and_one_final_nul() {
        let filters = [
            pair("3DM files".as_bytes(), b"*.3dm;*.3dmbak"),
            pair("Unicode 図面".as_bytes(), b"*.dwg;*.dxf"),
        ];
        // SAFETY: The filter records and their nested byte slices remain live.
        let block = unsafe { build_filter_block(filters.as_ptr(), filters.len()) }.unwrap();
        let expected: Vec<u16> = "3DM files\0*.3dm;*.3dmbak\0Unicode 図面\0*.dwg;*.dxf\0\0"
            .encode_utf16()
            .collect();
        assert_eq!(block, expected);
        assert_eq!(&block[block.len() - 2..], &[0, 0]);
    }

    #[test]
    fn filter_limits_and_empty_fields_fail_closed() {
        let empty = [pair(b"", b"*.3dm")];
        // SAFETY: The filter record remains live.
        assert_eq!(
            unsafe { build_filter_block(empty.as_ptr(), 1) },
            Err(AbiError(ERROR_INVALID_ARGUMENT))
        );
        let huge = vec![b'x'; MAX_FILTER_FIELD_BYTES + 1];
        let over = [pair(b"Files", &huge)];
        // SAFETY: The filter record and nested data remain live.
        assert_eq!(
            unsafe { build_filter_block(over.as_ptr(), 1) },
            Err(AbiError(ERROR_LIMIT_EXCEEDED))
        );
    }

    #[test]
    fn output_buffer_reports_capacity_and_writes_nul() {
        let mut small = [0xa5_u8; 3];
        // SAFETY: The test output is writable for its declared capacity.
        assert!(!unsafe { copy_bytes(small.as_mut_ptr(), small.len(), "éx".as_bytes()) }.unwrap());
        assert_eq!(small, [0xa5; 3]);
        let mut exact = [0xa5_u8; 4];
        // SAFETY: The test output is writable for its declared capacity.
        assert!(unsafe { copy_bytes(exact.as_mut_ptr(), exact.len(), "éx".as_bytes()) }.unwrap());
        assert_eq!(&exact, &[0xc3, 0xa9, b'x', 0]);
    }

    #[test]
    fn retained_result_is_two_pass_safe_and_one_shot() {
        let token = retain_path("C:\\図面\\part.3dm".as_bytes().to_vec()).unwrap();
        let mut query = NarwhalDialogResultV1::new();
        // SAFETY: The result record is writable; zero capacity permits a null output.
        assert_eq!(
            unsafe { copy_result_impl(token, ptr::null_mut(), 0, &mut query) },
            STATUS_OK
        );
        assert!(query.required_capacity > 1);
        assert_eq!(query.retry_token, token);

        let mut bytes = vec![0_u8; query.required_capacity];
        let mut copied = NarwhalDialogResultV1::new();
        // SAFETY: The destination and result are writable for their declared sizes.
        assert_eq!(
            unsafe { copy_result_impl(token, bytes.as_mut_ptr(), bytes.len(), &mut copied) },
            STATUS_OK
        );
        assert_eq!(copied.retry_token, 0);
        assert_eq!(copied.written_length + 1, copied.required_capacity);
        assert_eq!(
            str::from_utf8(&bytes[..copied.written_length]).unwrap(),
            "C:\\図面\\part.3dm"
        );

        let mut stale = NarwhalDialogResultV1::new();
        // SAFETY: The result record is writable.
        assert_eq!(
            unsafe { copy_result_impl(token, ptr::null_mut(), 0, &mut stale) },
            STATUS_ERROR
        );
        assert_eq!(stale.error_code, ERROR_INVALID_TOKEN);
    }

    #[test]
    fn selected_path_direct_and_retry_results_match() {
        let path = "C:\\work\\résumé.3dm".to_owned();
        let mut direct_bytes = [0_u8; 128];
        let mut direct = NarwhalDialogResultV1::new();
        // SAFETY: The destination is writable for its declared capacity.
        unsafe {
            finish_selected_path(
                path.clone(),
                direct_bytes.as_mut_ptr(),
                direct_bytes.len(),
                2,
                &mut direct,
            )
        }
        .unwrap();
        assert_eq!(direct.status, STATUS_OK);
        assert_eq!(direct.retry_token, 0);
        assert_eq!(direct.selected_filter_index, 2);

        let mut deferred = NarwhalDialogResultV1::new();
        // SAFETY: Zero capacity permits a null output.
        unsafe { finish_selected_path(path, ptr::null_mut(), 0, 2, &mut deferred) }.unwrap();
        assert_ne!(deferred.retry_token, 0);
        assert_eq!(deferred.required_capacity, direct.required_capacity);
        assert_eq!(
            narwhal_platform_dialog_result_discard_v1(deferred.retry_token),
            STATUS_OK
        );
    }

    #[test]
    fn status_and_choice_values_are_stable() {
        assert_eq!(
            [STATUS_OK, STATUS_CANCEL, STATUS_UNAVAILABLE, STATUS_ERROR],
            [0, 1, 2, 3]
        );
        assert_eq!(
            [CHOICE_NONE, CHOICE_YES, CHOICE_NO, CHOICE_CANCEL],
            [0, 1, 2, 3]
        );
    }

    #[test]
    fn native_return_values_map_to_distinct_statuses() {
        assert_eq!(common_dialog_status(true, 0), STATUS_OK);
        assert_eq!(common_dialog_status(false, 0), STATUS_CANCEL);
        assert_eq!(common_dialog_status(false, 0x3002), STATUS_ERROR);
        assert_eq!(message_box_status_choice(6), (STATUS_OK, CHOICE_YES));
        assert_eq!(message_box_status_choice(7), (STATUS_OK, CHOICE_NO));
        assert_eq!(message_box_status_choice(2), (STATUS_CANCEL, CHOICE_CANCEL));
        assert_eq!(message_box_status_choice(0), (STATUS_ERROR, CHOICE_NONE));
    }

    #[cfg(not(windows))]
    #[test]
    fn overlong_start_path_is_rejected_before_platform_dispatch() {
        let path = vec![b'x'; MAX_START_PATH_BYTES + 1];
        let request = NarwhalFileDialogRequestV1 {
            struct_size: size_of::<NarwhalFileDialogRequestV1>() as u32,
            abi_version: ABI_VERSION,
            dialog_kind: DIALOG_SAVE,
            reserved: 0,
            owner_window: 0,
            title: slice(b"Save"),
            start_path: slice(&path),
            filters: ptr::null(),
            filter_count: 0,
            output: ptr::null_mut(),
            output_capacity: 0,
        };
        let mut result = NarwhalDialogResultV1::new();
        // SAFETY: Request and result records remain live for the synchronous call.
        assert_eq!(
            unsafe { narwhal_platform_file_dialog_v1(&request, &mut result) },
            STATUS_ERROR
        );
        assert_eq!(result.error_code, ERROR_LIMIT_EXCEEDED);
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn exported_dialogs_are_unavailable_off_windows() {
        // Never reach the developer's real desktop portal from a test.
        std::env::set_var(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/narwhal-bus",
        );
        let request = NarwhalFileDialogRequestV1 {
            struct_size: size_of::<NarwhalFileDialogRequestV1>() as u32,
            abi_version: ABI_VERSION,
            dialog_kind: DIALOG_OPEN,
            reserved: 0,
            owner_window: 0,
            title: slice("Open 図面".as_bytes()),
            start_path: slice(b"/tmp"),
            filters: ptr::null(),
            filter_count: 0,
            output: ptr::null_mut(),
            output_capacity: 0,
        };
        let mut result = NarwhalDialogResultV1::new();
        // SAFETY: Request and result records remain live for the synchronous call.
        assert_eq!(
            unsafe { narwhal_platform_file_dialog_v1(&request, &mut result) },
            STATUS_UNAVAILABLE
        );
        assert_eq!(result.status, STATUS_UNAVAILABLE);

        let message = NarwhalMessageBoxRequestV1 {
            struct_size: size_of::<NarwhalMessageBoxRequestV1>() as u32,
            abi_version: ABI_VERSION,
            reserved0: 0,
            reserved1: 0,
            owner_window: 0,
            title: slice(b"Question"),
            message: slice(b"Continue?"),
        };
        let mut message_result = NarwhalMessageBoxResultV1::new();
        // SAFETY: Request and result records remain live for the synchronous call.
        assert_eq!(
            unsafe { narwhal_platform_message_box_v1(&message, &mut message_result) },
            STATUS_UNAVAILABLE
        );
        assert_eq!(message_result.choice, CHOICE_NONE);
    }
}
