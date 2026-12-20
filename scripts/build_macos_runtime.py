#!/usr/bin/env python3
"""Build a native Apple Silicon runtime from a prepared, disposable Blender checkout."""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import plistlib
import subprocess

ROOT = Path(__file__).resolve().parents[1]
BLENDER = "d13f752e3b9c4f8c261cda552b1021f8bcc0382c"
MAC_LIBS = "a76ef917b4849ba2b1b1deb1a643e131a884a63b"
PY_PATCHES = ("apply_narwhal3d_branding.py", "apply_app_drawn.py",
              "apply_deferred_first_present.py")
RUST_PATCHES = ("boundary_wire_patcher.rs", "apply_statusbar_height.rs",
                "apply_window_overlay.rs", "apply_preclose.rs", "apply_host_core.rs",
                "apply_native_startup.rs", "apply_native_painter.rs")
ASSETS = ("narwhal3d_app_icon.svg", "narwhal3d_window_icons.json")


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def contains(path, needle):
    """Whether a large binary contains `needle`, streamed with overlap."""
    needle = needle.encode()
    overlap = len(needle) - 1
    tail = b""
    with path.open("rb") as stream:
        while block := stream.read(8 * 1024 * 1024):
            if needle in tail + block:
                return True
            tail = (tail + block)[-overlap:] if overlap else b""
    return False


def inputs(root):
    paths = [root / "blender_patches" / name for name in (*PY_PATCHES, *RUST_PATCHES, *ASSETS)]
    paths += [p for p in (root / "blender_patches/native_painter").rglob("*") if p.is_file()]
    paths += [p for p in (root / "native/host_core").rglob("*")
              if p.is_file() and not set(p.relative_to(root).parts) & {"target", ".git", "__pycache__"}]
    return {p.relative_to(root).as_posix(): sha(p) for p in sorted(paths)}


def apply_patches(root, source, tools):
    patch_dir = root / "blender_patches"
    for name in PY_PATCHES:
        spec = importlib.util.spec_from_file_location(name[:-3], patch_dir / name)
        if spec is None or spec.loader is None:
            raise ValueError(f"cannot load {name}")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        if name == "apply_narwhal3d_branding.py":
            module.apply(str(source), str(patch_dir / ASSETS[0]))
        else:
            module.SRC = str(source / "source/blender")
            module.main()
    tools.mkdir()
    for name in RUST_PATCHES:
        executable = tools / Path(name).stem
        run("rustc", "+1.95.0", "--edition=2024", str(patch_dir / name), "-o", str(executable))
        run(str(executable), str(source / "source/blender"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path,
                        help="clean disposable Blender checkout with lib/macos_arm64 populated")
    parser.add_argument("--work", required=True, type=Path, help="new directory outside the project")
    parser.add_argument("--jobs", type=int, default=2)
    args = parser.parse_args()
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        parser.error("native Apple Silicon macOS is required")
    if not 1 <= args.jobs <= 4:
        parser.error("jobs must be 1..4")
    source, work = args.source.resolve(), args.work.resolve()
    if source == ROOT or ROOT in source.parents or work == ROOT or ROOT in work.parents:
        parser.error("source and work must be outside the project")
    if work.exists() or work == source or source in work.parents or work in source.parents:
        parser.error("work must be a new directory separate from the source")
    if output("git", "-C", str(source), "rev-parse", "HEAD") != BLENDER:
        parser.error("Blender revision differs from the pin")
    if output("git", "--no-optional-locks", "-C", str(source), "status", "--porcelain",
              "--untracked-files=no"):
        parser.error("Blender source must be clean; use a disposable checkout")
    libraries = source / "lib/macos_arm64"
    if output("git", "-C", str(libraries), "rev-parse", "HEAD") != MAC_LIBS:
        parser.error("macOS library revision differs from the pin")
    before = inputs(ROOT)
    work.mkdir(parents=True)
    (work / "patch-inputs.json").write_text(json.dumps(before, indent=2) + "\n")
    apply_patches(ROOT, source, work / "patch-tools")
    target = work / "host-core-target"
    run("cargo", "+1.95.0", "build", "--release", "--locked", "--offline",
        "--manifest-path", str(ROOT / "native/host_core/Cargo.toml"),
        "--target", "aarch64-apple-darwin", "--target-dir", str(target), "-j", str(args.jobs))
    archive = target / "aarch64-apple-darwin/release/libnarwhal_host_core.a"
    if not archive.is_file():
        raise ValueError("host core archive missing")
    build, install = work / "build", work / "install"
    run("cmake", "-S", str(source), "-B", str(build), "-G", "Ninja",
        "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_OSX_ARCHITECTURES=arm64",
        "-DCMAKE_OSX_DEPLOYMENT_TARGET=14.0", "-DWITH_INSTALL_PORTABLE=ON",
        f"-DCMAKE_INSTALL_PREFIX={install}", f"-DNARWHAL_HOST_CORE_ARCHIVE={archive}")
    run("cmake", "--build", str(build), "--parallel", str(args.jobs))
    run("cmake", "--install", str(build))
    apps = list(install.glob("*.app"))
    if len(apps) != 1:
        raise ValueError("expected one installed runtime app")
    info = plistlib.loads((apps[0] / "Contents/Info.plist").read_bytes())
    executable = apps[0] / "Contents/MacOS" / info["CFBundleExecutable"]
    banner = output(str(executable), "--version")
    if not banner.startswith("Narwhal 3D 5.2.2"):
        raise ValueError("unexpected runtime version")
    for marker in (" - Narwhal 3D", "Narwhal 3D quit",
                   "NARWHAL3D_DEFER_FIRST_PRESENT", "NARWHAL3D_STATUSBAR_HEIGHT",
                   "NARWHAL_HOST_CORE_PILOT_V1", "NARWHAL_NATIVE_STARTUP_V1",
                   "NARWHAL_NATIVE_PAINTER_V1"):
        if not contains(executable, marker):
            raise ValueError(f"runtime lacks native marker {marker!r}")
    if inputs(ROOT) != before:
        raise ValueError("patch inputs changed during build")
    try:
        toolchain = output("xcodebuild", "-version")
    except (FileNotFoundError, subprocess.CalledProcessError):
        # Command Line Tools alone are a supported developer setup; record what is installed.
        toolchain = output("xcrun", "clang", "--version")
    receipt = {"schema": 1, "blender": BLENDER, "mac_libraries": MAC_LIBS,
               "patch_inputs": before, "architecture": "arm64", "banner": banner,
               "executable_sha256": sha(executable), "host_archive_sha256": sha(archive),
               "xcode": toolchain}
    (install / "native-runtime-build.json").write_text(json.dumps(receipt, indent=2) + "\n")
    print(f"Runtime installed at {apps[0]}. Application qualification remains pending.")


if __name__ == "__main__":
    main()
