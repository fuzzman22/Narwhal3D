// SPDX-License-Identifier: GPL-3.0-or-later
//! Native entry point for the engineering Apple Silicon application bundle.
use std::os::unix::process::CommandExt;
use std::process::Command;

fn run() -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let contents = executable
        .parent()
        .and_then(|p| p.parent())
        .ok_or("launcher is outside an application bundle")?;
    let app = contents.join("Resources/app");
    let runtime = contents.join("Resources/runtime/Blender.app/Contents/MacOS/Blender");
    let native = app.join("runtime/macos-arm64/bin");
    let welcome = native.join("narwhal-welcome");
    let bootstrap = app.join("launch/bootstrap.py");
    for path in [&runtime, &welcome, &bootstrap] {
        if !path.is_file() {
            return Err(format!("Missing application component {}", path.display()));
        }
    }
    let mut command = Command::new(welcome);
    command
        .arg("--runtime")
        .arg(runtime)
        .arg("--bootstrap")
        .arg(bootstrap)
        .arg("--");
    command.args(
        std::env::args_os()
            .skip(1)
            .filter(|arg| !arg.to_string_lossy().starts_with("-psn_")),
    );
    for (variable, name) in [
        ("NARWHAL_PURE_CORE", "libnarwhal_pure_core.dylib"),
        ("NARWHAL_SELECTION_CORE", "libnarwhal_selection_core.dylib"),
        ("NARWHAL_CDR_CORE", "libnarwhal_cdr_core.dylib"),
        ("NARWHAL_GEOMETRY_CORE", "libnarwhal_geometry_core.dylib"),
        ("NARWHAL_PLATFORM_CORE", "libnarwhal_platform_core.dylib"),
        (
            "NARWHAL_APPLICATION_CORE",
            "libnarwhal_application_core.dylib",
        ),
        ("NARWHAL_UI_CORE_LIBRARY", "libnarwhal_ui_core.dylib"),
        ("NARWHAL_DOCUMENT_CORE", "narwhal-document-core"),
    ] {
        command.env(variable, native.join(name));
    }
    let mut paths = vec![native];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    command
        .env(
            "PATH",
            std::env::join_paths(paths).map_err(|e| e.to_string())?,
        )
        .env(
            "NARWHAL3D_VERSION",
            option_env!("NARWHAL3D_BUILD_VERSION").unwrap_or("development"),
        )
        .env("NARWHAL3D_PACKAGE_FORMAT", "macos-app")
        .env(
            "NARWHAL3D_PACKAGE_PATH",
            contents.parent().ok_or("missing bundle")?,
        )
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("NARWHAL3D_DEFER_FIRST_PRESENT", "1")
        .env("NARWHAL3D_STATUSBAR_HEIGHT", "37");
    Err(format!("Could not start Narwhal 3D: {}", command.exec()))
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
