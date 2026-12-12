#!/usr/bin/env python3
"""Build a signed iOS archive; optionally upload for TestFlight testing.

The release export's custom template is resolved first
(tools/godot_template.py prepare-ios --require). A missing or mismatched
pinned ios.zip fails the upload. The official Godot template is not a
fallback here. The iOS Rust library is built with debug info, then dsymutil
writes a dSYM and the shipped binary is stripped. The dSYM is copied into
the archive so uploadSymbols sends it to App Store Connect.

On a Mac signed into Xcode, leave ASC_API_KEY_PATH, ASC_API_KEY_ID, and
ASC_API_KEY_ISSUER_ID unset. The archive is signed as Apple Development
and -allowProvisioningUpdates uses that account. `just testflight --upload`
then sends the archive with xcodebuild destination=upload.

GitHub Actions sets all three (docs/testflight.md). The archive is signed
as Apple Distribution from the temporary keychain the workflow imports and
deletes. An upload exports an IPA (destination=export) and sends it with
xcrun altool. destination=upload ignores -authenticationKeyPath on a CI
runner and asks for a signed-in Apple ID, which the runner does not have.
"""
import argparse
import base64
import binascii
import datetime
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys

import godot_template

ROOT = Path(__file__).resolve().parent.parent
APP = "SaltLine"
CRATE = "salt-line-godot"
LIB = "libsalt_line_godot"
BUNDLE = "com.cascadiacollections.saltline"
# The iOS preset's application/min_ios_version (Justfile ios_min). The Rust
# binary is linked at this floor.
IOS_MIN = "16.0"

def run(*args, **kwargs):
    subprocess.run([str(arg) for arg in args], cwd=ROOT, check=True, **kwargs)

def default_build_number():
    now = datetime.datetime.now(datetime.timezone.utc)
    days = (now.date() - datetime.date(2020, 1, 1)).days
    return f"{days}.{now.hour}.{now.minute}"

def prepare_ios_args(dry_run):
    """Arguments for prepare-ios. --require refuses the official-template fallback."""
    args = ["python3", "tools/godot_template.py", "prepare-ios", "--require"]
    if dry_run:
        args.append("--dry-run")
    return args

def prepare_ios_template(dry_run):
    run(*prepare_ios_args(dry_run))

def ios_release_env(base):
    """Release build that still has debug info, so dsymutil can read it.

    The shipped framework binary is stripped afterwards. Cargo's default
    release profile has debug = "none", which would leave nothing to
    symbolicate.
    """
    env = dict(base)
    env["CARGO_PROFILE_RELEASE_DEBUG"] = "true"
    env["CARGO_PROFILE_RELEASE_STRIP"] = "none"
    return env

# Mach-O 64-bit, little endian. LC_UUID is what dsymutil and Apple match.
_MH_MAGIC_64 = 0xFEEDFACF
_LC_UUID = 0x1B

def macho_uuids(data):
    """UUIDs (lowercase hex) from a thin little-endian 64-bit Mach-O.

    An empty list means the file is not that kind of Mach-O or has no
    LC_UUID. strip does not change the UUID, so the stripped binary and
    the dSYM's DWARF file must agree.
    """
    if len(data) < 32 or int.from_bytes(data[:4], "little") != _MH_MAGIC_64:
        return []
    ncmds = int.from_bytes(data[16:20], "little")
    sizeofcmds = int.from_bytes(data[20:24], "little")
    offset = 32
    end = min(len(data), 32 + sizeofcmds)
    found = []
    for _ in range(ncmds):
        if offset + 8 > end:
            break
        cmd = int.from_bytes(data[offset:offset + 4], "little")
        cmdsize = int.from_bytes(data[offset + 4:offset + 8], "little")
        if cmdsize < 8 or offset + cmdsize > len(data):
            break
        if cmd == _LC_UUID and cmdsize >= 24:
            found.append(data[offset + 8:offset + 24].hex())
        offset += cmdsize
    return found

def format_uuid(hex32):
    text = hex32.upper()
    return f"{text[0:8]}-{text[8:12]}-{text[12:16]}-{text[16:20]}-{text[20:32]}"

def dsym_dwarf(dsym, binary_name):
    return dsym / "Contents" / "Resources" / "DWARF" / binary_name

def matching_uuids(binary, dsym):
    """Fail unless the stripped binary and the dSYM name the same UUIDs."""
    dwarf = dsym_dwarf(dsym, binary.name)
    if not dwarf.is_file():
        raise RuntimeError(f"{dsym} has no DWARF file {binary.name}")
    binary_ids = macho_uuids(binary.read_bytes())
    dwarf_ids = macho_uuids(dwarf.read_bytes())
    if not binary_ids or binary_ids != dwarf_ids:
        raise RuntimeError(
            f"dSYM UUIDs {dwarf_ids or ['missing']} do not match "
            f"{binary.name} UUIDs {binary_ids or ['missing']}"
        )
    return binary_ids

def install_dsyms(archive, dsyms):
    dest_root = archive / "dSYMs"
    dest_root.mkdir(parents=True, exist_ok=True)
    for dsym in dsyms:
        dest = dest_root / dsym.name
        if dest.exists():
            shutil.rmtree(dest)
        shutil.copytree(dsym, dest)
        print(f"Archive dSYM: {dest.relative_to(archive)}", flush=True)

def capture_rust_dsym(framework):
    """Write a dSYM for the gdext framework, then strip debug info from it.

    dsymutil must run before strip. The UUID check is the proof the dSYM
    still names the binary that will ship.
    """
    binary = framework / LIB
    if not binary.is_file():
        raise RuntimeError(f"{framework} has no {LIB}")
    dsym = framework.with_name(framework.name + ".dSYM")
    if dsym.exists():
        shutil.rmtree(dsym)
    run("dsymutil", binary, "-o", dsym)
    # -S drops debug info; -x drops local symbols. Exports stay, so the
    # dynamic linker can still find the gdext entry point.
    run("strip", "-x", "-S", binary)
    uuids = matching_uuids(binary, dsym)
    print(
        f"{dsym.name}: UUID {format_uuid(uuids[0])} matches the stripped binary",
        flush=True,
    )
    return dsym

def align_framework_minimum_os(project):
    # Godot (4.7.2 and 4.8) wraps the dylib with MinimumOSVersion 15.0, its platform
    # floor, and ignores the preset. The binary is linked at IOS_MIN. App
    # Store Connect rejects a plist floor below the binary's minimum.
    frameworks = list(project.rglob(f"{LIB}.framework"))
    if not frameworks:
        raise RuntimeError("Export is missing the iOS GDExtension framework")
    for framework in frameworks:
        info = framework / "Info.plist"
        if not info.is_file():
            raise RuntimeError(f"{framework} has no Info.plist")
        with info.open("rb") as f:
            metadata = plistlib.load(f)
        previous = metadata.get("MinimumOSVersion")
        metadata["MinimumOSVersion"] = IOS_MIN
        with info.open("wb") as f:
            plistlib.dump(metadata, f)
        print(f"{info.relative_to(project)}: MinimumOSVersion {previous} -> {IOS_MIN}", flush=True)

# Local archives use the Xcode account's development identity. The Actions
# workflow has only an Apple Distribution certificate in its keychain.
_CODE_SIGN_IDENTITIES = ("Apple Development", "Apple Distribution")
_ASC_KEY_ID = re.compile(r"[A-Z0-9]{10}\Z")
_ASC_ISSUER = re.compile(
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\Z"
)
_PEM_BEGIN = ("-----BEGIN PRIVATE KEY-----", "-----BEGIN EC PRIVATE KEY-----")

def normalize_asc_api_key(raw):
    """PEM text from APP_STORE_CONNECT_API_KEY_P8.

    The organization secret is either the AuthKey .p8, including its BEGIN
    and END lines, or base64 of that file (wrapped base64 is fine).
    """
    if not isinstance(raw, str) or not raw.strip():
        raise ValueError(
            "APP_STORE_CONNECT_API_KEY_P8 is neither a PEM private key nor base64 of one."
        )
    text = raw.replace("\r", "").strip()
    if "PRIVATE KEY" in text:
        pem = text
    else:
        compact = "".join(text.split())
        try:
            decoded = base64.b64decode(compact, validate=True)
            pem = decoded.decode("utf-8")
        except (binascii.Error, UnicodeDecodeError) as exc:
            raise ValueError(
                "APP_STORE_CONNECT_API_KEY_P8 is neither a PEM private key nor base64 of one."
            ) from exc
        pem = pem.replace("\r", "").strip()
    if not pem.endswith("\n"):
        pem += "\n"
    lines = [line.strip() for line in pem.splitlines() if line.strip()]
    if not lines or lines[0] not in _PEM_BEGIN:
        raise ValueError(
            "APP_STORE_CONNECT_API_KEY_P8 is not a PEM private key. "
            "Paste the AuthKey .p8, including the BEGIN and END lines, or base64 of that file."
        )
    return pem

def write_api_key_file(raw, dest):
    """Write normalize_asc_api_key(raw) to dest, mode 0600. The key is not printed."""
    try:
        pem = normalize_asc_api_key(raw)
    except ValueError as exc:
        print(f"::error::{exc}", flush=True)
        raise SystemExit(1) from exc
    path = Path(dest)
    path.write_text(pem, encoding="utf-8")
    path.chmod(0o600)

def asc_auth_args(env):
    """xcodebuild flags for an App Store Connect API key, or none.

    The testflight workflow sets all three variables together. All three
    unset is the Mac path, which uses the Xcode account.
    """
    path = env.get("ASC_API_KEY_PATH", "")
    key_id = env.get("ASC_API_KEY_ID", "")
    issuer = env.get("ASC_API_KEY_ISSUER_ID", "")
    if not path and not key_id and not issuer:
        return []
    missing = [name for name, value in (
        ("ASC_API_KEY_PATH", path),
        ("ASC_API_KEY_ID", key_id),
        ("ASC_API_KEY_ISSUER_ID", issuer),
    ) if not value]
    if missing:
        raise ValueError(
            "Set ASC_API_KEY_PATH, ASC_API_KEY_ID, and ASC_API_KEY_ISSUER_ID together; "
            f"missing {', '.join(missing)}"
        )
    key = Path(path).expanduser()
    try:
        key = key.resolve()
    except OSError as exc:
        raise ValueError(f"ASC_API_KEY_PATH cannot be resolved ({path})") from exc
    if not key.is_file():
        raise ValueError(f"ASC_API_KEY_PATH is not a file ({key})")
    try:
        text = key.read_text(encoding="utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError(
            "ASC_API_KEY_PATH is not a PEM private key. Point it at the AuthKey .p8, not the .p12."
        ) from exc
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if not lines or lines[0] not in _PEM_BEGIN:
        raise ValueError(
            "ASC_API_KEY_PATH is not an App Store Connect API private key. "
            "The file should be the AuthKey .p8."
        )
    if _ASC_KEY_ID.fullmatch(key_id) is None:
        raise ValueError("ASC_API_KEY_ID must be 10 uppercase letters or digits")
    if _ASC_ISSUER.fullmatch(issuer) is None:
        raise ValueError("ASC_API_KEY_ISSUER_ID must be a UUID")
    return [
        "-authenticationKeyPath", str(key),
        "-authenticationKeyID", key_id,
        "-authenticationKeyIssuerID", issuer,
    ]

def code_sign_identity(env):
    """Apple Development on a Mac; Apple Distribution when an API key is set.

    IOS_CODE_SIGN_IDENTITY overrides either default. Any other value is
    refused so it cannot rewrite the codesign invocation.
    """
    chosen = env.get("IOS_CODE_SIGN_IDENTITY", "")
    if chosen:
        if chosen not in _CODE_SIGN_IDENTITIES:
            raise ValueError(
                "IOS_CODE_SIGN_IDENTITY must be 'Apple Development' or 'Apple Distribution'"
            )
        return chosen
    if env.get("ASC_API_KEY_PATH") or env.get("ASC_API_KEY_ID") or env.get("ASC_API_KEY_ISSUER_ID"):
        return "Apple Distribution"
    return "Apple Development"

def archive_command(project, archive, team, identity, auth):
    if identity not in _CODE_SIGN_IDENTITIES:
        raise ValueError("refusing to pass this code sign identity to xcodebuild")
    if not re.fullmatch(r"[A-Z0-9]{10}", team):
        raise ValueError("team id must be 10 letters or digits")
    return [
        "xcodebuild", "-project", project / f"{APP}.xcodeproj", "-scheme", APP,
        "-configuration", "Release", "-destination", "generic/platform=iOS",
        "-archivePath", archive, "-allowProvisioningUpdates",
        *auth,
        f"DEVELOPMENT_TEAM={team}",
        f"PRODUCT_BUNDLE_IDENTIFIER={BUNDLE}",
        "CODE_SIGN_STYLE=Automatic",
        f"CODE_SIGN_IDENTITY={identity}",
        "PROVISIONING_PROFILE_SPECIFIER=",
        "archive",
    ]

def upload_destination(has_api_key):
    """export when an API key is set; upload for a signed-in Xcode account.

    xcodebuild -exportArchive with destination=upload ignores
    -authenticationKeyPath on CI runners and asks for an Apple ID. The API-key
    path exports an IPA and xcrun altool uploads it. `just testflight --upload`
    leaves the three ASC_API_KEY_* variables unset and keeps destination=upload.
    """
    return "export" if has_api_key else "upload"

def export_options(team, external, destination="upload"):
    if destination not in ("upload", "export"):
        raise ValueError("destination must be 'upload' or 'export'")
    return dict(
        method="app-store-connect",
        destination=destination,
        teamID=team,
        signingStyle="automatic",
        testFlightInternalTestingOnly=not external,
        manageAppVersionAndBuildNumber=False,
        uploadSymbols=True,
    )

def exported_ipa(export_dir):
    found = sorted(path for path in Path(export_dir).glob("*.ipa") if path.is_file())
    if len(found) != 1:
        raise RuntimeError(f"Expected one IPA in {export_dir}, found {len(found)}")
    return found[0]

def altool_upload_command(ipa, key_id, issuer):
    """xcrun altool --upload-app. altool reads AuthKey_<id>.p8 from its search path."""
    if _ASC_KEY_ID.fullmatch(key_id) is None:
        raise ValueError("ASC_API_KEY_ID must be 10 uppercase letters or digits")
    if _ASC_ISSUER.fullmatch(issuer) is None:
        raise ValueError("ASC_API_KEY_ISSUER_ID must be a UUID")
    return [
        "xcrun", "altool", "--upload-app", "--type", "ios",
        "--file", str(ipa),
        "--apiKey", key_id,
        "--apiIssuer", issuer,
    ]

def _install_key(source, dest):
    """Copy the .p8 to dest. Return True when this call created dest.

    An existing different key is left in place and refused. A symlink is
    refused so the copy cannot write through to somewhere else.
    """
    if dest.is_symlink():
        raise RuntimeError(f"Refusing to follow a symlink at {dest}")
    data = source.read_bytes()
    if dest.exists():
        if dest.read_bytes() != data:
            raise RuntimeError(
                f"Refusing to overwrite {dest}. Move that API key aside first."
            )
        dest.chmod(0o600)
        return False
    dest.write_bytes(data)
    dest.chmod(0o600)
    return True

def place_altool_key(source, key_id, work, home=None):
    """Put AuthKey_<id>.p8 where altool looks, and list files this call created.

    altool searches ./private_keys relative to its cwd and
    ~/.appstoreconnect/private_keys. work is that cwd. Copies that were
    already there (a Mac that keeps its AuthKey in the home directory) are
    not returned, so the caller does not delete them after the upload.
    """
    if _ASC_KEY_ID.fullmatch(key_id) is None:
        raise ValueError("ASC_API_KEY_ID must be 10 uppercase letters or digits")
    source = Path(source)
    if not source.is_file():
        raise ValueError(f"ASC_API_KEY_PATH is not a file ({source})")
    name = f"AuthKey_{key_id}.p8"
    created = []
    local_dir = Path(work) / "private_keys"
    local_dir.mkdir(parents=True, exist_ok=True)
    local_dir.chmod(0o700)
    if _install_key(source, local_dir / name):
        created.append(local_dir / name)
    home_root = Path.home() if home is None else Path(home)
    home_dir = home_root / ".appstoreconnect" / "private_keys"
    home_dir.mkdir(parents=True, exist_ok=True)
    home_dir.chmod(0o700)
    home_key = home_dir / name
    if _install_key(source, home_key):
        created.append(home_key)
    return Path(work), created

def upload_with_altool(ipa, source, key_id, issuer, work, home=None, runner=None):
    """Export is already done. altool uploads the IPA, then created key copies go away.

    runner replaces the process spawn in tests. Production leaves it unset and
    uses subprocess.run.
    """
    cwd, created = place_altool_key(source, key_id, work, home=home)
    command = [str(part) for part in altool_upload_command(ipa, key_id, issuer)]
    print(f"Uploading {Path(ipa).name} with xcrun altool", flush=True)
    try:
        if runner is None:
            subprocess.run(command, cwd=cwd, check=True)
        else:
            runner(command, cwd=cwd, check=True)
    finally:
        for path in created:
            path.unlink(missing_ok=True)

def export_command(archive, options, export_path, auth):
    return [
        "xcodebuild", "-exportArchive", "-archivePath", archive,
        "-exportOptionsPlist", options, "-exportPath", export_path,
        "-allowProvisioningUpdates",
        *auth,
    ]

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upload", action="store_true", help="upload the archive to TestFlight (internal-only unless --external is set)")
    parser.add_argument("--external", action="store_true", help="allow an uploaded build to be submitted for external beta review")
    parser.add_argument("--check", action="store_true", help="check local prerequisites without building or contacting Apple")
    parser.add_argument("--build-number", default=default_build_number())
    args = parser.parse_args()
    if sys.platform != "darwin":
        parser.error("Run on macOS with Xcode installed")
    for tool in ("xcodebuild", "rustup", "python3"):
        if not shutil.which(tool):
            parser.error(f"Missing {tool}")
    godot = os.environ.get("GODOT_BIN", "godot")
    version = subprocess.check_output([godot, "--version"], text=True).strip()
    if not version.startswith(f"{godot_template.GODOT_VERSION}."):
        parser.error(f"Godot {godot_template.GODOT_VERSION} and matching export templates required; "
                     f"found {version}. Set GODOT_BIN.")
    preset = (ROOT / "export_presets.cfg").read_text()
    match = re.search(r'^application/app_store_team_id="([^"\n]+)"', preset, re.M)
    team = os.environ.get("IOS_TEAM") or (match.group(1) if match else "")
    if not re.fullmatch(r"[A-Z0-9]{10}", team):
        parser.error("Set IOS_TEAM to your Apple Developer Program team ID")
    if not re.fullmatch(r"[1-9][0-9]{0,3}(?:\.[0-9]{1,2}){0,2}", args.build_number):
        parser.error("Build number must have a positive major of up to four digits and up to two components of two digits")
    try:
        auth = asc_auth_args(os.environ)
        identity = code_sign_identity(os.environ)
    except ValueError as exc:
        parser.error(str(exc))
    run("xcodebuild", "-version")
    print(f"{APP}: {BUNDLE}; team {team}; build {args.build_number}", flush=True)
    print(f"Signing identity: {identity}", flush=True)
    if auth:
        print("App Store Connect API key: set", flush=True)
    if args.check:
        prepare_ios_template(dry_run=True)
        return
    # Resolve ios.zip before the Rust build so a missing template fails first.
    # The release preset names this path; without it Godot stops.
    prepare_ios_template(dry_run=False)
    cargo = subprocess.check_output(["rustup", "which", "cargo"], cwd=ROOT, text=True).strip()
    rustc = subprocess.check_output(["rustup", "which", "rustc"], cwd=ROOT, text=True).strip()
    env = dict(os.environ, RUSTC=rustc, IPHONEOS_DEPLOYMENT_TARGET=IOS_MIN)
    run("rustup", "target", "add", "aarch64-apple-ios")
    run(cargo, "build", "-p", CRATE, env=env)
    run(cargo, "build", "--release", "-p", CRATE, "--target", "aarch64-apple-ios", env=ios_release_env(env))
    stage = ROOT / "build" / "testflight" / args.build_number
    stage.mkdir(parents=True, exist_ok=False)
    project = stage / "project"
    project.mkdir()
    run("bash", "tools/godot_headless.sh", "--frame-delay", "800", "--import")
    run("bash", "tools/godot_headless.sh", "--export-release", "iOS", project / f"{APP}.ipa")
    align_framework_minimum_os(project)
    dsyms = [capture_rust_dsym(framework) for framework in sorted(project.rglob(f"{LIB}.framework"))]
    info = project / APP / f"{APP}-Info.plist"
    with info.open("rb") as f:
        metadata = plistlib.load(f)
    metadata["CFBundleVersion"] = args.build_number
    # Neither game requests camera, microphone, or photo access.
    for key in ("NSCameraUsageDescription", "NSMicrophoneUsageDescription", "NSPhotoLibraryUsageDescription"):
        if metadata.get(key) == "":
            metadata.pop(key)
    with info.open("wb") as f:
        plistlib.dump(metadata, f)
    archive = stage / f"{APP}.xcarchive"
    run(*archive_command(project, archive, team, identity, auth))
    install_dsyms(archive, dsyms)
    print(f"Archive: {archive}", flush=True)
    if args.upload:
        has_api_key = bool(auth)
        options = stage / "ExportOptions.plist"
        with options.open("wb") as f:
            plistlib.dump(
                export_options(team, args.external, upload_destination(has_api_key)),
                f,
            )
        export_dir = stage / ("export" if has_api_key else "upload")
        run(*export_command(archive, options, export_dir, auth))
        if has_api_key:
            upload_with_altool(
                exported_ipa(export_dir),
                os.environ["ASC_API_KEY_PATH"],
                os.environ["ASC_API_KEY_ID"],
                os.environ["ASC_API_KEY_ISSUER_ID"],
                stage / "altool",
            )
        print("Uploaded. Wait for Apple processing, then assign the build to a TestFlight group.")

if __name__ == "__main__":
    main()
