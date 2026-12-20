# Apple Silicon packaging handoff

## Current state

Work continues on Apple Silicon. The repository has an older macOS implementation
in Git history, but commits `0a3f4a2b` and `fe63034b` retired its packaging
scripts and many runtime paths. The 0.4.8 DMG described in
`packaging/RELEASING.md` used an earlier, isolated source revision. It does
**not** qualify the current release line.

Live GitHub state was checked on 2026-12-20: #945 (macOS build) is OPEN and
unassigned, #1095 is OPEN, and PR #1096 is OPEN with head `59774a53`. This
checkout does not contain `59774a53` (it is a sibling branch), so the two
known portable-test failures below remain here; the final macOS branch is
based on that PR's branch. No owner conflict exists, and nothing was published.

## 2026-12-20 ARM64 session

Host: Apple Silicon Mac (macOS 26.6.2, 8 CPUs, 16 GB RAM, ~146 GB free).
Toolchain: Apple clang 21 from the Command Line Tools (no full Xcode; the
`metal` compiler is absent), CMake 4.4.4, Ninja 1.13.2, Rust 1.95.0 with the
`aarch64-apple-darwin` target. Git LFS, Ninja and flock were installed as build
prerequisites.

### Platform integration

- `native/platform_host`: `Os::MacOs`, `lib<stem>.dylib` names,
  `~/Library/Application Support` data/config bases, and available memory from
  `sysctl`. 8 unit tests pass on macOS.
- `native/platform_core`: native AppKit Open/Save/Message dialogs through the
  Objective-C runtime (`NSOpenPanel`, `NSSavePanel`, `NSAlert`) with an
  autorelease pool, a main-thread guard returning `STATUS_UNAVAILABLE` instead
  of touching AppKit off-thread, option-selector checks, UTF-16 filter decoding,
  extension mapping and Win32-compatible filter indices. CoreText supplies
  system font paths. 29 unit tests pass, including filter, thread-guard and
  font tests.
- `native/application_core`: macOS settings path
  (`Application Support/Narwhal3D/preferences.json`), `macos`/`darwin`
  platform parsing, and a dyld loaded-image inventory
  (`_dyld_image_count`/`_dyld_get_image_name`) replacing the former
  unsupported-platform refusal.
- `native/startup`: Darwin dylib naming and the `macos-arm64` development slot
  for native-core admission; 26 tests pass.
- `native/welcome`: macOS theme/settings path and Application Support data dir;
  its 10 theme tests pass.
- Python host integration: `darwin` library-name selection in the pure/ui/
  application/selection/geometry/platform-cdr loaders; `macos-arm64` runtime
  keys; `macos` platform keys; Application Support data dirs (file commands,
  document admission, session log, library store, document mirror, picture
  assets); toolkit, converter, CDR, document and library resolution; and
  `narwhal3d.sh` Darwin handling (`.dylib`, `aarch64-apple-darwin`).
- `native/document_observer` builds on macOS against the pinned rhino3dm
  8.35.0 sdist headers and openNURBS, and the stock macOS universal2 rhino3dm
  extension is now a pinned host in `native_document_observer._HOSTS`
  (`macos-arm64`, `.so`). Two Linux-only constructs were made portable behind
  `__APPLE__`: the compact spool refuses before creating scratch on Darwin
  (compact observation remains Linux-qualified), and the stat timestamp fields
  use `st_mtimespec`/`st_ctimespec`. The engineering receipt is staged under
  the ignored `artifacts/document-observer/macos-arm64/`.
- Fixed a duplicated 25-line `darwin` ternary in `native_preview.py` left by
  the earlier restoration.

### Native helper builds (real, on this Mac)

Built in external target directories for `aarch64-apple-darwin`: `pure_core`,
`selection_core`, `cdr_core`, `platform_core`, `document_core`,
`converter_supervisor`, `library_core`, `welcome`, `application_core`,
`ui_core`, `automation_core`, `picture_trace`, `picture_pdf` and
`geometry_core` (linked against the 77 OCCT dylibs from the pinned
`cadquery-ocp-novtk` macOS wheel, relocated to `@rpath`).

The `brep_writer ONBREP 1` exact-save helper was built natively from the pinned
openNURBS source (archive SHA-256 verified) and passed
`scripts/verify_brep_writer.py`: a valid 6-face box solid, four malformed
inputs refused.

The four pinned macOS wheels in `packaging/macos/arm64-wheels.lock.json` were
downloaded and SHA-256 verified into an external cache.

### Test results on macOS

- `narwhal-platform-host`: 8 passed.
- `narwhal-platform-core`: 29 passed.
- `narwhal-pure-core`: 1104 passed, 3 failed. All three are frozen
  bit-for-bit SDK fixtures captured on Linux (`arc_bbox_and_split`,
  `surface_record` evaluations): arm64 macOS libm differs in the last bit
  (one ULP in a bounding box, differing evaluation hashes). This is a real
  exact-parity gap on macOS, not a loader failure.
- `narwhal-selection-core`: 172 passed across its suites. `narwhal-cdr-core`:
  27 passed.
- `narwhal-ui-core`: 273 + 7 + 6 + 4 passed; the C11 header test now passes
  after fixing a nested `/*` in a block comment that clang rejects.
- `narwhal-application-core`: lib and integration suites pass after updating
  one Darwin-refusal expectation to the macOS path.
- `narwhal-converter-supervisor`: 7 unit + 5 `serve` integration tests pass.
  Darwin does not enforce `RLIMIT_AS`; the supervisor now treats that `EINVAL`
  as "no memory ceiling" instead of failing to spawn (the process group and
  deadline remain).
- `narwhal-document-core`: 37 + 5 integration tests pass. The Unix-socket test
  now uses a short `/tmp` root because macOS `sun_path` is 104 bytes.
- `narwhal-startup`: 26 passed.
- `narwhal-picture-trace`: 12 + 1 + 1 passed. `narwhal-picture-pdf`: 8 passed
  (the four Poppler rasterization tests are Linux-only and now gated).
- `narwhal-library-core`: 4 passed.
- `narwhal-source-tools`: 133 passed, 2 failed. Both failures are the
  `/proc/self/maps` and `/var`-symlink cases that PR #1096 fixes.
- `python3 -m unittest scripts.test_macos_engineering`: 8 passed.
- Fast-check Python suites pass on macOS: macro, native coords, numparse,
  toolbars (142 checks after a realpath comparison fix), kernel,
  native geometry, and the fast-checks guard. Two test-only host differences
  were fixed: `/var -> /private/var` comparisons and an x86-only NaN sign bit.
- Document registry suites against the macOS observer: baseline (12 tests),
  model, tracking, aliases (33 checks), picture and picture-around-curve all
  pass. `spike/test_file_commands.py` passes its path/dialog checks but fails
  its saved-object and modified-state checks (see blockers).
- 99 changed/untracked `narwhal3d` Python files import cleanly under CPython
  3.13 with the four macOS wheels installed.
- Startup native probes: pure-core, selection-core, CDR and exact Join PASS on
  arm64.
- Exact Cap: the supervisor now starts the worker on macOS, but the worker's
  filtered environment refused with "OpenCASCADE kernel is not installed at
  .../vendor/occt". The worker environment needs its own macOS qualification;
  there is no in-process fallback.
- A full engineering assembly and DMG rehearsal with a stand-in runtime
  completed: native staging, OCCT relocation, ad-hoc signing, wheel
  installation, launcher build, bundle signing, DMG creation and the
  mounted-inventory comparison all ran on this Mac.

### Runtime build

A disposable Blender checkout at `d13f752e3b9c4f8c261cda552b1021f8bcc0382c`
with `lib/macos_arm64` at `a76ef917b4849ba2b1b1deb1a643e131a884a63b` was
prepared outside the repository. Release datafiles were pulled over Git LFS
from `projects.blender.org` (the GitHub mirror serves no LFS objects). All
Narwhal patches applied and the host-core archive built. The CMake/Ninja
configure succeeded with the Command Line Tools SDK and is compiling with
4 jobs.

### Blockers and platform limits

- The macOS document observer is an engineering build against the stock
  rhino3dm host using the legacy observation path. It is not release-qualified:
  compact observation, master-lifetime tokens and the patched-snapshot mirror
  remain Linux-only, and `observer-qualify` still implements only Linux and
  Windows build paths.
- Exact Cap worker environment (see above).
- No full Xcode: Cycles' Metal kernels are compiled at runtime by Metal, so
  the offline build is not blocked, but final GPU/render acceptance is still
  required.
- Platform features that remain Linux-only and refuse cleanly: automation pump
  servicing, PDF picture rasterization (Poppler) and Corel multiversion
  conversion.
- The full `run_tests.sh` gate is Linux-runtime specific and has not been run
  against a macOS runtime.

## Earlier changes in the working tree

- Added `scripts/assemble_macos_engineering.py` and a Rust launcher under
  `packaging/macos/launcher/`. The assembler stages an engineering app from
  prepared native inputs, relocates Mach-O dependencies to `@rpath`, ad-hoc
  signs the bundle, installs locally cached pinned wheels, optionally creates a
  DMG, and compares the mounted DMG inventory with the staged app.
- Added `scripts/build_macos_runtime.py` for a prepared, disposable Blender
  checkout: it applies the current patch list, builds the host-core archive,
  configures the ARM64 runtime, checks the installed banner and native patch
  markers, and records input hashes.
- Restored the historical ARM64 wheel lock under `packaging/macos/`.
- Restored macOS OCCT library discovery, C++ linking and loader paths in
  `native/geometry_core/build.rs`.
- Added focused tests in `scripts/test_macos_engineering.py`.

## Remaining work

1. Finish the Blender runtime build, install it, and record its manifest.
2. Stage the real engineering bundle and DMG, then run startup, UI,
   rendering, geometry, dialogs and shutdown acceptance. Save/reopen and Undo
   also need the document observer.
3. Build a macOS document observer against a Mac rhino3dm host, or record an
   explicit product decision to ship without document observation on macOS.
4. Qualify the Cap worker environment and the remaining Linux-only services
   where the product needs them.
5. Establish source and toolchain provenance for every prepared input, then
   complete release qualification before any publication.

## Staging commands

```bash
python3 scripts/build_macos_runtime.py \
  --source /path/to/disposable/blender \
  --work /path/to/new-runtime-work --jobs 4
```

```bash
python3 scripts/assemble_macos_engineering.py \
  --runtime-app /path/to/Blender.app \
  --native-bin /path/to/native/bin \
  --wheel-cache /path/to/wheels \
  --exact-save-helper /path/to/brep_writer-macos-arm64 \
  --output /path/to/new-engineering-output \
  --version 0.4.12 --dmg
```

Choose the intended version when staging. The output directory must be new.
A failed run can leave partial output for inspection. Use a fresh output path
for the next attempt. The app and DMG remain unqualified engineering artifacts.
