#!/usr/bin/env python3
"""Stage an Apple Silicon engineering bundle from prepared inputs.

This does not qualify a release. See docs/macos-handoff.md.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
# The current Linux release helper set, excluding the unavailable Corel
# multiversion converter. These are input names for a native Darwin build.
NATIVE_FILES = (
    "libnarwhal_pure_core.dylib", "libnarwhal_selection_core.dylib",
    "libnarwhal_cdr_core.dylib", "libnarwhal_geometry_core.dylib",
    "libnarwhal_platform_core.dylib", "libnarwhal_application_core.dylib",
    "libnarwhal_ui_core.dylib", "narwhal-document-core", "narwhal-welcome",
    "narwhal-converter-supervisor", "libnarwhal_automation.dylib",
    "narwhal-automation", "narwhal-library-core", "narwhal-picture-trace",
    "narwhal-picture-pdf",
)


def sha(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(*args: str, **kwargs) -> str:
    return subprocess.check_output(args, text=True, **kwargs).strip()


def stage_binary(source: Path, destination: Path, *, sign: bool = True) -> None:
    """Copy one Mach-O, give it a relocatable install name, and re-sign it ad hoc.

    Cargo's linker records an absolute build path as a dylib's install name and
    ad-hoc signs the result; copying alone would ship that path and any later
    `install_name_tool` edit would invalidate the signature. `sign=False` keeps
    the bytes of an already-signed input whose hash a receipt pins.
    """
    shutil.copy2(source, destination)
    if destination.suffix == ".dylib":
        run("install_name_tool", "-id", f"@rpath/{destination.name}", str(destination))
    if sign:
        run("codesign", "--force", "--sign", "-", str(destination))
    run("codesign", "--verify", "--strict", str(destination))


def dependencies(binary: Path) -> list[str]:
    """Non-system install names of one Mach-O, in load order."""
    lines = run("otool", "-L", str(binary)).splitlines()[1:]
    return [line.strip().split(" (")[0] for line in lines
            if not line.strip().startswith(("/usr/lib/", "/System/"))]


def relocate_dependencies(binary: Path, staged: dict[str, str]) -> bool:
    """Rewrite absolute build-path dependencies to @rpath when their file is staged.

    The OCCT wheel records `/DLC/OCP/.dylibs/<name>`; a runtime linked against it
    before staging would otherwise look for the builder's path on the user's Mac.
    Returns whether the binary changed (and therefore needs re-signing).
    """
    changed = False
    for dependency in dependencies(binary):
        name = Path(dependency).name
        if dependency.startswith("@") or name not in staged:
            continue
        run("install_name_tool", "-change", dependency, f"@rpath/{name}", str(binary))
        changed = True
    return changed


def wheel_paths(lock: dict, cache: Path) -> list[Path]:
    if (lock.get("schema"), lock.get("platform"), lock.get("python"),
            lock.get("minimum_os")) != (1, "macos-arm64", "3.13", "14.0"):
        raise ValueError("unexpected wheel target")
    paths = []
    for item in lock["artifacts"]:
        name = item["filename"]
        if Path(name).name != name or name in (".", ".."):
            raise ValueError("invalid wheel filename")
        path = cache / name
        if not path.is_file() or path.stat().st_size != item["size"] or sha(path) != item["sha256"]:
            raise ValueError(f"missing or mismatched wheel {name}")
        paths.append(path)
    if not paths:
        raise ValueError("empty wheel lock")
    return paths


def tracked_payload(root: Path) -> list[Path]:
    raw = subprocess.check_output([
        "git", "-C", str(root), "ls-files", "-z", "--",
        "narwhal3d", "licenses", "LICENSE", "THIRD_PARTY_NOTICES",
        "CHANGELOG.md", "STATUS.md", "launch/bootstrap.py", "launch/check_native.py",
        "launch/narwhal3d.png",
    ])
    paths = [Path(os.fsdecode(name)) for name in raw.split(b"\0") if name]
    for relative in paths:
        if relative.is_absolute() or ".." in relative.parts or relative.parts[:3] == ("narwhal3d", "kernel", "bin") or relative == Path("narwhal3d/kernel/brep_writer.cpp"):
            raise ValueError(f"unexpected package source {relative}")
        path = root / relative
        if not path.is_file() or path.is_symlink():
            raise ValueError(f"missing or nonregular source {relative}")
    return paths


def bundle_inventory(bundle: Path) -> dict:
    entries = {}
    for path in sorted(bundle.rglob("*")):
        name = path.relative_to(bundle).as_posix()
        if path.is_symlink():
            entries[name] = {"link": os.readlink(path)}
        elif path.is_file():
            entries[name] = {"size": path.stat().st_size, "sha256": sha(path)}
    return entries


def verify_dmg(dmg: Path, bundle: Path, inventory: dict) -> None:
    run("hdiutil", "verify", str(dmg))
    raw = subprocess.check_output([
        "hdiutil", "attach", "-readonly", "-nobrowse", "-plist", str(dmg),
    ])
    entities = plistlib.loads(raw)["system-entities"]
    volume = next((entry for entry in entities if "mount-point" in entry), None)
    if volume is None:
        raise ValueError("DMG did not mount a volume")
    try:
        mounted = Path(volume["mount-point"]) / bundle.name
        if not mounted.is_dir() or bundle_inventory(mounted) != inventory:
            raise ValueError("mounted DMG application differs from staged bundle")
    finally:
        run("hdiutil", "detach", volume["dev-entry"])


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("runtime-app", "native-bin", "wheel-cache", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--exact-save-helper", type=Path,
                        help="arm64 brep_writer ONBREP 1 helper to stage in kernel/bin")
    parser.add_argument("--document-observer", type=Path,
                        help="directory with the arm64 observer extension and build.json")
    parser.add_argument("--dmg", action="store_true", help="also create an engineering DMG")
    args = parser.parse_args()
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        parser.error("requires native Apple Silicon macOS")
    if not re.fullmatch(r"0\.4\.[0-9]+", args.version):
        parser.error("expected a 0.4.x preview version")
    runtime, native, cache, output = (getattr(args, name).resolve() for name in
                                     ("runtime_app", "native_bin", "wheel_cache", "output"))
    if output == ROOT or ROOT in output.parents or output.exists():
        parser.error("output must be a new directory outside the checkout")
    executable = runtime / "Contents/MacOS/Blender"
    for path in [executable, *(native / name for name in NATIVE_FILES)]:
        if not path.is_file() or path.is_symlink():
            parser.error(f"missing regular input {path}")
        run("lipo", str(path), "-verify_arch", "arm64")
    occt = native / "occt"
    libraries = sorted(occt.glob("*.dylib"))
    if not libraries:
        parser.error("native input must include the OCCT dylibs in occt/")
    for path in libraries:
        run("lipo", str(path), "-verify_arch", "arm64")
    lock = json.loads((ROOT / "packaging/macos/arm64-wheels.lock.json").read_text())
    wheels = wheel_paths(lock, cache)
    files = tracked_payload(ROOT)
    revision = run("git", "-C", str(ROOT), "rev-parse", "HEAD")
    dirty = bool(run("git", "-C", str(ROOT), "status", "--porcelain"))
    output.mkdir(parents=True)
    bundle = output / "Narwhal 3D.app"
    app = bundle / "Contents/Resources/app"
    app.mkdir(parents=True)
    for relative in files:
        dest = app / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / relative, dest)
    runtime_dest = bundle / "Contents/Resources/runtime/Blender.app"
    runtime_dest.parent.mkdir(parents=True)
    shutil.copytree(runtime, runtime_dest, symlinks=True)
    native_dest = app / "runtime/macos-arm64/bin"
    native_dest.mkdir(parents=True)
    for name in NATIVE_FILES:
        stage_binary(native / name, native_dest / name)
    shutil.copytree(occt, native_dest / "occt", symlinks=True)
    occt_names = {path.name for path in (native_dest / "occt").glob("*.dylib")}
    staged = {name: f"@rpath/{name}" for name in
              [*(path.name for path in native_dest.glob("*") if path.is_file()), *occt_names]}
    for path in sorted(native_dest.glob("*")):
        if path.is_file() and relocate_dependencies(path, staged):
            run("codesign", "--force", "--sign", "-", str(path))
    for path in sorted((native_dest / "occt").glob("*.dylib")):
        run("install_name_tool", "-id", f"@rpath/{path.name}", str(path))
        relocate_dependencies(path, staged)
        run("codesign", "--force", "--sign", "-", str(path))
    # Every remaining dependency must be system-provided or staged beside the binaries;
    # a leftover builder path would only fail on the user's Mac at load time.
    for path in [*native_dest.glob("*"), *(native_dest / "occt").glob("*.dylib")]:
        if not path.is_file():
            continue
        for dependency in dependencies(path):
            if dependency.startswith(("@rpath/", "@loader_path/")):
                if dependency.rsplit("/", 1)[-1] not in staged:
                    raise ValueError(f"unresolved dependency {dependency} in {path}")
            elif not dependency.startswith("@"):
                raise ValueError(f"absolute non-system dependency {dependency} in {path}")
    adjacent = app / "narwhal3d/native"
    adjacent.mkdir(parents=True, exist_ok=True)
    for name in ("libnarwhal_application_core.dylib", "libnarwhal_ui_core.dylib"):
        stage_binary(native / name, adjacent / name)
    observer = None
    if args.document_observer is not None:
        source = args.document_observer.resolve()
        extension = source / "_narwhal_document_observer.so"
        receipt = source / "build.json"
        if not extension.is_file() or extension.is_symlink() or not receipt.is_file():
            parser.error(f"missing observer extension or receipt in {source}")
        run("lipo", str(extension), "-verify_arch", "arm64")
        destination = adjacent / "document-observer"
        destination.mkdir()
        # The receipt pins the extension's hash, so keep its bytes exactly.
        stage_binary(extension, destination / extension.name, sign=False)
        shutil.copy2(receipt, destination / "build.json")
        observer = {"extension_sha256": sha(destination / extension.name),
                    "receipt_sha256": sha(destination / "build.json")}
    exact_save = None
    if args.exact_save_helper is not None:
        helper = args.exact_save_helper.resolve()
        if not helper.is_file() or helper.is_symlink():
            parser.error(f"missing regular exact-save helper {helper}")
        run("lipo", str(helper), "-verify_arch", "arm64")
        banner = run(str(helper), "--version")
        if not banner.startswith("brep_writer ONBREP 1"):
            parser.error(f"unexpected exact-save helper protocol: {banner!r}")
        kernel_bin = app / "narwhal3d/kernel/bin"
        kernel_bin.mkdir(parents=True, exist_ok=True)
        exact_save = kernel_bin / "brep_writer-macos-arm64"
        stage_binary(helper, exact_save)
    python_candidates = list(runtime_dest.glob("Contents/Resources/**/python/bin/python3.13"))
    if len(python_candidates) != 1:
        raise ValueError("expected exactly one bundled Python 3.13")
    python = python_candidates[0]
    run(str(python), "-I", "-B", "-c", "import sys; assert sys.version_info[:2] == (3, 13)")
    run(str(python), "-I", "-B", "-m", "ensurepip")
    run(str(python), "-I", "-B", "-m", "pip", "install", "--no-index",
        "--no-deps", "--no-compile", "--force-reinstall", *map(str, wheels))
    launcher = bundle / "Contents/MacOS/Narwhal3D"
    launcher.parent.mkdir(parents=True)
    run("rustc", "+1.95.0", "--edition=2021", "-C", "opt-level=2",
        str(ROOT / "packaging/macos/launcher/main.rs"), "-o", str(launcher),
        env=dict(os.environ, NARWHAL3D_BUILD_VERSION=args.version,
                 MACOSX_DEPLOYMENT_TARGET="14.0"))
    # The launcher lives inside the bundle, so codesign embeds a bundle seal in its
    # signature; the whole bundle is signed below once every resource is in place.
    run("codesign", "--force", "--sign", "-", str(launcher))
    icon = json.loads((ROOT / "blender_patches/narwhal3d_window_icons.json").read_text())["icons"]["macos"]
    import base64
    icon_bytes = base64.b64decode(icon["base64"], validate=True)
    if hashlib.sha256(icon_bytes).hexdigest() != icon["sha256"]:
        raise ValueError("application icon digest differs")
    (bundle / "Contents/Resources/narwhal.icns").write_bytes(icon_bytes)
    info = {"CFBundleExecutable": "Narwhal3D", "CFBundleIdentifier": "org.narwhal3d.Narwhal3D",
            "CFBundleName": "Narwhal 3D", "CFBundleDisplayName": "Narwhal 3D",
            "CFBundlePackageType": "APPL", "CFBundleShortVersionString": args.version,
            "CFBundleVersion": args.version, "CFBundleIconFile": "narwhal.icns",
            "LSMinimumSystemVersion": "14.0", "NSHighResolutionCapable": True}
    (bundle / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
    (bundle / "Contents/PkgInfo").write_bytes(b"APPL????")
    # Ad-hoc sign the finished bundle: the main executable's signature carries the
    # resource seal, so signing it alone (before the resources exist) never verifies.
    run("codesign", "--force", "--sign", "-", str(bundle))
    run("codesign", "--verify", str(bundle))
    report = {"schema": 1, "status": "engineering-unqualified", "version": args.version,
              "signature": {"kind": "ad-hoc", "verified": True},
              "source_revision": revision, "source_dirty": dirty,
              "native_inputs": {name: sha(native / name) for name in NATIVE_FILES},
              "occt_inputs": {path.name: sha(path) for path in libraries},
              "exact_save_helper": ({"name": exact_save.name, "sha256": sha(exact_save)}
                                    if exact_save is not None else None),
              "document_observer": observer,
              "wheel_lock": lock, "inventory": bundle_inventory(bundle),
              "limitations": ["Runtime and native input provenance not established",
                              "macOS runtime integration and document observer not qualified",
                              "GUI and document acceptance not run"]}
    if args.dmg:
        dmg = output / f"Narwhal_3D-{args.version}-macOS-arm64-engineering.dmg"
        with tempfile.TemporaryDirectory(prefix="nw-dmg-", dir=output) as temp:
            stage = Path(temp)
            run("ditto", str(bundle), str(stage / bundle.name))
            (stage / "Applications").symlink_to("/Applications", target_is_directory=True)
            run("hdiutil", "create", "-volname", "Narwhal 3D", "-srcfolder", str(stage),
                "-format", "UDZO", str(dmg))
        verify_dmg(dmg, bundle, report["inventory"])
        report["dmg"] = {"name": dmg.name, "sha256": sha(dmg), "size": dmg.stat().st_size}
    (output / "engineering-build.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"Engineering bundle staged at {bundle}")


if __name__ == "__main__":
    main()
