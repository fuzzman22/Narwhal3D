"""Portable tests for Apple Silicon engineering staging and geometry paths."""
import hashlib
import base64
import json
import os
from pathlib import Path
import plistlib
import tempfile
import types
import unittest
from unittest.mock import patch

from scripts import assemble_macos_engineering as staging
from scripts import build_macos_runtime as runtime_build
from narwhal3d import native_geometry


class StagingTests(unittest.TestCase):
    def test_runtime_patch_inventory_includes_native_inputs(self):
        inputs = runtime_build.inputs(runtime_build.ROOT)
        for name in (*runtime_build.PY_PATCHES, *runtime_build.RUST_PATCHES, *runtime_build.ASSETS):
            self.assertIn("blender_patches/" + name, inputs)
        self.assertIn("blender_patches/native_painter/wm_narwhal_painter.cc", inputs)
        self.assertIn("native/host_core/host/wm_narwhal_startup.cc", inputs)

    def test_binary_marker_search_streams_with_overlap(self):
        with tempfile.TemporaryDirectory() as temp:
            binary = Path(temp) / "binary"
            binary.write_bytes(b"x" * 100 + b"NARWHAL_MARKER" + b"y" * 100)
            self.assertTrue(runtime_build.contains(binary, "NARWHAL_MARKER"))
            self.assertFalse(runtime_build.contains(binary, "NARWHAL_OTHER"))

    def test_stage_prepared_inputs(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "source"
            source.mkdir()
            (source / "launch").mkdir()
            (source / "launch/bootstrap.py").write_text("bootstrap")
            (source / "packaging/macos").mkdir(parents=True)
            (source / "blender_patches").mkdir()
            icon = b"example icon"
            (source / "blender_patches/narwhal3d_window_icons.json").write_text(json.dumps({
                "icons": {"macos": {"base64": base64.b64encode(icon).decode(),
                                    "sha256": hashlib.sha256(icon).hexdigest()}}}))
            cache = root / "wheels"
            cache.mkdir()
            (cache / "example.whl").write_bytes(b"wheel")
            (source / "packaging/macos/arm64-wheels.lock.json").write_text(json.dumps({
                "schema": 1, "platform": "macos-arm64", "python": "3.13",
                "minimum_os": "14.0", "artifacts": [{"filename": "example.whl",
                    "size": 5, "sha256": hashlib.sha256(b"wheel").hexdigest()}]}))
            runtime = root / "Blender.app"
            executable = runtime / "Contents/MacOS/Blender"
            executable.parent.mkdir(parents=True)
            executable.write_bytes(b"runtime")
            python = runtime / "Contents/Resources/5.2/python/bin/python3.13"
            python.parent.mkdir(parents=True)
            python.write_bytes(b"python")
            native = root / "native"
            (native / "occt").mkdir(parents=True)
            (native / "occt/libTKExample.dylib").write_bytes(b"occt")
            for name in staging.NATIVE_FILES:
                (native / name).write_bytes(name.encode())
            output = root / "output"

            def fake_run(*args, **kwargs):
                if args[0] == "rustc":
                    Path(args[args.index("-o") + 1]).write_bytes(b"launcher")
                if args[0] == "git":
                    return "revision" if "rev-parse" in args else ""
                return ""

            argv = ["stage", "--runtime-app", str(runtime), "--native-bin", str(native),
                    "--wheel-cache", str(cache), "--output", str(output), "--version", "0.4.12"]
            with patch.object(staging, "ROOT", source), patch.object(staging, "run", fake_run), \
                    patch.object(staging, "tracked_payload", return_value=[Path("launch/bootstrap.py")]), \
                    patch.object(staging.platform, "system", return_value="Darwin"), \
                    patch.object(staging.platform, "machine", return_value="arm64"), \
                    patch("sys.argv", argv):
                staging.main()
            bundle = output / "Narwhal 3D.app"
            self.assertEqual((bundle / "Contents/Resources/narwhal.icns").read_bytes(), icon)
            self.assertEqual((bundle / "Contents/MacOS/Narwhal3D").read_bytes(), b"launcher")
            report = json.loads((output / "engineering-build.json").read_text())
            self.assertEqual(report["status"], "engineering-unqualified")
            self.assertEqual(report["inventory"], staging.bundle_inventory(bundle))

    def test_absolute_build_path_dependencies_are_relocated_to_rpath(self):
        with tempfile.TemporaryDirectory() as temp:
            binary = Path(temp) / "libnarwhal_geometry_core.dylib"
            binary.write_bytes(b"mach-o")
            otool = "\n".join([
                f"{binary}:",
                "\t/DLC/OCP/.dylibs/libTKernel.8.0.1.dylib (compatibility version 8.0.0, current version 8.0.1)",
                "\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1351.0.0)",
            ])
            calls = []

            def fake_run(*args, **kwargs):
                calls.append(args)
                return otool

            with patch.object(staging, "run", fake_run):
                self.assertTrue(staging.relocate_dependencies(
                    binary, {"libTKernel.8.0.1.dylib": "@rpath/libTKernel.8.0.1.dylib"}))
                self.assertIn(("install_name_tool", "-change",
                               "/DLC/OCP/.dylibs/libTKernel.8.0.1.dylib",
                               "@rpath/libTKernel.8.0.1.dylib", str(binary)), calls)

    def test_wheel_lock_checks_size_and_digest(self):
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp)
            wheel = cache / "example.whl"
            wheel.write_bytes(b"wheel")
            lock = {"schema": 1, "platform": "macos-arm64", "python": "3.13",
                    "minimum_os": "14.0", "artifacts": [
                        {"filename": wheel.name, "size": 5,
                         "sha256": hashlib.sha256(b"wheel").hexdigest()}]}
            self.assertEqual(staging.wheel_paths(lock, cache), [wheel])
            wheel.write_bytes(b"other")
            with self.assertRaisesRegex(ValueError, "mismatched"):
                staging.wheel_paths(lock, cache)
            lock["artifacts"][0]["filename"] = "../example.whl"
            with self.assertRaisesRegex(ValueError, "filename"):
                staging.wheel_paths(lock, cache)

    def test_inventory_detects_changed_files_and_links(self):
        with tempfile.TemporaryDirectory() as temp:
            bundle = Path(temp) / "Test.app"
            bundle.mkdir()
            (bundle / "file").write_bytes(b"one")
            (bundle / "link").symlink_to("file")
            before = staging.bundle_inventory(bundle)
            self.assertEqual(before["link"], {"link": "file"})
            (bundle / "file").write_bytes(b"two")
            self.assertNotEqual(before, staging.bundle_inventory(bundle))

    def test_mounted_dmg_is_detached_after_mismatch(self):
        with tempfile.TemporaryDirectory() as temp:
            volume = Path(temp)
            (volume / "Test.app").mkdir()
            (volume / "Test.app/file").write_bytes(b"changed")
            data = plistlib.dumps({"system-entities": [
                {"mount-point": str(volume), "dev-entry": "/dev/disk-test"}]})
            with patch.object(staging, "run") as run, patch.object(
                    staging.subprocess, "check_output", return_value=data):
                with self.assertRaisesRegex(ValueError, "differs"):
                    staging.verify_dmg(Path("test.dmg"), Path("Test.app"), {})
            self.assertEqual(run.call_args.args, ("hdiutil", "detach", "/dev/disk-test"))


class GeometryPlatformTests(unittest.TestCase):
    def test_library_and_runtime_key(self):
        for system, name, key in [
            ("darwin", "libnarwhal_geometry_core.dylib", "macos-arm64"),
            ("win32", "narwhal_geometry_core.dll", "windows-x86_64"),
            ("linux", "libnarwhal_geometry_core.so", "linux-x86_64"),
        ]:
            with patch.object(native_geometry.sys, "platform", system), patch.object(
                    native_geometry.os, "uname", return_value=types.SimpleNamespace(machine="arm64"),
                    create=True):
                self.assertEqual(native_geometry._library_name(), name)
                self.assertEqual(native_geometry._platform_key(), key)


if __name__ == "__main__":
    unittest.main()
