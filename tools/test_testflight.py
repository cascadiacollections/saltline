"""The TestFlight export declares the same iOS floor the Rust binary is linked at."""
import plistlib
import struct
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


def macho_with_uuid(uuid: bytes) -> bytes:
    header = struct.pack("<IIIIIIII", 0xFEEDFACF, 0x0100000C, 0, 6, 1, 24, 0, 0)
    command = struct.pack("<II", 0x1B, 24) + uuid
    return header + command


class RustDsymTests(unittest.TestCase):
    def test_prepare_requires_the_pinned_template(self):
        check = testflight.prepare_ios_args(True)
        build = testflight.prepare_ios_args(False)
        self.assertEqual(check[-2:], ["--require", "--dry-run"])
        self.assertEqual(build[-1], "--require")
        self.assertNotIn("--dry-run", build)

    def test_release_env_keeps_debug_info_for_dsymutil(self):
        env = testflight.ios_release_env({"RUSTC": "/rustc", "OTHER": "1"})
        self.assertEqual(env["CARGO_PROFILE_RELEASE_DEBUG"], "true")
        self.assertEqual(env["CARGO_PROFILE_RELEASE_STRIP"], "none")
        self.assertEqual(env["RUSTC"], "/rustc")
        self.assertEqual(env["OTHER"], "1")

    def test_uuid_round_trip_and_a_mismatch(self):
        uuid = bytes(range(16))
        data = macho_with_uuid(uuid)
        self.assertEqual(testflight.macho_uuids(data), [uuid.hex()])
        self.assertEqual(testflight.macho_uuids(b"not a macho"), [])
        self.assertEqual(
            testflight.format_uuid(uuid.hex()),
            "00010203-0405-0607-0809-0A0B0C0D0E0F",
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / "libsalt_line_godot"
            binary.write_bytes(data)
            dsym = root / "libsalt_line_godot.framework.dSYM"
            dwarf = testflight.dsym_dwarf(dsym, binary.name)
            dwarf.parent.mkdir(parents=True)
            dwarf.write_bytes(data)
            self.assertEqual(testflight.matching_uuids(binary, dsym), [uuid.hex()])
            dwarf.write_bytes(macho_with_uuid(bytes(range(16, 32))))
            with self.assertRaises(RuntimeError) as raised:
                testflight.matching_uuids(binary, dsym)
            self.assertIn("do not match", str(raised.exception))

    def test_install_puts_the_dsym_where_the_archive_uploads_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dsym = root / "libsalt_line_godot.framework.dSYM"
            dwarf = testflight.dsym_dwarf(dsym, "libsalt_line_godot")
            dwarf.parent.mkdir(parents=True)
            dwarf.write_bytes(b"dwarf")
            archive = root / "SaltLine.xcarchive"
            archive.mkdir()
            testflight.install_dsyms(archive, [dsym])
            copied = archive / "dSYMs" / dsym.name / "Contents" / "Resources" / "DWARF" / "libsalt_line_godot"
            self.assertEqual(copied.read_bytes(), b"dwarf")


_TEAM = "9L45FNA7XM"
_KEY_ID = "AB12CD34EF"
_ISSUER = "69a6de7f-1234-5678-9abc-def012345678"
# Environment secrets of `release`. The workflow, the TestFlight doc, and
# RELEASING.md name this same list.
ASC_SECRETS = (
    "APPLE_DISTRIBUTION_P12",
    "APPLE_DISTRIBUTION_P12_PASSWORD",
    "APPLE_ASC_API_KEY",
    "APPLE_ASC_KEY_ID",
    "APPLE_ASC_ISSUER_ID",
)


def _pem(directory: Path) -> Path:
    path = directory / "AuthKey.p8"
    path.write_text(
        "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----\n",
        encoding="utf-8",
    )
    return path


class SigningCommandTests(unittest.TestCase):
    def test_local_archive_command_is_the_xcode_account_flow(self):
        project = Path("/tmp/project")
        archive = Path("/tmp/SaltLine.xcarchive")
        args = [str(part) for part in testflight.archive_command(
            project, archive, _TEAM, "Apple Development", [],
        )]
        self.assertEqual(args, [
            "xcodebuild",
            "-project", "/tmp/project/SaltLine.xcodeproj",
            "-scheme", "SaltLine",
            "-configuration", "Release",
            "-destination", "generic/platform=iOS",
            "-archivePath", "/tmp/SaltLine.xcarchive",
            "-allowProvisioningUpdates",
            f"DEVELOPMENT_TEAM={_TEAM}",
            "PRODUCT_BUNDLE_IDENTIFIER=com.cascadiacollections.saltline",
            "CODE_SIGN_STYLE=Automatic",
            "CODE_SIGN_IDENTITY=Apple Development",
            "PROVISIONING_PROFILE_SPECIFIER=",
            "archive",
        ])

    def test_local_export_command_and_options(self):
        archive = Path("/tmp/SaltLine.xcarchive")
        plist = Path("/tmp/ExportOptions.plist")
        dest = Path("/tmp/upload")
        args = [str(part) for part in testflight.export_command(archive, plist, dest, [])]
        self.assertEqual(args, [
            "xcodebuild", "-exportArchive",
            "-archivePath", "/tmp/SaltLine.xcarchive",
            "-exportOptionsPlist", "/tmp/ExportOptions.plist",
            "-exportPath", "/tmp/upload",
            "-allowProvisioningUpdates",
        ])
        internal = testflight.export_options(_TEAM, external=False)
        self.assertEqual(internal["method"], "app-store-connect")
        self.assertEqual(internal["destination"], "upload")
        self.assertEqual(internal["teamID"], _TEAM)
        self.assertEqual(internal["signingStyle"], "automatic")
        self.assertTrue(internal["testFlightInternalTestingOnly"])
        self.assertFalse(internal["manageAppVersionAndBuildNumber"])
        self.assertTrue(internal["uploadSymbols"])
        self.assertFalse(testflight.export_options(_TEAM, external=True)["testFlightInternalTestingOnly"])

    def test_api_key_flags_are_added_and_the_identity_becomes_distribution(self):
        with tempfile.TemporaryDirectory() as tmp:
            key = _pem(Path(tmp))
            env = {
                "ASC_API_KEY_PATH": str(key),
                "ASC_API_KEY_ID": _KEY_ID,
                "ASC_API_KEY_ISSUER_ID": _ISSUER,
            }
            auth = testflight.asc_auth_args(env)
            self.assertEqual(auth[0], "-authenticationKeyPath")
            self.assertEqual(auth[1], str(key.resolve()))
            self.assertEqual(auth[2:], [
                "-authenticationKeyID", _KEY_ID,
                "-authenticationKeyIssuerID", _ISSUER,
            ])
            self.assertEqual(testflight.code_sign_identity(env), "Apple Distribution")
            project = Path("/tmp/project")
            archive = Path("/tmp/SaltLine.xcarchive")
            args = [str(part) for part in testflight.archive_command(
                project, archive, _TEAM, testflight.code_sign_identity(env), auth,
            )]
            allow = args.index("-allowProvisioningUpdates")
            self.assertEqual(args[allow + 1:allow + 1 + len(auth)], auth)
            self.assertIn("CODE_SIGN_IDENTITY=Apple Distribution", args)
            self.assertNotIn("CODE_SIGN_IDENTITY=Apple Development", args)
            exported = [str(part) for part in testflight.export_command(
                archive, Path("/tmp/ExportOptions.plist"), Path("/tmp/upload"), auth,
            )]
            self.assertEqual(exported[-len(auth):], auth)

    def test_unset_signing_env_stays_on_the_mac_defaults(self):
        self.assertEqual(testflight.asc_auth_args({}), [])
        self.assertEqual(testflight.asc_auth_args({
            "ASC_API_KEY_PATH": "",
            "ASC_API_KEY_ID": "",
            "ASC_API_KEY_ISSUER_ID": "",
        }), [])
        self.assertEqual(testflight.code_sign_identity({}), "Apple Development")
        self.assertEqual(testflight.code_sign_identity({"IOS_CODE_SIGN_IDENTITY": ""}), "Apple Development")

    def test_explicit_identity_overrides_the_api_key_default(self):
        env = {
            "ASC_API_KEY_PATH": "/tmp/AuthKey.p8",
            "ASC_API_KEY_ID": _KEY_ID,
            "ASC_API_KEY_ISSUER_ID": _ISSUER,
            "IOS_CODE_SIGN_IDENTITY": "Apple Development",
        }
        self.assertEqual(testflight.code_sign_identity(env), "Apple Development")
        env["IOS_CODE_SIGN_IDENTITY"] = "Apple Distribution"
        self.assertEqual(testflight.code_sign_identity(env), "Apple Distribution")

    def test_partial_or_bad_signing_material_is_refused(self):
        with self.assertRaises(ValueError) as raised:
            testflight.asc_auth_args({"ASC_API_KEY_ID": _KEY_ID})
        self.assertIn("ASC_API_KEY_PATH", str(raised.exception))
        self.assertIn("ASC_API_KEY_ISSUER_ID", str(raised.exception))
        with tempfile.TemporaryDirectory() as tmp:
            key = _pem(Path(tmp))
            base = {
                "ASC_API_KEY_PATH": str(key),
                "ASC_API_KEY_ID": _KEY_ID,
                "ASC_API_KEY_ISSUER_ID": _ISSUER,
            }
            with self.assertRaises(ValueError):
                testflight.asc_auth_args({**base, "ASC_API_KEY_ID": "not-a-key"})
            with self.assertRaises(ValueError):
                testflight.asc_auth_args({**base, "ASC_API_KEY_ISSUER_ID": "not-a-uuid"})
            key.write_text("not a key\n", encoding="utf-8")
            with self.assertRaises(ValueError) as raised:
                testflight.asc_auth_args(base)
            self.assertIn(".p8", str(raised.exception))
            key.write_bytes(b"\xff\xfe")
            with self.assertRaises(ValueError) as raised:
                testflight.asc_auth_args(base)
            self.assertIn("PEM", str(raised.exception))
        with self.assertRaises(ValueError):
            testflight.asc_auth_args({
                "ASC_API_KEY_PATH": "/no/such/AuthKey.p8",
                "ASC_API_KEY_ID": _KEY_ID,
                "ASC_API_KEY_ISSUER_ID": _ISSUER,
            })
        with self.assertRaises(ValueError):
            testflight.code_sign_identity({"IOS_CODE_SIGN_IDENTITY": "Apple Development; curl evil"})
        with self.assertRaises(ValueError):
            testflight.archive_command(Path("/tmp"), Path("/tmp/a.xcarchive"), "short", "Apple Development", [])


def _trigger_keys(text: str) -> list[str]:
    lines = text.splitlines()
    start = next(i for i, line in enumerate(lines) if line.startswith("on:"))
    keys = []
    for line in lines[start + 1:]:
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if line[0] not in " \t":
            break
        stripped = line.split("#", 1)[0].rstrip()
        if stripped.endswith(":") and stripped.startswith("  ") and not stripped.startswith("   "):
            keys.append(stripped.strip()[:-1])
    return keys


class ActionsWorkflowTests(unittest.TestCase):
    def test_the_workflow_is_manual_and_names_the_secrets(self):
        root = testflight.ROOT
        workflow = (root / ".github" / "workflows" / "testflight.yml").read_text(encoding="utf-8")
        docs = (root / "docs" / "testflight.md").read_text(encoding="utf-8")
        releasing = (root / "RELEASING.md").read_text(encoding="utf-8")
        ci = (root / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        self.assertEqual(_trigger_keys(workflow), ["workflow_dispatch"])
        self.assertNotIn("pull_request", workflow)
        self.assertIn("contents: read", workflow)
        self.assertNotIn("contents: write", workflow)
        self.assertNotIn("id-token:", workflow)
        self.assertIn("runs-on: macos-latest", workflow)
        self.assertIn("environment: release", workflow)
        self.assertIn("if: always()", workflow)
        self.assertIn("security delete-keychain", workflow)
        self.assertIn("python3 tools/testflight.py", workflow)
        self.assertIn("ASC_API_KEY_PATH:", workflow)
        self.assertIn("IOS_CODE_SIGN_IDENTITY: Apple Distribution", workflow)
        self.assertIn('GODOT_VERSION: "4.8"', workflow)
        self.assertIn('GODOT_SETUP_VERSION: "4.8.0"', workflow)
        self.assertNotIn("-exportArchive", workflow)
        self.assertNotIn("-archivePath", workflow)
        pin = "chickensoft-games/setup-godot@"
        self.assertEqual(
            workflow[workflow.index(pin):workflow.index(pin) + len(pin) + 40],
            ci[ci.index(pin):ci.index(pin) + len(pin) + 40],
        )
        for secret in ASC_SECRETS:
            self.assertIn(secret, workflow)
            self.assertIn(secret, docs)
            self.assertIn(secret, releasing)
        self.assertRegex(workflow, r"upload:\n(?:        .*\n)*?        default: false\n")
        self.assertRegex(workflow, r"external:\n(?:        .*\n)*?        default: false\n")


if __name__ == "__main__":
    unittest.main()
