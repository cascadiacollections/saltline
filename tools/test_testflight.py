"""The TestFlight export declares the same iOS floor the Rust binary is linked at."""
import plistlib
import tempfile
import unittest
from pathlib import Path

import testflight


# Godot 4.7.2's _convert_to_framework template, with its platform floor filled in.
GODOT_FRAMEWORK_PLIST = """<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
    <key>CFBundleIdentifier</key>
    <string>com.cascadiacollections.saltline.framework.libsalt-line-godot</string>
    <key>CFBundleName</key>
    <string>libsalt_line_godot</string>
    <key>CFBundleExecutable</key>
    <string>libsalt_line_godot</string>
    <key>DTPlatformName</key>
    <string>iphoneos</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>CFBundlePackageType</key>
    <string>FMWK</string>
    <key>MinimumOSVersion</key>
    <string>15.0</string>
  </dict>
</plist>"""


class FrameworkMinimumOSTests(unittest.TestCase):
    def test_godot_platform_floor_is_raised_to_the_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp)
            framework = project / "SaltLine" / "dylibs" / "libsalt_line_godot.framework"
            framework.mkdir(parents=True)
            info = framework / "Info.plist"
            info.write_text(GODOT_FRAMEWORK_PLIST, encoding="utf-8")
            app_info = project / "SaltLine" / "SaltLine-Info.plist"
            with app_info.open("wb") as f:
                plistlib.dump({"CFBundleShortVersionString": "0.2.0"}, f)
            before = app_info.read_bytes()
            testflight.align_framework_minimum_os(project)
            with info.open("rb") as f:
                metadata = plistlib.load(f)
            self.assertEqual(metadata["MinimumOSVersion"], testflight.IOS_MIN)
            self.assertEqual(metadata["CFBundlePackageType"], "FMWK")
            self.assertEqual(metadata["CFBundleExecutable"], "libsalt_line_godot")
            self.assertEqual(metadata["DTPlatformName"], "iphoneos")
            self.assertEqual(app_info.read_bytes(), before)

    def test_a_missing_framework_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(RuntimeError) as raised:
                testflight.align_framework_minimum_os(Path(tmp))
            self.assertIn("framework", str(raised.exception))

    def test_a_framework_without_an_info_plist_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            framework = Path(tmp) / "libsalt_line_godot.framework"
            framework.mkdir()
            with self.assertRaises(RuntimeError) as raised:
                testflight.align_framework_minimum_os(Path(tmp))
            self.assertIn("Info.plist", str(raised.exception))

    def test_the_app_preset_and_justfile_already_use_the_same_floor(self):
        preset = (testflight.ROOT / "export_presets.cfg").read_text(encoding="utf-8")
        self.assertEqual(preset.count("application/min_ios_version="), 1)
        self.assertIn(f'application/min_ios_version="{testflight.IOS_MIN}"', preset)
        just = (testflight.ROOT / "Justfile").read_text(encoding="utf-8")
        self.assertIn(f'ios_min := "{testflight.IOS_MIN}"', just)
        self.assertEqual(testflight.IOS_MIN, "16.0")


if __name__ == "__main__":
    unittest.main()
