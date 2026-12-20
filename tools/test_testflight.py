"""The TestFlight export declares the same iOS floor the Rust binary is linked at."""
import base64
import contextlib
import email.message
import io
import json
import plistlib
import re
import stat
import struct
import subprocess
import tempfile
import unittest
import urllib.error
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
# Organization secrets of cascadiacollections. The workflow, the TestFlight
# doc, and RELEASING.md name this same list. ShoutKit and Racer use it too.
ASC_SECRETS = (
    "APP_STORE_CONNECT_API_KEY_ID",
    "APP_STORE_CONNECT_ISSUER_ID",
    "APP_STORE_CONNECT_API_KEY_P8",
    "APPLE_DISTRIBUTION_CERTIFICATE_P12_BASE64",
    "APPLE_DISTRIBUTION_CERTIFICATE_PASSWORD",
)
STALE_SECRET_NAMES = (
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
        self.assertEqual(testflight.upload_destination(False), "upload")
        self.assertEqual(internal["teamID"], _TEAM)
        self.assertEqual(internal["signingStyle"], "automatic")
        self.assertTrue(internal["testFlightInternalTestingOnly"])
        self.assertFalse(internal["manageAppVersionAndBuildNumber"])
        self.assertTrue(internal["uploadSymbols"])
        self.assertFalse(testflight.export_options(_TEAM, external=True)["testFlightInternalTestingOnly"])
        with self.assertRaises(ValueError):
            testflight.export_options(_TEAM, external=False, destination="upload; rm")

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
                profile_name="Salt Line App Store",
            )]
            self.assertNotIn("-allowProvisioningUpdates", args)
            self.assertNotIn("-authenticationKeyPath", args)
            self.assertIn("CODE_SIGN_STYLE=Manual", args)
            self.assertIn("CODE_SIGN_IDENTITY=Apple Distribution", args)
            self.assertNotIn("CODE_SIGN_IDENTITY=Apple Development", args)
            self.assertIn("PROVISIONING_PROFILE_SPECIFIER=Salt Line App Store", args)
            managed = [str(part) for part in testflight.archive_command(
                project, archive, _TEAM, "Apple Distribution", auth, xcode_managed=True,
            )]
            self.assertIn("-allowProvisioningUpdates", managed)
            self.assertIn("CODE_SIGN_STYLE=Automatic", managed)
            self.assertIn("CODE_SIGN_IDENTITY=", managed)
            self.assertNotIn("CODE_SIGN_IDENTITY=Apple Distribution", managed)
            self.assertIn("PROVISIONING_PROFILE_SPECIFIER=", managed)
            start = managed.index("-authenticationKeyPath")
            self.assertEqual(managed[start:start + len(auth)], auth)
            with self.assertRaises(ValueError):
                testflight.archive_command(
                    project, archive, _TEAM, "Apple Distribution", auth,
                )
            exported = [str(part) for part in testflight.export_command(
                archive, Path("/tmp/ExportOptions.plist"), Path("/tmp/upload"), auth,
                allow_provisioning_updates=False,
            )]
            self.assertNotIn("-allowProvisioningUpdates", exported)
            self.assertEqual(exported[-len(auth):], auth)
            options = testflight.export_options(
                _TEAM, external=False, destination="export",
                profile_name="Salt Line App Store",
            )
            self.assertEqual(options["signingStyle"], "manual")
            self.assertEqual(options["signingCertificate"], "Apple Distribution")
            self.assertEqual(
                options["provisioningProfiles"],
                {"com.cascadiacollections.saltline": "Salt Line App Store"},
            )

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


_PEM_TEXT = "-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----\n"


class ApiKeyUploadTests(unittest.TestCase):
    def test_the_secret_accepts_pem_or_base64_of_pem(self):
        self.assertEqual(testflight.normalize_asc_api_key(_PEM_TEXT), _PEM_TEXT)
        self.assertEqual(testflight.normalize_asc_api_key(_PEM_TEXT.strip()), _PEM_TEXT)
        crlf = _PEM_TEXT.replace("\n", "\r\n")
        self.assertEqual(testflight.normalize_asc_api_key(crlf), _PEM_TEXT)
        ec = "-----BEGIN EC PRIVATE KEY-----\nMIIB\n-----END EC PRIVATE KEY-----\n"
        self.assertEqual(testflight.normalize_asc_api_key(ec), ec)
        encoded = base64.b64encode(_PEM_TEXT.encode()).decode()
        self.assertEqual(testflight.normalize_asc_api_key(encoded), _PEM_TEXT)
        wrapped = "\n".join(encoded[i:i + 16] for i in range(0, len(encoded), 16))
        self.assertEqual(testflight.normalize_asc_api_key(wrapped), _PEM_TEXT)
        for bad in ("", "   ", "not a key", base64.b64encode(b"not a key").decode()):
            with self.assertRaises(ValueError):
                testflight.normalize_asc_api_key(bad)
        captured = io.StringIO()
        with contextlib.redirect_stdout(captured):
            with self.assertRaises(SystemExit):
                testflight.write_api_key_file("not a key", "/tmp/should-not-write.p8")
        self.assertIn("::error::", captured.getvalue())
        self.assertNotIn("not a key", captured.getvalue())

    def test_write_api_key_file_stores_pem_without_printing_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "AuthKey.p8"
            testflight.write_api_key_file(base64.b64encode(_PEM_TEXT.encode()).decode(), dest)
            self.assertEqual(dest.read_text(encoding="utf-8"), _PEM_TEXT)
            self.assertEqual(stat.S_IMODE(dest.stat().st_mode), 0o600)

    def test_api_key_upload_exports_an_ipa_and_calls_altool(self):
        self.assertEqual(testflight.upload_destination(True), "export")
        exported = testflight.export_options(_TEAM, external=False, destination="export")
        self.assertEqual(exported["destination"], "export")
        self.assertTrue(exported["testFlightInternalTestingOnly"])
        self.assertFalse(
            testflight.export_options(_TEAM, external=True, destination="export")[
                "testFlightInternalTestingOnly"
            ]
        )
        ipa = Path("/tmp/SaltLine.ipa")
        self.assertEqual(
            [str(part) for part in testflight.altool_upload_command(ipa, _KEY_ID, _ISSUER)],
            [
                "xcrun", "altool", "--upload-app", "--type", "ios",
                "--file", "/tmp/SaltLine.ipa",
                "--apiKey", _KEY_ID,
                "--apiIssuer", _ISSUER,
            ],
        )
        with self.assertRaises(ValueError):
            testflight.altool_upload_command(ipa, "not-a-key", _ISSUER)
        with self.assertRaises(ValueError):
            testflight.altool_upload_command(ipa, _KEY_ID, "not-a-uuid")

    def test_one_ipa_is_required(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(RuntimeError):
                testflight.exported_ipa(root)
            ipa = root / "SaltLine.ipa"
            ipa.write_bytes(b"ipa")
            self.assertEqual(testflight.exported_ipa(root), ipa)
            (root / "Other.ipa").write_bytes(b"other")
            with self.assertRaises(RuntimeError):
                testflight.exported_ipa(root)

    def test_altool_key_copies_are_removed_and_an_existing_key_is_kept(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "AuthKey.p8"
            source.write_text(_PEM_TEXT, encoding="utf-8")
            ipa = root / "SaltLine.ipa"
            ipa.write_bytes(b"ipa")
            work = root / "work"
            home = root / "home"
            seen = {}

            def fake_run(args, cwd, check):
                seen["args"] = args
                seen["cwd"] = Path(cwd)
                local = Path(cwd) / "private_keys" / f"AuthKey_{_KEY_ID}.p8"
                home_key = home / ".appstoreconnect" / "private_keys" / f"AuthKey_{_KEY_ID}.p8"
                self.assertEqual(local.read_text(encoding="utf-8"), _PEM_TEXT)
                self.assertEqual(home_key.read_text(encoding="utf-8"), _PEM_TEXT)
                self.assertTrue(check)

            testflight.upload_with_altool(
                ipa, source, _KEY_ID, _ISSUER, work, home=home, runner=fake_run,
            )
            self.assertEqual(seen["args"][0:4], ["xcrun", "altool", "--upload-app", "--type"])
            self.assertEqual(seen["cwd"], work)
            self.assertFalse((work / "private_keys" / f"AuthKey_{_KEY_ID}.p8").exists())
            self.assertFalse(
                (home / ".appstoreconnect" / "private_keys" / f"AuthKey_{_KEY_ID}.p8").exists()
            )
            self.assertTrue(source.is_file())

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            home = root / "home"
            kept = home / ".appstoreconnect" / "private_keys" / f"AuthKey_{_KEY_ID}.p8"
            kept.parent.mkdir(parents=True)
            kept.write_text(_PEM_TEXT, encoding="utf-8")
            ipa = root / "SaltLine.ipa"
            ipa.write_bytes(b"ipa")
            testflight.upload_with_altool(
                ipa, kept, _KEY_ID, _ISSUER, root / "work", home=home, runner=lambda *args, **kwargs: None,
            )
            self.assertEqual(kept.read_text(encoding="utf-8"), _PEM_TEXT)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "AuthKey.p8"
            source.write_text(_PEM_TEXT, encoding="utf-8")
            home = root / "home"
            other = home / ".appstoreconnect" / "private_keys" / f"AuthKey_{_KEY_ID}.p8"
            other.parent.mkdir(parents=True)
            other.write_text(
                "-----BEGIN PRIVATE KEY-----\nOTHER\n-----END PRIVATE KEY-----\n",
                encoding="utf-8",
            )
            with self.assertRaises(RuntimeError) as raised:
                testflight.place_altool_key(source, _KEY_ID, root / "work", home=home)
            self.assertIn("overwrite", str(raised.exception))
            self.assertIn("OTHER", other.read_text(encoding="utf-8"))

    def test_a_failed_upload_still_removes_the_key_copies(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "AuthKey.p8"
            source.write_text(_PEM_TEXT, encoding="utf-8")
            ipa = root / "SaltLine.ipa"
            ipa.write_bytes(b"ipa")
            home = root / "home"

            def boom(*args, **kwargs):
                raise subprocess.CalledProcessError(1, args[0] if args else "altool")

            with self.assertRaises(subprocess.CalledProcessError):
                testflight.upload_with_altool(
                    ipa, source, _KEY_ID, _ISSUER, root / "work", home=home, runner=boom,
                )
            self.assertFalse(
                (home / ".appstoreconnect" / "private_keys" / f"AuthKey_{_KEY_ID}.p8").exists()
            )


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


def _paths_ignore(workflow: str) -> list[str]:
    lines = workflow.splitlines()
    start = next(i for i, line in enumerate(lines) if line.strip() == "paths-ignore:")
    patterns = []
    for line in lines[start + 1:]:
        stripped = line.strip()
        if not stripped.startswith("- "):
            break
        patterns.append(stripped[2:].strip().strip("'\""))
    return patterns


def _github_glob_regex(pattern: str) -> re.Pattern[str]:
    """GitHub Actions path filter: `*` does not match `/`, `**` does."""
    parts = ["^"]
    i = 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            parts.append("(?:.*/)?")
            i += 3
        elif pattern.startswith("**", i):
            parts.append(".*")
            i += 2
        elif pattern[i] == "*":
            parts.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            parts.append("[^/]")
            i += 1
        else:
            parts.append(re.escape(pattern[i]))
            i += 1
    parts.append("$")
    return re.compile("".join(parts))


def _path_ignored(patterns: list[str], path: str) -> bool:
    return any(_github_glob_regex(pattern).fullmatch(path) for pattern in patterns)


class ActionsWorkflowTests(unittest.TestCase):
    def test_the_workflow_deploys_main_and_names_the_org_secrets(self):
        root = testflight.ROOT
        workflow = (root / ".github" / "workflows" / "testflight.yml").read_text(encoding="utf-8")
        docs = (root / "docs" / "testflight.md").read_text(encoding="utf-8")
        releasing = (root / "RELEASING.md").read_text(encoding="utf-8")
        ci = (root / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        script = (root / "tools" / "testflight.py").read_text(encoding="utf-8")
        self.assertEqual(_trigger_keys(workflow), ["push", "workflow_dispatch"])
        self.assertIn("branches: [main]", workflow)
        self.assertNotIn("pull_request", workflow)
        self.assertIn("contents: read", workflow)
        self.assertNotIn("contents: write", workflow)
        self.assertNotIn("id-token:", workflow)
        self.assertIn("runs-on: xcode-27", workflow)
        self.assertIn("/Applications/Xcode_27.1.app", workflow)
        self.assertNotIn("runs-on: macos-latest", workflow)
        self.assertNotIn("environment: release", workflow)
        self.assertIn(
            "github.ref == 'refs/heads/main' || startsWith(github.ref, 'refs/tags/v')",
            workflow,
        )
        self.assertIn("group: testflight-${{ github.ref }}", workflow)
        self.assertIn("cancel-in-progress: false", workflow)
        self.assertIn("if: always()", workflow)
        self.assertIn("security delete-keychain", workflow)
        self.assertIn("python3 tools/testflight.py", workflow)
        self.assertIn("write_api_key_file", workflow)
        self.assertIn("ASC_API_KEY_PATH:", workflow)
        self.assertIn("IOS_CODE_SIGN_IDENTITY: Apple Distribution", workflow)
        self.assertIn("GH_TOKEN: ${{ github.token }}", workflow)
        self.assertIn('GODOT_VERSION: "4.8"', workflow)
        self.assertIn('GODOT_SETUP_VERSION: "4.8.0"', workflow)
        self.assertNotIn("-exportArchive", workflow)
        self.assertNotIn("-archivePath", workflow)
        self.assertNotIn("ios.sha256 is null", workflow)
        self.assertIn('if [ "$EVENT_NAME" = "push" ]; then', workflow)
        self.assertIn("upload=true", workflow)
        self.assertIn("external=false", workflow)
        self.assertIn("::notice::", workflow)
        self.assertIn("Missing cascadiacollections org secrets:", workflow)
        self.assertIn("exit 0", workflow)
        self.assertIn("::error::Refusing to upload.", workflow)
        self.assertIn("xcrun altool", script)
        self.assertIn("--upload-app", script)
        self.assertIn("--apiKey", script)
        self.assertIn("--apiIssuer", script)
        self.assertIn("destination=export", script)
        self.assertIn(".appstoreconnect", script)
        self.assertIn("private_keys", script)
        self.assertIn("ios/WhatToTest.en-US.txt", docs)
        self.assertIn("ios/WhatToTest.en-US.txt", releasing)
        self.assertIn("betaBuildLocalizations", script)
        self.assertIn("what-to-test", workflow)
        self.assertIn("ios/WhatToTest.en-US.txt", workflow)
        self.assertIn("cf430e030ddbb5b0abf93d22962f4752f3646cd9", workflow)
        pin = "chickensoft-games/setup-godot@"
        self.assertEqual(
            workflow[workflow.index(pin):workflow.index(pin) + len(pin) + 40],
            ci[ci.index(pin):ci.index(pin) + len(pin) + 40],
        )
        for secret in ASC_SECRETS:
            self.assertIn(secret, workflow)
            self.assertIn(secret, docs)
            self.assertIn(secret, releasing)
        for stale in STALE_SECRET_NAMES:
            self.assertNotIn(stale, workflow)
            self.assertNotIn(stale, docs)
            self.assertNotIn(stale, releasing)
        self.assertIn("--org cascadiacollections", docs)
        self.assertNotIn("--env release", docs)
        self.assertNotIn("ios.sha256 is null", docs)
        self.assertRegex(workflow, r"upload:\n(?:        .*\n)*?        default: false\n")
        self.assertRegex(workflow, r"external:\n(?:        .*\n)*?        default: false\n")
        patterns = _paths_ignore(workflow)
        ignored = (
            "README.md",
            "CHANGELOG.md",
            "docs/testflight.md",
            "docs/validation/2026-10-09-headless.json",
            ".github/workflows/testflight.yml",
            ".github/workflows/ci.yml",
            "LICENSE",
            "addons/device_power/LICENSE",
            "addons/xdg_portals/LICENSE",
            "third_party/godot-LICENSE.txt",
            "third_party/libc-LICENSE-MIT.txt",
            "site/licenses.html",
            "site/style.css",
            "art/source/salt-and-iron/README.md",
        )
        ships = (
            "crates/salt-line-godot/src/lib.rs",
            "godot/main.tscn",
            "art/sprites/tank_base.png",
            "tools/godot_templates.lock.json",
            "tools/testflight.py",
            "tools/godot_template.py",
            "export_presets.cfg",
            "project.godot",
            "Justfile",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            "salt_line.gdextension",
            "addons/device_power/plugin.gd",
            "ios/WhatToTest.en-US.txt",
        )
        for path in ignored:
            self.assertTrue(_path_ignored(patterns, path), path)
        for path in ships:
            self.assertFalse(_path_ignored(patterns, path), path)


class DistributionProfileTests(unittest.TestCase):
    def test_der_signature_becomes_raw_rs(self):
        # SEQUENCE { INTEGER 1, INTEGER 2 }
        der = bytes.fromhex("3006020101020102")
        raw = testflight.der_ecdsa_to_raw(der)
        self.assertEqual(len(raw), 64)
        self.assertEqual(raw[:32], b"\x00" * 31 + b"\x01")
        self.assertEqual(raw[32:], b"\x00" * 31 + b"\x02")
        # Leading 0x00 is stripped when the high bit would make the integer negative.
        padded = bytes.fromhex("30080202000102020002")
        self.assertEqual(testflight.der_ecdsa_to_raw(padded), raw)

    def test_serials_match_without_leading_zeros(self):
        self.assertEqual(testflight.normalize_serial("serial=00AB"), "ab")
        self.assertEqual(testflight.normalize_serial("00:AB"), "ab")
        certs = [{
            "id": "CERT1",
            "attributes": {"certificateType": "DISTRIBUTION", "serialNumber": "00AB"},
        }]
        self.assertEqual(testflight.match_certificate(certs, "serial=ab")["id"], "CERT1")
        self.assertIsNone(testflight.match_certificate(certs, "ff"))

    def test_an_active_matching_profile_is_chosen_over_an_older_one(self):
        older = {
            "id": "OLD",
            "attributes": {
                "profileType": "IOS_APP_STORE",
                "profileState": "ACTIVE",
                "expirationDate": "2026-01-01T00:00:00Z",
            },
            "relationships": {
                "bundleId": {"data": {"id": "BID"}},
                "certificates": {"data": [{"id": "CERT1"}]},
            },
        }
        newer = {
            "id": "NEW",
            "attributes": {
                "profileType": "IOS_APP_STORE",
                "profileState": "ACTIVE",
                "expirationDate": "2027-01-01T00:00:00Z",
            },
            "relationships": {
                "bundleId": {"data": {"id": "BID"}},
                "certificates": {"data": [{"id": "CERT1"}]},
            },
        }
        expired = dict(newer)
        expired["id"] = "GONE"
        expired["attributes"] = dict(newer["attributes"], profileState="INVALID")
        self.assertEqual(
            testflight.choose_profile([older, expired, newer], "BID", "CERT1")["id"],
            "NEW",
        )
        self.assertIsNone(testflight.choose_profile([older], "OTHER", "CERT1"))
        # The current Xcode profile lists the CI cert and an older one.
        # The Dec 6 profile lists only the older cert.
        current = {
            "id": "STORE2027",
            "attributes": {
                "profileType": "IOS_APP_STORE",
                "profileState": "ACTIVE",
                "expirationDate": "2027-12-13T00:00:00Z",
            },
            "relationships": {
                "bundleId": {"data": {"id": "BID"}},
                "certificates": {"data": [{"id": "OLD"}, {"id": "CI"}]},
            },
        }
        december = {
            "id": "DEC6",
            "attributes": {
                "profileType": "IOS_APP_STORE",
                "profileState": "ACTIVE",
                "expirationDate": "2026-12-06T00:00:00Z",
            },
            "relationships": {
                "bundleId": {"data": {"id": "BID"}},
                "certificates": {"data": [{"id": "OLD"}]},
            },
        }
        self.assertEqual(
            testflight.choose_profile([december, current], "BID", "CI")["id"],
            "STORE2027",
        )
        self.assertIsNone(testflight.choose_profile([december], "BID", "CI"))

    def test_a_matching_profile_is_installed_and_a_missing_one_is_created(self):
        plist = plistlib.dumps({
            "Name": "com.cascadiacollections.saltline App Store",
            "UUID": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE",
        })
        content = base64.b64encode(b"profile-bytes").decode()
        posts = []

        def get(path, token):
            self.assertEqual(token.count("."), 2)
            self.assertNotIn("BEGIN", token)
            if path.startswith("/v1/certificates"):
                return {"data": [{
                    "id": "CERT1",
                    "attributes": {"certificateType": "DISTRIBUTION", "serialNumber": "AB"},
                }]}
            if path.startswith("/v1/bundleIds?"):
                return {"data": [{
                    "id": "BID",
                    "attributes": {"identifier": "com.cascadiacollections.saltline"},
                }]}
            if path.startswith("/v1/bundleIds/BID/profiles"):
                return {"data": []}
            if path == "/v1/profiles/PROF1":
                return {"data": {"id": "PROF1", "attributes": {"profileContent": content}}}
            raise AssertionError(path)

        def post(path, token, body):
            posts.append(body)
            self.assertEqual(path, "/v1/profiles")
            self.assertNotIn("BEGIN", token)
            self.assertEqual(body["data"]["attributes"]["profileType"], "IOS_APP_STORE")
            self.assertEqual(
                body["data"]["relationships"]["certificates"]["data"][0]["id"],
                "CERT1",
            )
            return {"data": {"id": "PROF1"}}

        with tempfile.TemporaryDirectory() as tmp:
            name = testflight.prepare_distribution_profile(
                {
                    "ASC_API_KEY_ID": _KEY_ID,
                    "ASC_API_KEY_ISSUER_ID": _ISSUER,
                },
                "com.cascadiacollections.saltline",
                Path(tmp),
                1_700_000_000,
                get,
                post,
                "serial=AB",
                lambda _raw: plist,
                sign=lambda _data: b"\x22" * 64,
            )
            self.assertEqual(name.name, "com.cascadiacollections.saltline App Store")
            self.assertFalse(name.xcode_managed)
            self.assertEqual(len(posts), 1)
            installed = Path(tmp) / "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE.mobileprovision"
            self.assertEqual(installed.read_bytes(), b"profile-bytes")
            self.assertEqual(stat.S_IMODE(installed.stat().st_mode), 0o600)

    def test_a_profile_without_a_certificate_link_is_installed_from_its_bytes(self):
        plist = plistlib.dumps({
            "Name": "iOS Team Store Provisioning Profile: com.cascadiacollections.saltline",
            "UUID": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE",
            "Entitlements": {
                "application-identifier": "9L45FNA7XM.com.cascadiacollections.saltline",
            },
            "DeveloperCertificates": [b"der-cert"],
        })
        content = base64.b64encode(b"profile-bytes").decode()

        def get(path, token):
            self.assertNotIn("BEGIN", token)
            if path.startswith("/v1/certificates"):
                return {"data": [{
                    "id": "CERT1",
                    "attributes": {"certificateType": "DISTRIBUTION", "serialNumber": "AB"},
                }]}
            if path.startswith("/v1/bundleIds?"):
                return {"data": [{
                    "id": "BID",
                    "attributes": {"identifier": "com.cascadiacollections.saltline"},
                }]}
            if path.startswith("/v1/bundleIds/BID/profiles"):
                return {"data": [{
                    "id": "PROF1",
                    "attributes": {
                        "profileType": "IOS_APP_STORE",
                        "profileState": "ACTIVE",
                        "expirationDate": "2027-01-01T00:00:00Z",
                    },
                    "relationships": {"bundleId": {"data": {"id": "BID"}}},
                }]}
            if path == "/v1/profiles/PROF1":
                return {"data": {"id": "PROF1", "attributes": {"profileContent": content}}}
            raise AssertionError(path)

        def post(path, token, body):
            raise AssertionError(path)

        with tempfile.TemporaryDirectory() as tmp:
            name = testflight.prepare_distribution_profile(
                {
                    "ASC_API_KEY_ID": _KEY_ID,
                    "ASC_API_KEY_ISSUER_ID": _ISSUER,
                },
                "com.cascadiacollections.saltline",
                Path(tmp),
                1_700_000_000,
                get,
                post,
                "serial=AB",
                lambda _raw: plist,
                sign=lambda _data: b"\x22" * 64,
                read_serial=lambda der: "serial=AB" if der == b"der-cert" else "ff",
            )
            self.assertIn(":", name.name)
            self.assertFalse(name.xcode_managed)
            installed = Path(tmp) / "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE.mobileprovision"
            self.assertEqual(installed.read_bytes(), b"profile-bytes")

    def test_a_forbidden_profile_create_names_the_admin_key(self):
        seen = {}

        def get(path, token):
            if path.startswith("/v1/certificates"):
                return {"data": [{
                    "id": "CERT1",
                    "attributes": {"certificateType": "DISTRIBUTION", "serialNumber": "AB"},
                }]}
            if path.startswith("/v1/bundleIds?"):
                return {"data": [{
                    "id": "BID",
                    "attributes": {"identifier": "com.cascadiacollections.saltline"},
                }]}
            if path.startswith("/v1/bundleIds/BID/profiles"):
                return {"data": []}
            raise AssertionError(path)

        def post(path, token, body):
            seen["token"] = token
            raise RuntimeError(
                "App Store Connect POST failed (403): "
                "This request is forbidden for security reasons: "
                "This operation can only be performed by the Account Holder."
            )

        with self.assertRaises(RuntimeError) as raised:
            testflight.prepare_distribution_profile(
                {
                    "ASC_API_KEY_ID": _KEY_ID,
                    "ASC_API_KEY_ISSUER_ID": _ISSUER,
                },
                "com.cascadiacollections.saltline",
                Path("unused"),
                1_700_000_000,
                get,
                post,
                "serial=AB",
                lambda _raw: b"",
                sign=lambda _data: b"\x22" * 64,
            )
        message = str(raised.exception)
        self.assertIn("Admin", message)
        self.assertIn("Account Holder", message)
        self.assertNotIn(seen["token"], message)
        self.assertNotIn("BEGIN", message)

    def test_a_bundle_route_403_uses_the_team_profile_list(self):
        plist = plistlib.dumps({
            "Name": "com.cascadiacollections.saltline App Store",
            "UUID": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE",
        })
        content = base64.b64encode(b"profile-bytes").decode()

        def get(path, token):
            if path.startswith("/v1/certificates"):
                return {"data": [{
                    "id": "CERT1",
                    "attributes": {"certificateType": "DISTRIBUTION", "serialNumber": "AB"},
                }]}
            if path.startswith("/v1/bundleIds?"):
                return {"data": [{
                    "id": "BID",
                    "attributes": {"identifier": "com.cascadiacollections.saltline"},
                }]}
            if path.startswith("/v1/bundleIds/BID/profiles"):
                raise RuntimeError("App Store Connect GET failed (403): no")
            if path.startswith("/v1/profiles?"):
                return {"data": [{
                    "id": "PROF1",
                    "attributes": {
                        "profileType": "IOS_APP_STORE",
                        "profileState": "ACTIVE",
                        "expirationDate": "2027-06-01T00:00:00Z",
                    },
                    "relationships": {
                        "bundleId": {"data": {"id": "BID"}},
                        "certificates": {"data": [{"id": "CERT1"}]},
                    },
                }]}
            if path == "/v1/profiles/PROF1":
                return {"data": {"id": "PROF1", "attributes": {"profileContent": content}}}
            raise AssertionError(path)

        def post(path, token, body):
            raise AssertionError(path)

        with tempfile.TemporaryDirectory() as tmp:
            name = testflight.prepare_distribution_profile(
                {
                    "ASC_API_KEY_ID": _KEY_ID,
                    "ASC_API_KEY_ISSUER_ID": _ISSUER,
                },
                "com.cascadiacollections.saltline",
                Path(tmp),
                1_700_000_000,
                get,
                post,
                "serial=AB",
                lambda _raw: plist,
                sign=lambda _data: b"\x22" * 64,
            )
            self.assertEqual(name.name, "com.cascadiacollections.saltline App Store")
            self.assertFalse(name.xcode_managed)

    def test_profile_bytes_must_name_this_bundle_and_certificate(self):
        def covers(app_id):
            return testflight.profile_covers(
                plistlib.dumps({
                    "Entitlements": {"application-identifier": app_id},
                    "DeveloperCertificates": [b"der"],
                }),
                "com.cascadiacollections.saltline",
                "serial=AB",
                lambda _der: "AB",
            )

        self.assertTrue(covers("9L45FNA7XM.com.cascadiacollections.saltline"))
        self.assertFalse(covers("9L45FNA7XM.com.cascadiacollections.saltline.extra"))
        self.assertFalse(covers("TEAM.com.cascadiacollections.saltline"))

    def test_the_xcode_store_profile_matches_when_it_also_embeds_an_older_cert(self):
        # Kevin's Xcode profile, UUID 564d64ea-1223-48f3-9b6a-d71e31993348,
        # expires 2027-12-13 and embeds the CI distribution cert plus an
        # older one. The Dec 6 profile embeds only the older cert. The CI
        # cert is second, so a check of only the first cert would miss it.
        app_id = "9L45FNA7XM.com.cascadiacollections.saltline"
        current_uuid = "564d64ea-1223-48f3-9b6a-d71e31993348"
        current_name = "iOS Team Store Provisioning Profile: com.cascadiacollections.saltline"
        current_plist = plistlib.dumps({
            "Name": current_name,
            "UUID": current_uuid,
            "IsXcodeManaged": True,
            "Entitlements": {"application-identifier": app_id},
            "DeveloperCertificates": [b"old-cert", b"ci-cert"],
        })
        december_plist = plistlib.dumps({
            "Name": "iOS Team Store Provisioning Profile: com.cascadiacollections.saltline",
            "UUID": "11111111-2222-4333-8444-555555555555",
            "Entitlements": {"application-identifier": app_id},
            "DeveloperCertificates": [b"old-cert"],
        })
        self.assertTrue(testflight.profile_covers(
            current_plist, "com.cascadiacollections.saltline", "serial=E8A6",
            lambda der: "serial=E8A6" if der == b"ci-cert" else "serial=91CE",
        ))
        self.assertFalse(testflight.profile_covers(
            december_plist, "com.cascadiacollections.saltline", "serial=E8A6",
            lambda der: "serial=91CE",
        ))

        def decoder(raw):
            if raw == b"current-profile":
                return current_plist
            if raw == b"december-profile":
                return december_plist
            raise AssertionError(raw)

        def content(raw):
            return base64.b64encode(raw).decode()

        def get(path, token):
            self.assertNotIn("BEGIN", token)
            if path.startswith("/v1/certificates"):
                return {"data": [{
                    "id": "CERTCI",
                    "attributes": {"certificateType": "DISTRIBUTION", "serialNumber": "E8A6"},
                }]}
            if path.startswith("/v1/bundleIds?"):
                return {"data": [{
                    "id": "BID",
                    "attributes": {"identifier": "com.cascadiacollections.saltline"},
                }]}
            if path.startswith("/v1/bundleIds/BID/profiles"):
                return {"data": [
                    {
                        "id": "DEC6PROF",
                        "attributes": {
                            "name": "iOS Team Store Provisioning Profile: com.cascadiacollections.saltline",
                            "profileType": "IOS_APP_STORE",
                            "profileState": "ACTIVE",
                            "expirationDate": "2026-12-06T00:00:00Z",
                            "profileContent": content(b"december-profile"),
                        },
                        "relationships": {"bundleId": {"data": {"id": "BID"}}},
                    },
                    {
                        "id": "STORE2027",
                        "attributes": {
                            "name": current_name,
                            "profileType": "IOS_APP_STORE",
                            "profileState": "ACTIVE",
                            "expirationDate": "2027-12-13T00:00:00Z",
                            "profileContent": content(b"current-profile"),
                        },
                        "relationships": {"bundleId": {"data": {"id": "BID"}}},
                    },
                ]}
            if path.startswith("/v1/profiles/"):
                raise RuntimeError(
                    "App Store Connect GET failed (404): "
                    "The specified resource does not exist"
                )
            raise AssertionError(path)

        def post(path, token, body):
            raise AssertionError(path)

        with tempfile.TemporaryDirectory() as tmp:
            name = testflight.prepare_distribution_profile(
                {
                    "ASC_API_KEY_ID": _KEY_ID,
                    "ASC_API_KEY_ISSUER_ID": _ISSUER,
                },
                "com.cascadiacollections.saltline",
                Path(tmp),
                1_700_000_000,
                get,
                post,
                "serial=E8A6",
                decoder,
                sign=lambda _data: b"\x22" * 64,
                read_serial=lambda der: "serial=E8A6" if der == b"ci-cert" else "serial=91CE",
            )
            self.assertEqual(name.name, current_name)
            self.assertTrue(name.xcode_managed)
            installed = Path(tmp) / f"{current_uuid}.mobileprovision"
            self.assertEqual(installed.read_bytes(), b"current-profile")
            self.assertFalse((Path(tmp) / "11111111-2222-4333-8444-555555555555.mobileprovision").exists())

    def test_only_an_xcode_managed_flag_selects_automatic_signing(self):
        plain = plistlib.dumps({"IsXcodeManaged": False, "Name": "n", "UUID": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"})
        managed = plistlib.dumps({"IsXcodeManaged": True})
        self.assertFalse(testflight.profile_is_xcode_managed(plain))
        self.assertTrue(testflight.profile_is_xcode_managed(managed))
        self.assertFalse(testflight.profile_is_xcode_managed(plistlib.dumps({"Name": "n"})))

    def test_an_xcode_profile_name_is_usable(self):
        name, _uuid = testflight.read_profile_metadata(plistlib.dumps({
            "Name": "iOS Team Store Provisioning Profile: com.cascadiacollections.saltline",
            "UUID": "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE",
        }))
        self.assertIn(":", name)

    def test_api_error_keeps_apple_detail(self):
        body = json.dumps({"errors": [{
            "title": "This request is forbidden for security reasons",
            "detail": "This operation can only be performed by the Account Holder.",
        }]}).encode()

        def opener(request, timeout):
            raise urllib.error.HTTPError(
                request.full_url, 403, "Forbidden", email.message.Message(), io.BytesIO(body),
            )

        with self.assertRaises(RuntimeError) as raised:
            testflight.asc_json(
                "POST", "/v1/profiles", "header.payload.sig", {"data": {}}, urlopen=opener,
            )
        message = str(raised.exception)
        self.assertIn("403", message)
        self.assertIn("Account Holder", message)
        self.assertNotIn("header.payload.sig", message)

    def test_godot_automatic_style_is_rewritten_for_distribution(self):
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp)
            pbx = project / "SaltLine.xcodeproj"
            pbx.mkdir()
            target = pbx / "project.pbxproj"
            target.write_text(
                "ProvisioningStyle = Automatic;\nCODE_SIGN_STYLE = Automatic;\n",
                encoding="utf-8",
            )
            self.assertTrue(testflight.force_manual_signing(project))
            text = target.read_text(encoding="utf-8")
            self.assertIn("ProvisioningStyle = Manual;", text)
            self.assertNotIn("ProvisioningStyle = Automatic;", text)
            # Build settings stay. xcodebuild's command-line setting overrides them.
            self.assertIn("CODE_SIGN_STYLE = Automatic;", text)

    def test_a_next_link_off_the_api_host_is_refused(self):
        def get(path):
            return {"data": [{"id": "1"}], "links": {"next": "https://evil.example/v1/certificates"}}
        with self.assertRaises(RuntimeError) as raised:
            testflight.asc_collect("/v1/certificates", get)
        self.assertIn("unexpected next link", str(raised.exception))
        self.assertNotIn("evil", str(raised.exception))


_APP_ID = "6826944922"
_BUILD_ID = "BUILD123"
_LOC_ID = "LOC456"
_NOTES = "Play a daily run and report anything that feels wrong."


class _Clock:
    def __init__(self):
        self.t = 0.0

    def monotonic(self):
        return self.t

    def sleep(self, seconds):
        self.t += seconds


class WhatToTestNotesTests(unittest.TestCase):
    def test_the_committed_notes_file_is_valid(self):
        notes = testflight.read_what_to_test()
        self.assertTrue(notes)
        self.assertLessEqual(len(notes), testflight.WHAT_TO_TEST_MAX)
        self.assertEqual(testflight.WHAT_TO_TEST, testflight.ROOT / "ios" / "WhatToTest.en-US.txt")
        self.assertTrue((testflight.ROOT / "ios" / ".gdignore").is_file())
        self.assertEqual(testflight.ios_short_version(), "0.2.0")

    def test_missing_empty_and_overlong_notes_are_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            missing = root / "WhatToTest.en-US.txt"
            with self.assertRaises(ValueError) as raised:
                testflight.read_what_to_test(missing)
            self.assertIn("Missing", str(raised.exception))
            missing.write_text("   \n\t\n", encoding="utf-8")
            with self.assertRaises(ValueError) as raised:
                testflight.read_what_to_test(missing)
            self.assertIn("empty", str(raised.exception))
            missing.write_text("x" * (testflight.WHAT_TO_TEST_MAX + 1), encoding="utf-8")
            with self.assertRaises(ValueError) as raised:
                testflight.read_what_to_test(missing)
            self.assertIn("4000", str(raised.exception))
            missing.write_text("  Play a daily run.  \n", encoding="utf-8")
            self.assertEqual(testflight.read_what_to_test(missing), "Play a daily run.")
            exact = root / "exact.txt"
            exact.write_text("y" * testflight.WHAT_TO_TEST_MAX, encoding="utf-8")
            self.assertEqual(len(testflight.read_what_to_test(exact)), testflight.WHAT_TO_TEST_MAX)

    def test_notes_are_copied_beside_the_build_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            dest = testflight.copy_what_to_test(Path(tmp), _NOTES)
            self.assertEqual(dest.name, "WhatToTest.en-US.txt")
            self.assertEqual(dest.read_text(encoding="utf-8"), _NOTES + "\n")


class WhatToTestUploadTests(unittest.TestCase):
    def _env(self):
        return {
            "ASC_API_KEY_PATH": "/tmp/AuthKey.p8",
            "ASC_API_KEY_ID": _KEY_ID,
            "ASC_API_KEY_ISSUER_ID": _ISSUER,
        }

    def _sign(self, _data):
        return b"\x22" * 64

    def test_poll_waits_until_the_uploaded_build_appears(self):
        clock = _Clock()
        calls = {"n": 0}

        def get(path, token):
            self.assertEqual(token.count("."), 2)
            self.assertNotIn("BEGIN", token)
            self.assertIn("/v1/builds?", path)
            self.assertIn("filter[app]=6826944922", path)
            self.assertIn("filter[version]=2554.20.4", path)
            self.assertIn("filter[preReleaseVersion.version]=0.2.0", path)
            calls["n"] += 1
            if calls["n"] < 3:
                return {"data": []}
            return {"data": [{
                "id": _BUILD_ID,
                "attributes": {"version": "2554.20.4"},
            }]}

        build = testflight.poll_for_build(
            get,
            lambda: "aaa.bbb.ccc",
            _APP_ID,
            "0.2.0",
            "2554.20.4",
            timeout=60,
            interval=20,
            sleep=clock.sleep,
            monotonic=clock.monotonic,
        )
        self.assertEqual(build["id"], _BUILD_ID)
        self.assertEqual(calls["n"], 3)
        self.assertEqual(clock.t, 40)

    def test_poll_timeout_returns_none(self):
        clock = _Clock()

        def get(path, token):
            self.assertNotIn("BEGIN", token)
            return {"data": []}

        build = testflight.poll_for_build(
            get,
            lambda: "aaa.bbb.ccc",
            _APP_ID,
            "0.2.0",
            "2554.20.4",
            timeout=40,
            interval=20,
            sleep=clock.sleep,
            monotonic=clock.monotonic,
        )
        self.assertIsNone(build)
        self.assertGreaterEqual(clock.t, 40)

    def test_missing_en_us_localization_is_created(self):
        posts = []
        patches = []

        def get(path, token):
            self.assertEqual(path, f"/v1/builds/{_BUILD_ID}/betaBuildLocalizations")
            self.assertNotIn("BEGIN", token)
            return {"data": [{
                "id": "OTHER",
                "attributes": {"locale": "fr-FR", "whatsNew": "bonjour"},
            }]}

        def post(path, token, body):
            posts.append((path, body))
            self.assertNotIn("BEGIN", token)
            return {"data": {"id": _LOC_ID}}

        def patch(path, token, body):
            patches.append((path, body))
            raise AssertionError(path)

        action = testflight.set_beta_build_notes(
            get, post, patch, "aaa.bbb.ccc", _BUILD_ID, _NOTES,
        )
        self.assertEqual(action, "created")
        self.assertEqual(len(posts), 1)
        self.assertEqual(posts[0][0], "/v1/betaBuildLocalizations")
        data = posts[0][1]["data"]
        self.assertEqual(data["type"], "betaBuildLocalizations")
        self.assertEqual(data["attributes"]["locale"], "en-US")
        self.assertEqual(data["attributes"]["whatsNew"], _NOTES)
        self.assertEqual(data["relationships"]["build"]["data"]["id"], _BUILD_ID)
        self.assertEqual(patches, [])

    def test_existing_en_us_localization_is_patched(self):
        posts = []
        patches = []

        def get(path, token):
            self.assertEqual(path, f"/v1/builds/{_BUILD_ID}/betaBuildLocalizations")
            return {"data": [{
                "id": _LOC_ID,
                "attributes": {"locale": "en-US", "whatsNew": "old"},
            }]}

        def post(path, token, body):
            posts.append(path)
            raise AssertionError(path)

        def patch(path, token, body):
            patches.append((path, body))
            self.assertNotIn("BEGIN", token)
            return {"data": {"id": _LOC_ID}}

        action = testflight.set_beta_build_notes(
            get, post, patch, "aaa.bbb.ccc", _BUILD_ID, _NOTES,
        )
        self.assertEqual(action, "updated")
        self.assertEqual(posts, [])
        self.assertEqual(len(patches), 1)
        self.assertEqual(patches[0][0], f"/v1/betaBuildLocalizations/{_LOC_ID}")
        data = patches[0][1]["data"]
        self.assertEqual(data["id"], _LOC_ID)
        self.assertEqual(data["attributes"]["whatsNew"], _NOTES)
        self.assertNotIn("locale", data["attributes"])

    def test_timeout_after_upload_is_non_fatal_and_points_at_the_notes(self):
        clock = _Clock()
        captured = io.StringIO()

        def get(path, token):
            self.assertEqual(token.count("."), 2)
            self.assertNotIn("BEGIN", token)
            if path.startswith("/v1/apps?"):
                return {"data": [{
                    "id": _APP_ID,
                    "attributes": {"bundleId": "com.cascadiacollections.saltline"},
                }]}
            if path.startswith("/v1/builds?"):
                return {"data": []}
            raise AssertionError(path)

        def post(path, token, body):
            raise AssertionError(path)

        def patch(path, token, body):
            raise AssertionError(path)

        with tempfile.TemporaryDirectory() as tmp:
            notes_path = Path(tmp) / "WhatToTest.en-US.txt"
            notes_path.write_text(_NOTES + "\n", encoding="utf-8")
            with contextlib.redirect_stdout(captured):
                ok = testflight.publish_what_to_test(
                    _NOTES,
                    "0.2.0",
                    "2554.20.4",
                    self._env(),
                    notes_path=notes_path,
                    get=get,
                    post=post,
                    patch=patch,
                    sign=self._sign,
                    sleep=clock.sleep,
                    monotonic=clock.monotonic,
                    now=1_700_000_000,
                    timeout=40,
                    interval=20,
                )
        self.assertFalse(ok)
        text = captured.getvalue()
        self.assertIn("IPA upload succeeded", text)
        self.assertIn(str(notes_path), text)
        self.assertIn(_NOTES, text)
        self.assertNotIn("BEGIN", text)
        self.assertNotIn(_KEY_ID, text)
        self.assertNotIn(_ISSUER, text)

    def test_no_api_key_is_non_fatal_and_prints_the_notes(self):
        captured = io.StringIO()
        with tempfile.TemporaryDirectory() as tmp:
            notes_path = Path(tmp) / "WhatToTest.en-US.txt"
            notes_path.write_text(_NOTES + "\n", encoding="utf-8")
            with contextlib.redirect_stdout(captured):
                ok = testflight.publish_what_to_test(
                    _NOTES,
                    "0.2.0",
                    "2554.20.4",
                    {},
                    notes_path=notes_path,
                )
        self.assertFalse(ok)
        text = captured.getvalue()
        self.assertIn("No App Store Connect API credentials", text)
        self.assertIn("IPA upload succeeded", text)
        self.assertIn(str(notes_path), text)
        self.assertIn(_NOTES, text)

    def test_publish_creates_notes_when_the_build_appears(self):
        clock = _Clock()
        seen = {"builds": 0, "posts": 0}

        def get(path, token):
            self.assertEqual(token.count("."), 2)
            self.assertNotIn("BEGIN PRIVATE KEY", token)
            if path.startswith("/v1/apps?"):
                self.assertIn("filter[bundleId]=", path)
                return {"data": [{
                    "id": _APP_ID,
                    "attributes": {"bundleId": "com.cascadiacollections.saltline"},
                }]}
            if path.startswith("/v1/builds?"):
                seen["builds"] += 1
                if seen["builds"] == 1:
                    return {"data": []}
                return {"data": [{
                    "id": _BUILD_ID,
                    "attributes": {"version": "2554.20.4"},
                }]}
            if path == f"/v1/builds/{_BUILD_ID}/betaBuildLocalizations":
                return {"data": []}
            raise AssertionError(path)

        def post(path, token, body):
            seen["posts"] += 1
            self.assertEqual(path, "/v1/betaBuildLocalizations")
            self.assertEqual(body["data"]["attributes"]["whatsNew"], _NOTES)
            self.assertNotIn("BEGIN", token)
            return {"data": {"id": _LOC_ID}}

        def patch(path, token, body):
            raise AssertionError(path)

        captured = io.StringIO()
        with contextlib.redirect_stdout(captured):
            ok = testflight.publish_what_to_test(
                _NOTES,
                "0.2.0",
                "2554.20.4",
                self._env(),
                get=get,
                post=post,
                patch=patch,
                sign=self._sign,
                sleep=clock.sleep,
                monotonic=clock.monotonic,
                now=1_700_000_000,
                timeout=60,
                interval=20,
            )
        self.assertTrue(ok)
        self.assertEqual(seen["posts"], 1)
        text = captured.getvalue()
        self.assertIn("created", text)
        self.assertNotIn("BEGIN", text)


if __name__ == "__main__":
    unittest.main()
