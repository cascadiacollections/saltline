#!/usr/bin/env python3
"""Build a signed iOS archive; optionally upload for TestFlight testing.

The release export's custom template is resolved first
(tools/godot_template.py prepare-ios --require). A missing or mismatched
pinned ios.zip fails the upload. The official Godot template is not a
fallback here. The iOS Rust library is built with debug info, then dsymutil
writes a dSYM and the shipped binary is stripped. The dSYM is copied into
the archive so uploadSymbols sends it to App Store Connect.
"""
import argparse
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
    run("xcodebuild", "-version")
    print(f"{APP}: {BUNDLE}; team {team}; build {args.build_number}", flush=True)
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
    run("xcodebuild", "-project", project / f"{APP}.xcodeproj", "-scheme", APP,
        "-configuration", "Release", "-destination", "generic/platform=iOS",
        "-archivePath", archive, "-allowProvisioningUpdates", f"DEVELOPMENT_TEAM={team}",
        f"PRODUCT_BUNDLE_IDENTIFIER={BUNDLE}", "CODE_SIGN_STYLE=Automatic", "CODE_SIGN_IDENTITY=Apple Development",
        "PROVISIONING_PROFILE_SPECIFIER=", "archive")
    install_dsyms(archive, dsyms)
    print(f"Archive: {archive}", flush=True)
    if args.upload:
        options = stage / "ExportOptions.plist"
        with options.open("wb") as f:
            plistlib.dump(dict(method="app-store-connect", destination="upload", teamID=team,
                              signingStyle="automatic", testFlightInternalTestingOnly=not args.external,
                              manageAppVersionAndBuildNumber=False, uploadSymbols=True), f)
        run("xcodebuild", "-exportArchive", "-archivePath", archive,
            "-exportOptionsPlist", options, "-exportPath", stage / "upload", "-allowProvisioningUpdates")
        print("Uploaded. Wait for Apple processing, then assign the build to a TestFlight group.")

if __name__ == "__main__":
    main()
