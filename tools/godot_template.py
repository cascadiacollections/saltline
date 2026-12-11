#!/usr/bin/env python3
"""Salt Line's own Godot export templates: Godot built from source without
the parts of the engine this game never uses (docs/godot-templates.md).
Standard library only and Python 3.9+, like release_version.py.

    godot_template.py key [--track current|next]
        Print the key: a hash of everything that decides what the build
        produces. Two halves: the engine inputs (Godot tag and commit, the
        SCons version, the build profile, the patches, the published
        platforms' SCons flags) and the recipe (the source of this file's
        build and packaging functions, the build action and the publishing
        workflow). The release holding a build is named
        godot-templates-<version>-<key>. --track next is the engine NEXT
        stages (docs/godot-templates.md, "Changing the engine").

    godot_template.py plan {android,ios} [--all] [--rebuild-next] [--github-output FILE]
        What the godot-templates(-ios) workflow builds and publishes, one
        entry per track, as JSON (and as step outputs for the workflow).


    godot_template.py build {android,linux} [--track T] [--arch A] [--src DIR] [--out DIR] [-j N]
        Fetch the pinned Godot source (a shallow clone of the tag, checked
        against the pinned commit) and build one release template into --out
        (default build/godot-templates). Runs the pinned SCons through uv
        (`uvx --from scons==SCONS_VERSION scons`); Android also needs
        ANDROID_HOME with the NDK Godot asks for (Godot installs it with
        sdkmanager when missing). An Android build took 3 minutes on 16
        cores and about 5 on a CI runner.

    godot_template.py fetch [--out DIR] [--require]
        Download the build tools/godot_templates.lock.json names (gh CLI) and
        check every file against the lock's sha256. When the lock is usable
        (`lock_state`: the current key, or the current engine inputs under
        an older recipe, with a warning), anything short of matching files
        fails. When it is for other engine inputs (the profile or flags
        changed and nobody has rebuilt yet), or missing, this prints a
        warning and exits 0 with no files, so the export falls back to the
        official templates; --require makes that fail too, as well as a
        recipe-only drift and a lock that names no Android engine (CI
        passes it on release tags). The Android job's verify-android step
        then rejects that fallback unless STRIPPED_ENGINE=off.

    godot_template.py verify-android APK --engine ENGINE_SO
        Read lib/arm64-v8a/libgodot_android.so out of an exported APK and
        require its GNU build-id to match ENGINE_SO, the locked stripped
        template fetch downloaded. Also require the custom_build version
        string a source build carries (an official template says official).
        Prints both build-ids and the packaged library's size, and appends
        the same lines to GITHUB_STEP_SUMMARY when that file is set. This
        is not part of the build key: a guard change must not force a new
        engine build.

    godot_template.py package-android ENGINE_SO [--official APK] [--out APK]
        Make an Android release template: the official android_release.apk
        with its arm64 engine library replaced by ENGINE_SO and the ABIs
        Salt Line does not ship removed. The Java side is the official one
        of the same Godot tag, so only the native library differs. Fails
        unless ENGINE_SO was built by the same compiler as the official
        engine (the ELF .comment), since both share libc++_shared.so.

    godot_template.py use PRESET TEMPLATE
        Point PRESET's custom_template/release in export_presets.cfg at
        TEMPLATE (an absolute path). For CI's throwaway checkout and local
        exports; the committed presets keep the official templates.

    godot_template.py lock [--dir DIR | --release [--no-ios]]
        Rewrite tools/godot_templates.lock.json for the current key from the
        files in DIR (default build/godot-templates), or with --release from
        the files the godot-templates workflow published for this key, after
        `gh attestation verify` proves each was built by that workflow on
        main. A local lock (--dir) is for trying things out, never for a
        pull request. Either form keeps the lock's ios note. --release also
        pins ios.zip when that asset is in the release and attested by the
        iOS workflow. When the lock moves to another Godot version, --release
        refuses a release without ios.zip unless --no-ios leaves iOS unpinned.

    godot_template.py build-ios [--track T] [--optimize size_extra|size] [--src DIR] [--out DIR] [-j N]
        Build the stripped iOS release static library on a Mac (Xcode) and
        pack it into build/godot-templates/ios.zip by replacing libgodot.a
        inside the track's official ios.zip. Also keeps ios-stripped.zip. This
        is not part of the Android key.

    godot_template.py prepare-ios [--require] [--dry-run]
        Put a zip the iOS release export can open at
        build/godot-templates/ios.zip (the path custom_template/release
        names). Uses a pinned sha256 when a local file or the release
        matches, else a local `just ios-template` zip, else the official
        4.7.2 ios.zip with a warning. --require makes that fallback an error.
"""

from __future__ import annotations

import argparse
import configparser
import dataclasses
import hashlib
import inspect
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.request
import zipfile
import xml.etree.ElementTree as ET
from collections.abc import Callable
from pathlib import Path
from typing import NoReturn

ROOT = Path(__file__).resolve().parent.parent
PROFILE = ROOT / "tools" / "godot_build_profile.json"
# The publishing workflow dogfoods this portable recipe. Hash it as well
# as the legacy local recipe so a real CI build change cannot reuse a release.
PORTABLE_RECIPE = tuple(ROOT / ".github" / "actions" / "build-godot-template" / name
                        for name in ("action.yml", "build.py")) + (ROOT / ".github" / "workflows" / "godot-templates.yml",)
# Changes to the engine source, applied in name order: docs/godot-templates.md, "Patches".
PATCHES = ROOT / "tools" / "godot_patches"
LOCK = ROOT / "tools" / "godot_templates.lock.json"
DEFAULT_OUT = ROOT / "build" / "godot-templates"
REPO = "cascadiacollections/saltline"

# The engine version. GODOT_VERSION in .github/workflows/ci.yml must match
# (checked by `key` when that variable is set, as it is in CI).
GODOT_VERSION = "4.7.2"
GODOT_TAG = f"{GODOT_VERSION}-stable"
# The commit the tag points at. A moved tag fails the build instead of
# quietly building something else.
GODOT_COMMIT = "ed1daf0bf001b61586d9930840f2f1394092c079"
GODOT_GIT = "https://github.com/godotengine/godot.git"
# SCons, pinned: a different SCons can build different bytes. Run through uv.
SCONS_VERSION = "4.11.1"
SCONS = ["uvx", "--from", f"scons=={SCONS_VERSION}", "scons"]
# Who may have built a release this lock trusts (lock --release).
SIGNER_WORKFLOW = f"{REPO}/.github/workflows/godot-templates.yml"
SIGNER_REF = "refs/heads/main"


@dataclasses.dataclass(frozen=True)
class Track:
    """One engine the godot-templates workflows build: a Godot source pin
    plus the build profile and patches applied to it.

    `current` is the engine CI ships (the constants above, read at call
    time). `NEXT`, when set, is the staged one: the workflows build, attest
    and publish it on main, CI keeps shipping `current`, and a later pull
    request promotes it (docs/godot-templates.md, "Changing the engine"). The key
    hashes what a track builds, never its name or file paths, so the
    promoted engine keeps the key it was published under.
    """

    name: str
    version: str
    commit: str
    profile: Path
    patches: Path
    # sha512 of Godot_v<version>-stable_export_templates.tpz (build-ios
    # repacks its ios.zip).
    templates_sha512: str

    @property
    def tag(self) -> str:
        return f"{self.version}-stable"


def current_track() -> Track:
    return Track("current", GODOT_VERSION, GODOT_COMMIT, PROFILE, PATCHES, TEMPLATES_SHA512)


# The staged engine, or None. Set it in the pull request that starts a bump
# (or a profile or patch change) and clear it in the one that promotes it:
#
#   NEXT = Track(
#       name="next",
#       version="4.8",
#       commit="<the commit refs/tags/4.8-stable points at>",
#       profile=ROOT / "tools" / "godot_build_profile.next.json",
#       patches=PATCHES,  # or ROOT / "tools" / "godot_patches.next" (with ios/)
#       templates_sha512="<sha512 of Godot_v4.8-stable_export_templates.tpz>",
#   )
NEXT: Track | None = Track(
    name="next",
    version="4.8",
    commit="6b1d9928daae3867beddb1110a99468b4b09cf34",
    # 4.8: RegEx is core (module_regex_enabled is gone); RD_ENABLED follows
    # rendering_device, not vulkan; tilemap and texture_streaming are new
    # modules the game does not use (#244).
    profile=ROOT / "tools" / "godot_build_profile.next.json",
    patches=PATCHES,  # all three patches apply to 4.8-stable unchanged
    # godot-builds 4.8-stable SHA512-SUMS.txt
    templates_sha512=(
        "1a9f118018565249d83751c9278940b08c1c00bf5c02951a55741a122cefed49"
        "7fe7178832ec3818b3887f7adab03b0e4f07b0526080325292d2a08679f7e307"
    ),
)


def tracks() -> list[Track]:
    """Every engine the workflows keep published: current, then NEXT."""
    out = [current_track()]
    if NEXT is not None:
        if NEXT.name != "next":
            fail(f"NEXT is named {NEXT.name!r}; the staged track must be named 'next'")
        if not NEXT.patches.is_dir() or not NEXT.profile.is_file():
            fail(f"NEXT names {show(NEXT.profile)} and {show(NEXT.patches)}; both must exist")
        if key(NEXT) == key(out[0]):
            fail("NEXT builds exactly what the current track builds; clear it or change what it builds")
        out.append(NEXT)
    return out


def track_named(name: str) -> Track:
    for t in tracks():
        if t.name == name:
            return t
    fail(f"no {name!r} track (NEXT is {'set' if NEXT else 'None'} in tools/godot_template.py)")

# SCons arguments shared by every platform. The build profile holds the
# feature switches (what is left out); these are how it is compiled.
# `lto` and `production` must be on the command line: SConstruct sets them
# after it reads the profile.
COMMON_FLAGS = [
    "target=template_release",
    "production=yes",
    "lto=full",
    "optimize=size_extra",
    "debug_symbols=no",
]
PLATFORM_FLAGS = {
    # Swappy paces Vulkan frames; this build has no Vulkan.
    "android": ["platform=android", "swappy=no"],
    # No text-to-speech or system fonts: the game draws its own text.
    "linux": ["platform=linuxbsd", "speechd=no", "fontconfig=no"],
}
DEFAULT_ARCH = {"android": "arm64", "linux": "x86_64"}
# What the godot-templates workflow builds and CI ships. Linux builds locally
# but is not published (docs/godot-templates.md, "Not covered yet").
PUBLISHED = ["android"]
# Android ABIs in the official template that Salt Line does not ship
# (export_presets.cfg, Android: arm64-v8a only).
ANDROID_ABI = "arm64-v8a"


def fail(msg: str) -> NoReturn:
    print(f"error: {msg}", file=sys.stderr)
    sys.exit(1)


def warn(msg: str) -> None:
    # GitHub turns this into an annotation; locally it is just a line.
    prefix = "::warning::" if os.environ.get("GITHUB_ACTIONS") else "warning: "
    print(f"{prefix}{msg}", file=sys.stderr)


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def output_name(platform: str, arch: str) -> str:
    """The file name SCons writes into bin/."""
    if platform == "android":
        return f"libgodot.android.template_release.{arch}.so"
    return f"godot.linuxbsd.template_release.{arch}"


def scons_args(platform: str, arch: str) -> list[str]:
    return [*PLATFORM_FLAGS[platform], f"arch={arch}", *COMMON_FLAGS]


def engine_inputs(track: Track | None = None) -> str:
    """Hash of what the engine is built from: the Godot tag and commit, the
    SCons version, the patches, the published platforms' SCons flags and the
    build profile. Not the code that runs the build (`recipe_digest`).

    The lock records it as `inputs`. A lock whose key is out of date only
    because the recipe changed still names an engine built from these exact
    inputs, and `lock_state` lets pull requests and main keep shipping it.
    """
    track = track or current_track()
    h = hashlib.sha256()
    h.update(f"{track.tag}\n{track.commit}\nscons {SCONS_VERSION}\n".encode())
    for path in patches(track):
        h.update(path.name.encode())
        h.update(path.read_bytes())
    for platform in PUBLISHED:
        h.update(f"{platform}: {' '.join(scons_args(platform, DEFAULT_ARCH[platform]))}\n".encode())
    # Canonical JSON, so reformatting the profile does not force a rebuild.
    profile = json.loads(track.profile.read_text(encoding="utf-8"))
    h.update(json.dumps(profile, sort_keys=True, separators=(",", ":")).encode())
    return h.hexdigest()[:16]


def recipe_digest() -> str:
    """Hash of the code that builds and packages: this file's build
    functions, the build action and the publishing workflow. A change to
    any of them (a pinned action bumped, a flag in build.py) moves every
    track's key, so a real CI build change cannot reuse a release."""
    h = hashlib.sha256()
    for fn in RECIPE:
        h.update(inspect.getsource(fn).encode())
    for path in PORTABLE_RECIPE:
        h.update(path.name.encode())
        h.update(path.read_bytes())
    return h.hexdigest()[:16]


def key(track: Track | None = None) -> str:
    track = track or current_track()
    env_version = os.environ.get("GODOT_VERSION")
    if track.name == "current" and env_version and env_version != track.version:
        fail(
            f"GODOT_VERSION is {env_version} but tools/godot_template.py pins {track.version}; "
            "bump both together (docs/godot-templates.md, 'Bumping Godot')"
        )
    h = hashlib.sha256(f"inputs {engine_inputs(track)}\nrecipe {recipe_digest()}\n".encode())
    return h.hexdigest()[:16]


def release_tag(k: str, track: Track | None = None) -> str:
    return f"godot-templates-{(track or current_track()).version}-{k}"


def run(cmd: list[str], cwd: Path | None = None) -> None:
    print("+ " + " ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=cwd, check=True)


def fetch_source(src: Path, track: Track | None = None) -> None:
    track = track or current_track()
    if not (src / ".git").exists():
        src.parent.mkdir(parents=True, exist_ok=True)
        run(["git", "clone", "--depth", "1", "--branch", track.tag, GODOT_GIT, str(src)])
    head = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=src, check=True, capture_output=True, text=True
    ).stdout.strip()
    if head != track.commit:
        fail(f"{src} is at {head}, not {track.tag} ({track.commit})")
    dirty = subprocess.run(
        ["git", "status", "--porcelain", "--untracked-files=no"],
        cwd=src, check=True, capture_output=True, text=True,
    ).stdout.strip()
    if dirty:
        fail(f"{src} has local changes to tracked files (a build that was killed leaves "
             f"its patches on: `git -C {src} checkout -- .` takes them off):\n{dirty}")


def check_profile(src: Path, track: Track | None = None) -> None:
    """Godot applies a build profile's options without checking their names,
    so an option renamed or removed in a new Godot would be silently ignored.
    Fail instead when this source tree does not know one."""
    track = track or current_track()
    profile = json.loads(track.profile.read_text(encoding="utf-8"))
    known = (src / "SConstruct").read_text(encoding="utf-8")
    for detect in (src / "platform").glob("*/detect.py"):
        known += detect.read_text(encoding="utf-8")
    unknown = []
    for option in profile.get("disabled_build_options", {}):
        m = re.fullmatch(r"module_(\w+)_enabled", option)
        if m:
            if not (src / "modules" / m.group(1) / "config.py").is_file():
                unknown.append(option)
        elif f'"{option}"' not in known:
            unknown.append(option)
    if unknown:
        fail(f"{track.profile.name} sets options Godot {track.tag} does not have: {', '.join(unknown)}")


def patches(track: Track | None = None) -> list[Path]:
    return sorted((track or current_track()).patches.glob("*.patch"))


def patch_source(src: Path, reverse: bool = False, track: Track | None = None) -> None:
    """Apply every patch to the source tree, or take them off again. A patch
    that does not apply cleanly (a Godot upgrade moved the code) fails the
    build instead of building something half patched."""
    todo = patches(track)
    for patch in reversed(todo) if reverse else todo:
        run(["git", "apply", *(["--reverse"] if reverse else []), "--whitespace=nowarn", str(patch)], cwd=src)


def build(platform: str, arch: str | None, src: Path, out: Path, jobs: int, track: Track | None = None) -> None:
    track = track or current_track()
    arch = arch or DEFAULT_ARCH[platform]
    fetch_source(src, track)
    check_profile(src, track)
    patch_source(src, track=track)
    try:
        run([*SCONS, f"-j{jobs}", *scons_args(platform, arch), f"build_profile={track.profile}"], cwd=src)
    finally:
        # The tree goes back to the tag, so the next build's check of it holds.
        patch_source(src, reverse=True, track=track)
    built = src / "bin" / output_name(platform, arch)
    if platform == "android":
        # Android builds move the library into the Gradle project's libs.
        abi = {"arm64": "arm64-v8a", "x86_64": "x86_64"}.get(arch, arch)
        built = src / "platform" / "android" / "java" / "lib" / "libs" / "release" / abi / "libgodot_android.so"
    if not built.is_file():
        fail(f"SCons finished but {built} is missing")
    out.mkdir(parents=True, exist_ok=True)
    dest = out / output_name(platform, arch)
    shutil.copy2(built, dest)
    print(f"{dest}  {dest.stat().st_size} bytes  sha256 {sha256(dest)}")


def template_release_dir() -> str:
    """Directory name under export_templates/.

    Unset, this is the 4.7.2 stable pin (`4.7.2.stable`). The 4.8 trial sets
    GODOT_TEMPLATE_VERSION=4.8.beta3 for its own export step. This is not
    GODOT_VERSION: `key` treats that variable as the shipping pin and fails
    if it disagrees.
    """
    override = os.environ.get("GODOT_TEMPLATE_VERSION", "").strip()
    if override:
        if not re.fullmatch(r"\d+\.\d+(?:\.\d+)?\.(?:stable|beta\d*|rc\d*|dev\d*)", override):
            fail(f"GODOT_TEMPLATE_VERSION={override!r} is not a Godot template directory name")
        return override
    return f"{GODOT_VERSION}.stable"


def official_templates() -> Path:
    """Where the Godot editor keeps the official templates for this version."""
    if sys.platform == "darwin":
        base = Path.home() / "Library" / "Application Support" / "Godot"
    elif sys.platform == "win32":
        base = Path(os.environ["APPDATA"]) / "Godot"
    else:
        base = Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local" / "share")) / "godot"
    return base / "export_templates" / template_release_dir()


def elf_comment(data: bytes) -> list[str]:
    """The strings in an ELF64 little-endian file's .comment section: the
    compiler and linker versions that built it."""
    if data[:6] != b"\x7fELF\x02\x01":
        fail("not a 64-bit little-endian ELF file")
    shoff = int.from_bytes(data[0x28:0x30], "little")
    shentsize = int.from_bytes(data[0x3A:0x3C], "little")
    shnum = int.from_bytes(data[0x3C:0x3E], "little")
    shstrndx = int.from_bytes(data[0x3E:0x40], "little")

    def section(i: int) -> tuple[int, int, int]:
        base = shoff + i * shentsize
        name = int.from_bytes(data[base : base + 4], "little")
        off = int.from_bytes(data[base + 0x18 : base + 0x20], "little")
        size = int.from_bytes(data[base + 0x20 : base + 0x28], "little")
        return name, off, size

    _, stroff, _ = section(shstrndx)
    for i in range(shnum):
        name, off, size = section(i)
        end = data.index(b"\0", stroff + name)
        if data[stroff + name : end] == b".comment":
            return [x.decode("utf-8", "replace") for x in data[off : off + size].split(b"\0") if x]
    return []


def check_compiler(engine: bytes, official: bytes) -> None:
    """The stripped engine and the official one must come from the same
    compiler: they load the same libc++_shared.so from the template."""
    ours, theirs = elf_comment(engine), elf_comment(official)
    if not ours or not theirs or ours[0] != theirs[0]:
        fail(
            "the engine was not built by the compiler the official template was "
            f"(ours: {ours[:1]}, official: {theirs[:1]}); build with the NDK Godot "
            "asks for (platform/android/detect.py, get_ndk_version)"
        )
    print(f"compiler matches the official engine: {ours[0]}")


def package_android(engine: Path, official: Path, out: Path) -> None:
    if not official.is_file():
        fail(f"official Android template not found at {official} (install Godot's export templates)")
    lib = f"lib/{ANDROID_ABI}/libgodot_android.so"
    with zipfile.ZipFile(official) as src:
        check_compiler(engine.read_bytes(), src.read(lib))
    out.parent.mkdir(parents=True, exist_ok=True)
    replaced = False
    with zipfile.ZipFile(official) as src, zipfile.ZipFile(out, "w") as dst:
        for info in src.infolist():
            name = info.filename
            if name.startswith("lib/") and not name.startswith(f"lib/{ANDROID_ABI}/"):
                continue  # an ABI the preset does not export
            if name == lib:
                data, replaced = engine.read_bytes(), True
            else:
                data = src.read(info)
            # Same name, time and compression as the official entry: Godot's
            # exporter copies each template entry with its own method.
            dst.writestr(info, data, compress_type=info.compress_type)
    if not replaced:
        fail(f"{official} has no {lib}")
    print(f"{out}  {out.stat().st_size} bytes")


def set_preset_template(preset: str, template: str) -> None:
    path = ROOT / "export_presets.cfg"
    lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
    section_of, current = {}, None
    for line in lines:
        m = re.match(r"^\[(preset\.\d+)\]\s*$", line)
        if m:
            current = m.group(1)
        elif current and line.startswith("name="):
            section_of[line.split("=", 1)[1].strip().strip('"')] = current
            current = None
    if preset not in section_of:
        fail(f"no preset named {preset!r} in export_presets.cfg")
    want = f"[{section_of[preset]}.options]"
    entry = f'custom_template/release="{template}"\n'
    out, in_options, done = [], False, False
    for line in lines:
        if line.strip().startswith("["):
            in_options = line.strip() == want
            out.append(line)
            if in_options:
                out.append(entry)
                done = True
            continue
        if in_options and line.startswith("custom_template/release="):
            continue
        out.append(line)
    if not done:
        fail(f"preset {preset!r} has no {want} section")
    path.write_text("".join(out), encoding="utf-8")
    print(f"{preset}: custom_template/release={template}")


def prepare_android(debug: bool = False) -> None:
    """Install the official Gradle project and apply Salt Line's tracked overlays.

    Gradle ignores custom_template/release APKs. Carry their native engine
    into the official AAR instead, keeping the Java runtime and libc++ paired.
    """
    source = official_templates() / "android_source.zip"
    directory = ROOT / "android" / "build"
    if not source.is_file():
        fail(f"missing {source}; install Godot's export templates")
    # Start from an empty directory. Extracting over an older template keeps
    # files the new one renamed: 4.8 moved GodotApp.java to app/GodotApplication.java,
    # and the stale 4.7.2 class failed to compile against 4.8's Gradle project.
    if directory.exists():
        shutil.rmtree(directory)
    directory.mkdir(parents=True)
    with zipfile.ZipFile(source) as archive:
        for info in archive.infolist():
            dest = (directory / info.filename).resolve()
            if not dest.is_relative_to(directory.resolve()):
                fail("Android source template contains an unsafe path")
        archive.extractall(directory)
    (directory / ".gdignore").touch()
    (directory.parent / ".build_version").write_text(f"{template_release_dir()}\n")
    (directory / "gradlew").chmod(0o755)

    android = "http://schemas.android.com/apk/res/android"
    ET.register_namespace("android", android)
    ET.register_namespace("tools", "http://schemas.android.com/tools")
    manifest = directory / "src" / "main" / "AndroidManifest.xml"
    tree = ET.parse(manifest)
    application = tree.getroot().find("application")
    overlay = ET.parse(ROOT / "android" / "AndroidManifest.xml").getroot().find("application")
    if application is None or overlay is None:
        fail("Android manifest has no application")
    application.attrib.update(overlay.attrib)
    application.extend(overlay)
    tree.write(manifest, encoding="utf-8", xml_declaration=True)
    shutil.copytree(ROOT / "android" / "res", directory / "res", dirs_exist_ok=True)

    # Restore the AAR from the official source zip on every invocation, so a
    # switch back to the stock template cannot silently retain a stripped .so.
    presets = configparser.ConfigParser(interpolation=None, strict=False)
    presets.read(ROOT / "export_presets.cfg")
    section = next((s for s in presets.sections() if presets.get(s, "name", fallback="") == '"Android"'), None)
    if section is None:
        fail("no preset named 'Android' in export_presets.cfg")
    variant = "debug" if debug else "release"
    custom = presets.get(f"{section}.options", f"custom_template/{variant}", fallback="").strip('"')
    if custom:
        aar = directory / "libs" / variant / f"godot-lib.template_{variant}.aar"
        with zipfile.ZipFile(custom) as apk, zipfile.ZipFile(aar) as original:
            native = apk.read(f"lib/{ANDROID_ABI}/libgodot_android.so")
            entry = f"jni/{ANDROID_ABI}/libgodot_android.so"
            check_compiler(native, original.read(entry))
            with tempfile.NamedTemporaryFile(dir=directory, suffix=".aar", delete=False) as temp:
                staged = Path(temp.name)
            try:
                with zipfile.ZipFile(staged, "w") as output:
                    for info in original.infolist():
                        output.writestr(info, native if info.filename == entry else original.read(info))
            except BaseException:
                staged.unlink(missing_ok=True)
                raise
        # Close the input before replacing it (also works on Windows).
        staged.replace(aar)
    print(f"Android Gradle source prepared: {directory}")


def read_lock() -> dict:
    try:
        return json.loads(LOCK.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return {}


def download(release: str, names: list[str], into: Path) -> bool:
    cmd = ["gh", "release", "download", release, "--repo", REPO, "--dir", str(into)]
    for n in names:
        cmd += ["--pattern", n]
    print("+ " + " ".join(cmd), flush=True)
    return subprocess.run(cmd, check=False).returncode == 0


def lock_state(lock: dict) -> tuple[str | None, str]:
    """Whether CI may ship the lock's Android engine, and why.

    ``exact``: the lock is for the current key. ``recipe``: the key moved
    only because the build code did (`recipe_digest`), and the lock still
    names an engine attested from main and built from the current inputs;
    pull requests and main ship it with a warning until the re-pin lands,
    a release tag does not (`fetch --require`). ``None``: the lock is for
    another engine (Godot version, profile or patches), or is missing.
    """
    k = key()
    if lock.get("key") == k:
        return "exact", f"the lock is for the current key {k}"
    if lock.get("key") and lock.get("inputs") == engine_inputs():
        return "recipe", (
            f"the build code changed since {lock.get('release')} was pinned (key {lock.get('key')}, "
            f"current {k}); it was built from the current engine inputs, so it is still used. "
            "Re-pin before tagging: the godot-templates workflow publishes the new key and pushes a "
            "godot-templates/pin-* branch, or run `godot_template.py lock --release`"
        )
    return None, (
        f"tools/godot_templates.lock.json is for key {lock.get('key')}, the build inputs are {k} "
        "(run the godot-templates workflow, then `godot_template.py lock --release`; to change the "
        "engine without a red main, stage it as NEXT: docs/godot-templates.md, 'Changing the engine')"
    )


def attested(path: Path, workflow: str) -> bool:
    """True when gh shows `path` was built by `workflow` in this repo, on main."""
    signer = f"{REPO}/.github/workflows/{workflow}"
    cmd = [
        "gh", "attestation", "verify", str(path), "--repo", REPO,
        "--signer-workflow", signer, "--source-ref", SIGNER_REF,
    ]
    print("+ " + " ".join(cmd), flush=True)
    return subprocess.run(cmd, check=False).returncode == 0


def lock_from_release(no_ios: bool = False) -> None:
    k = key()
    tag = release_tag(k)
    names = [output_name(p, DEFAULT_ARCH[p]) for p in PUBLISHED]
    with tempfile.TemporaryDirectory() as tmp:
        cmd = ["gh", "release", "download", tag, "--repo", REPO, "--dir", tmp]
        print("+ " + " ".join(cmd), flush=True)
        if subprocess.run(cmd, check=False).returncode != 0:
            fail(f"no release {tag}; run the godot-templates workflow first")
        found = [Path(tmp) / n for n in names if (Path(tmp) / n).is_file()]
        if not found:
            fail(f"{tag} holds none of {names}")
        for f in found:
            # Built by the godot-templates workflow, from main, in this repo.
            if not attested(f, "godot-templates.yml"):
                fail(f"{f.name} in {tag} has no valid attestation from {SIGNER_WORKFLOW} on {SIGNER_REF}")
        ios = Path(tmp) / IOS_ZIP
        moved = read_lock().get("godot") not in (None, GODOT_TAG)
        if moved and not ios.is_file() and not no_ios:
            # The pinned ios.zip is the old Godot's: it cannot ride along.
            fail(
                f"{tag} has no ios.zip yet, and this lock moves Godot to {GODOT_TAG}. Wait for "
                "godot-templates-ios to upload it, or pass --no-ios to leave iOS unpinned"
            )
        write_lock(Path(tmp), clear_ios=moved and not ios.is_file())
        adopt_published_ios(Path(tmp), tag)


def write_lock(directory: Path, clear_ios: bool = False) -> None:
    k = key()
    files = {}
    for platform in PUBLISHED:
        f = directory / output_name(platform, DEFAULT_ARCH[platform])
        if f.is_file():
            files[f.name] = sha256(f)
    if not files:
        fail(f"no built templates in {directory}")
    # build-ios does not change the Android key. Keep the iOS note across an
    # Android re-lock: it names the release its zip is on, which an Android
    # re-pin (a recipe change, say) does not move. A local ios.zip is not
    # pinned here; lock --release records it only after the iOS workflow's
    # attestation checks out.
    previous = read_lock()
    note = previous.get("ios")
    ios: dict = {"archive": "ios.zip", "release": None, "sha256": None}
    if isinstance(note, dict) and not clear_ios:
        ios["archive"] = note.get("archive") or "ios.zip"
        ios["sha256"] = note.get("sha256")
        # Locks from before `ios.release` had the zip on the Android release.
        ios["release"] = note.get("release") or (previous.get("release") if ios["sha256"] else None)
    lock = {
        "godot": GODOT_TAG,
        "commit": GODOT_COMMIT,
        "key": k,
        "inputs": engine_inputs(),
        "release": release_tag(k),
        "files": dict(sorted(files.items())),
        "ios": ios,
    }
    LOCK.write_text(json.dumps(lock, indent=2) + "\n", encoding="utf-8")
    try:
        shown = LOCK.relative_to(ROOT)
    except ValueError:
        shown = LOCK
    print(f"wrote {shown} for {lock['release']}")


def adopt_published_ios(directory: Path, release: str) -> None:
    """Pin ios.zip from a release download when the iOS workflow attested it.

    No asset leaves the existing ios note (null until the first pin). A file
    that fails attestation is an error, not a silent skip.
    """
    ios = directory / IOS_ZIP
    if not ios.is_file():
        print("release has no ios.zip; ios.sha256 is unchanged")
        return
    if not attested(ios, "godot-templates-ios.yml"):
        fail(f"ios.zip has no valid attestation from {REPO}/.github/workflows/godot-templates-ios.yml on {SIGNER_REF}")
    lock = read_lock()
    lock["ios"] = {"archive": IOS_ZIP, "release": release, "sha256": sha256(ios)}
    LOCK.write_text(json.dumps(lock, indent=2) + "\n", encoding="utf-8")
    print(f"pinned ios.zip sha256 {lock['ios']['sha256']}")


def fetch(out: Path, require: bool) -> None:
    def unavailable(msg: str) -> None:
        if require:
            fail(msg)
        warn(msg + "; exporting with the official Godot templates")
        sys.exit(0)

    lock = read_lock()
    state, why = lock_state(lock)
    if state is None:
        unavailable(why)
    if state == "recipe":
        if require:
            # A release ships exactly what the current recipe publishes.
            fail(why)
        warn(why)
    if lock.get("release") != release_tag(lock["key"]):
        fail(f"tools/godot_templates.lock.json names release {lock.get('release')}, "
             f"not {release_tag(lock['key'])} for its key; write it with `lock --release`")
    engine = output_name("android", DEFAULT_ARCH["android"])
    if require and engine not in lock.get("files", {}):
        fail(f"tools/godot_templates.lock.json pins no {engine}")
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        names = list(lock["files"])
        if not download(lock["release"], names, Path(tmp)):
            # The lock is usable, so this build is meant to ship it.
            fail(f"could not download {lock['release']}")
        for n in names:
            got = Path(tmp) / n
            if not got.is_file():
                fail(f"{lock['release']} has no {n}")
            digest = sha256(got)
            if digest != lock["files"][n]:
                fail(f"{n} from {lock['release']} has sha256 {digest}, the lock says {lock['files'][n]}")
            shutil.move(str(got), out / n)
            print(f"{out / n}  sha256 {digest}  (matches the lock)")


def needs_repin(assets: Callable[[str], list[str] | None] | None = None) -> bool:
    """True when the lock is not for the current key but that key's release
    is already published: a promotion or re-pin locked before a recipe
    change landed, which no publish will re-pin."""
    if lock_state(read_lock())[0] == "exact":
        return False
    return (assets or release_assets)(release_tag(key())) is not None


def write_plan(entries: list[dict], github_output: Path | None, repin: bool = False) -> None:
    """Print the plan; with --github-output also write the workflow outputs:
    ``matrix`` and ``any`` (what to build), ``publish`` and ``publish_any``
    (what to publish), ``current`` (whether the current track's key is
    among them, which the re-pin job waits for) and ``repin`` (re-pin
    without a publish: `needs_repin`)."""
    publish = [e for e in entries if e["publish"]]
    print(json.dumps(entries, indent=2))
    if github_output is None:
        return
    with github_output.open("a", encoding="utf-8") as out:
        out.write(f"repin={'true' if repin else 'false'}\n")
        out.write(f"matrix={json.dumps({'include': entries})}\n")
        out.write(f"any={'true' if entries else 'false'}\n")
        out.write(f"publish={json.dumps({'include': publish})}\n")
        out.write(f"publish_any={'true' if publish else 'false'}\n")
        out.write(f"current={'true' if any(e['track'] == 'current' for e in publish) else 'false'}\n")


def release_assets(tag: str) -> list[str] | None:
    """Asset names of a release, or None when there is no such release."""
    cmd = ["gh", "release", "view", tag, "--repo", REPO, "--json", "assets"]
    got = subprocess.run(cmd, check=False, capture_output=True, text=True)
    if got.returncode != 0:
        if "release not found" in got.stderr.lower():
            return None
        # Anything else (rate limit, network) must not look unpublished and
        # start a build whose publish would then collide.
        fail(f"`{' '.join(cmd)}` failed: {got.stderr.strip()}")
    return [a["name"] for a in json.loads(got.stdout).get("assets", [])]


def plan(kind: str, build_all: bool = False, rebuild_next: bool = False,
         assets: Callable[[str], list[str] | None] | None = None) -> list[dict]:
    """What a godot-templates workflow should build, one entry per track.

    android: every track whose release does not exist yet (a published key
    is never rebuilt). ios: every track whose Android release exists, when
    the current track's ios.sha256 is unpinned, or the next release has no
    ios.zip yet (``rebuild_next`` replaces it, after an iOS-only change);
    ``build_all`` builds the rest without publishing them. Each entry says
    whether to ``publish``.
    """
    assets = assets or release_assets
    lock = read_lock()
    entries = []
    for t in tracks():
        k = key(t)
        rel = release_tag(k, t)
        entry = {
            "track": t.name, "version": t.version, "tag": t.tag, "commit": t.commit,
            "profile": show(t.profile), "patches": show(t.patches), "key": k, "release": rel,
            # What the build action adds to its own release flags (build.py
            # COMMON, which test_godot_template holds equal to COMMON_FLAGS).
            "flags": json.dumps([f for f in PLATFORM_FLAGS["android"] if not f.startswith("platform=")]),
        }
        have = assets(rel)
        if kind == "android":
            if have is None:
                entries.append({**entry, "publish": True})
            else:
                print(f"{t.name}: {rel} is already published", file=sys.stderr)
            continue
        if have is None:
            print(f"{t.name}: {rel} is not published yet; godot-templates runs this workflow "
                  "again once it is", file=sys.stderr)
            continue
        if t.name == "current":
            needed = ios_pinned_sha(lock) is None
        else:
            needed = rebuild_next or IOS_ZIP not in have
        if needed or build_all:
            entries.append({**entry, "publish": needed})
    return entries


def _u16(data: bytes, off: int) -> int:
    return int.from_bytes(data[off : off + 2], "little")


def _u32(data: bytes, off: int) -> int:
    return int.from_bytes(data[off : off + 4], "little")


def _u64(data: bytes, off: int) -> int:
    return int.from_bytes(data[off : off + 8], "little")


def _note_align(align: int) -> int:
    # GNU build-id notes are padded to 4 bytes. ELF64 core notes use 8.
    return align if align in (4, 8) else 4


def _padded(size: int, align: int) -> int:
    return (size + align - 1) & ~(align - 1)


def _gnu_ids_in_notes(blob: bytes, align: int) -> list[str]:
    """Build-ids (lowercase hex) of NT_GNU_BUILD_ID notes in one note blob."""
    align = _note_align(align)
    found: list[str] = []
    i = 0
    while i + 12 <= len(blob):
        namesz, descsz, ntype = _u32(blob, i), _u32(blob, i + 4), _u32(blob, i + 8)
        # A broken header would otherwise walk off into the file.
        if namesz > 256 or descsz > 1024:
            break
        name_off = i + 12
        desc_off = name_off + _padded(namesz, align)
        next_off = desc_off + _padded(descsz, align)
        if next_off <= i or desc_off + descsz > len(blob) or next_off > len(blob):
            break
        name = blob[name_off : name_off + namesz].split(b"\0", 1)[0]
        if name == b"GNU" and ntype == 3 and descsz:
            found.append(blob[desc_off : desc_off + descsz].hex())
        i = next_off
    return found


def _note_ranges(data: bytes) -> list[tuple[int, int, int]]:
    """(offset, size, align) of SHT_NOTE sections, or PT_NOTE segments when
    the section headers are gone. A stripped Android library keeps both."""
    ranges: list[tuple[int, int, int]] = []
    if len(data) < 64:
        return ranges
    shoff, shentsize, shnum = _u64(data, 0x28), _u16(data, 0x3A), _u16(data, 0x3C)
    if shoff and shnum and shentsize >= 64:
        for i in range(shnum):
            base = shoff + i * shentsize
            if base + 64 > len(data):
                break
            if _u32(data, base + 4) != 7:  # SHT_NOTE
                continue
            off, size, align = _u64(data, base + 24), _u64(data, base + 32), _u64(data, base + 48)
            if size and off + size <= len(data):
                ranges.append((off, size, align))
        if ranges:
            return ranges
    phoff, phentsize, phnum = _u64(data, 0x20), _u16(data, 0x36), _u16(data, 0x38)
    if not (phoff and phnum and phentsize >= 56):
        return ranges
    for i in range(phnum):
        base = phoff + i * phentsize
        if base + 56 > len(data):
            break
        if _u32(data, base) != 4:  # PT_NOTE
            continue
        off, size, align = _u64(data, base + 8), _u64(data, base + 32), _u64(data, base + 48)
        if size and off + size <= len(data):
            ranges.append((off, size, align))
    return ranges


def gnu_build_id(data: bytes) -> str:
    """The GNU build-id of an ELF64 little-endian file, lowercase hex.

    Raises ValueError when the file is not that ELF class or has no
    NT_GNU_BUILD_ID note. Section headers win; program headers cover a
    library whose section headers were removed."""
    if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01":
        raise ValueError("not a 64-bit little-endian ELF file")
    found: list[str] = []
    for off, size, align in _note_ranges(data):
        for build_id in _gnu_ids_in_notes(data[off : off + size], align):
            if build_id not in found:
                found.append(build_id)
    if not found:
        raise ValueError("ELF file has no GNU build-id note")
    if len(found) > 1:
        raise ValueError(f"ELF file has more than one GNU build-id: {', '.join(found)}")
    return found[0]


def _zip_method(info: zipfile.ZipInfo) -> str:
    names = {zipfile.ZIP_STORED: "stored", zipfile.ZIP_DEFLATED: "deflated"}
    return names.get(info.compress_type, f"method {info.compress_type}")


def _step_summary(text: str) -> None:
    path = os.environ.get("GITHUB_STEP_SUMMARY")
    if not path:
        return
    with open(path, "a", encoding="utf-8") as handle:
        handle.write(text)
        if not text.endswith("\n"):
            handle.write("\n")


def verify_android(apk: Path, engine: Path) -> None:
    """Fail unless the APK's arm64 engine is the locked stripped template.

    Compares GNU build-ids and requires the custom_build version string
    Godot stamps on a source build. Prints both ids and the packaged
    library's size before failing, so the job log shows the mismatch.
    """
    lib = f"lib/{ANDROID_ABI}/libgodot_android.so"
    if not apk.is_file():
        fail(f"APK not found at {apk}")
    try:
        with zipfile.ZipFile(apk) as archive:
            info = archive.getinfo(lib)
            data = archive.read(info)
    except zipfile.BadZipFile:
        fail(f"{apk} is not a zip APK")
    except KeyError:
        fail(f"{apk} has no {lib}")

    problems: list[str] = []
    try:
        got = gnu_build_id(data)
    except ValueError as exc:
        got = ""
        problems.append(str(exc))
    custom = b"custom_build" in data
    want = ""
    if not engine.is_file():
        problems.append(f"locked template not found at {engine}")
    else:
        try:
            want = gnu_build_id(engine.read_bytes())
        except ValueError as exc:
            problems.append(f"template: {exc}")
    if want and got and got != want:
        problems.append(f"build-id {got} does not match the locked template {want}")
    if not custom:
        problems.append("no custom_build version string; this is not a source-built engine")

    got_text = got or "MISSING"
    want_text = want or "MISSING"
    custom_text = "present" if custom else "MISSING"
    method = _zip_method(info)
    print(f"apk: {apk}", flush=True)
    print(f"{lib}: {info.file_size} bytes ({method})", flush=True)
    print(f"build-id: {got_text}", flush=True)
    print(f"template: {engine}", flush=True)
    print(f"template build-id: {want_text}", flush=True)
    print(f"custom_build: {custom_text}", flush=True)
    _step_summary(
        "### Stripped engine\n\n"
        f"`{lib}` in `{apk.name}`: {info.file_size:,} bytes ({method})\n\n"
        f"- APK build-id: `{got_text}`\n"
        f"- Template build-id: `{want_text}`\n"
        f"- custom_build: {custom_text}\n"
    )
    if problems:
        fail(f"{apk.name}: " + "; ".join(problems))


# What `key` hashes the source of. Defined after them; read at call time.
# verify_android and gnu_build_id are not here: a change to the post-export
# guard must not move the key or force a new engine build.
# build_ios / prepare_ios are not here either. Hashing them would move the
# Android key and drop the pinned engine before a new attested build exists.
RECIPE = (output_name, scons_args, fetch_source, check_profile, patches, patch_source, build, elf_comment,
          check_compiler, package_android)

def templates_name(track: Track) -> str:
    return f"Godot_v{track.tag}_export_templates.tpz"


def templates_url(track: Track) -> str:
    return f"https://github.com/godotengine/godot/releases/download/{track.tag}/{templates_name(track)}"


# Official export templates for this pin. build-ios swaps one static library
# inside ios.zip; it does not change the Android engine.
TEMPLATES_NAME = f"Godot_v{GODOT_TAG}_export_templates.tpz"
TEMPLATES_URL = (
    "https://github.com/godotengine/godot/releases/download/"
    f"{GODOT_TAG}/{TEMPLATES_NAME}"
)
# sha512 of that upstream archive. Same bytes racer pins for 4.7.2.
TEMPLATES_SHA512 = (
    "ca4d71c4d7b81dfc15d1a98baa07534aa95b03fdda78a0075b06672e1648d2e5"
    "f40980c9adc28d23e1b92e732ee7bf3461997aa804af74ec2fcd7a93ccb84079"
)
# Inside the official ios.zip. Godot 4.7.2's Apple export looks this up by
# the xcframework name (editor/export/editor_export_platform_apple_embedded.cpp).
IOS_LIB_SUFFIX = "libgodot.ios.release.xcframework/ios-arm64/libgodot.a"
# What the iOS preset's custom_template/release names. build-ios also keeps
# a copy that prepare-ios will not overwrite with the official template.
IOS_ZIP = "ios.zip"
IOS_KIND = "ios.zip.kind"
IOS_STRIPPED = "ios-stripped.zip"


def sha512(path: Path) -> str:
    h = hashlib.sha512()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def release_flags(platform: str, arch: str, optimize: str) -> list[str]:
    """The Android release flags, for another platform. `swappy` is Android-only
    (it paces Vulkan, and this profile has no Vulkan)."""
    if optimize not in ("size", "size_extra"):
        fail(f"optimize must be size or size_extra, not {optimize}")
    return [
        f"platform={platform}",
        "target=template_release",
        "production=yes",
        "lto=full",
        f"optimize={optimize}",
        "debug_symbols=no",
        f"arch={arch}",
    ]


def ios_profile(dest: Path, track: Track | None = None) -> Path:
    """The committed profile with `metal` removed.

    Godot 4.7.2's SConstruct copies a profile's options onto the environment
    after it has read the command line, so `metal=yes` on the scons line
    cannot override `"metal": false`. platform/ios/detect.py defaults Metal
    on, and the pinned iOS archive was built with it still compiled in.
    The project does not select that driver: glslang stays stripped, and
    Mobile's boot blit is then a null shader (project.godot
    `rendering_method.ios`). Android stays on the committed profile, where
    Metal is off.
    """
    profile = json.loads((track or current_track()).profile.read_text(encoding="utf-8"))
    options = profile.setdefault("disabled_build_options", {})
    options.pop("metal", None)
    # Since 4.8, SConstruct turns metal off whenever rendering_device is off,
    # and the Mobile renderer needs RenderingDevice. The Android profile sets
    # rendering_device: false, so iOS drops it and keeps the default (on).
    # The 4.7.2 profile has no such option, so this is a no-op there.
    options.pop("rendering_device", None)
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(json.dumps(profile, indent="\t") + "\n", encoding="utf-8")
    return dest


def platform_patches(platform: str, track: Track | None = None) -> list[Path]:
    """Patches only one platform's engine takes: tools/godot_patches/<platform>/
    (docs/godot-templates.md). `patches()` does not look in the folders, so
    neither the Android key nor the Android build sees them, and a change to
    one moves only the key of the platform it is for."""
    return sorted(((track or current_track()).patches / platform).glob("*.patch"))


def apply_patches(src: Path, todo: list[Path], reverse: bool = False) -> None:
    for patch in reversed(todo) if reverse else todo:
        run(["git", "apply", *(["--reverse"] if reverse else []), "--whitespace=nowarn", str(patch)], cwd=src)


def scons_release(src: Path, jobs: int, flags: list[str], profile: Path, platform: str = "",
                  track: Track | None = None) -> None:
    """A release build from the patched source: the shared patches, then
    the platform's own (`platform_patches`) on top, taken off in reverse."""
    track = track or current_track()
    extra = platform_patches(platform, track) if platform else []
    fetch_source(src, track)
    check_profile(src, track)
    patch_source(src, track=track)
    try:
        apply_patches(src, extra)
        try:
            run([*SCONS, f"-j{jobs}", *flags, f"build_profile={profile}"], cwd=src)
        finally:
            apply_patches(src, extra, reverse=True)
    finally:
        patch_source(src, reverse=True, track=track)


def one_product(src: Path, pred: Callable[[str], bool]) -> Path:
    found = sorted(p for p in (src / "bin").iterdir() if p.is_file() and pred(p.name))
    if len(found) != 1:
        names = ", ".join(sorted(p.name for p in (src / "bin").glob("*"))) or "(empty bin/)"
        fail(f"expected one build product, found {len(found)} ({names})")
    return found[0]


def official_ios_zip(cache: Path, track: Track | None = None) -> Path:
    """ios.zip from the track's official export templates, sha512-checked."""
    track = track or current_track()
    # Per version: build-ios caches in the parent of every track's source.
    dest = cache / f"ios-{track.tag}.zip"
    if dest.is_file():
        return dest
    cache.mkdir(parents=True, exist_ok=True)
    name, url = templates_name(track), templates_url(track)
    tpz = cache / name
    if not tpz.is_file() or sha512(tpz) != track.templates_sha512:
        print(f"downloading {url}", flush=True)
        urllib.request.urlretrieve(url, tpz)
        got = sha512(tpz)
        if got != track.templates_sha512:
            tpz.unlink(missing_ok=True)
            fail(f"{name} sha512 {got} != {track.templates_sha512}")
    with zipfile.ZipFile(tpz) as archive:
        name = next((n for n in archive.namelist() if n.endswith("/ios.zip") or n == "ios.zip"), None)
        if name is None:
            fail(f"{templates_name(track)} has no ios.zip")
        dest.write_bytes(archive.read(name))
    return dest


def repack_ios(official: Path, library: Path, dest: Path) -> None:
    data = library.read_bytes()
    replaced = False
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(".zip.partial")
    with zipfile.ZipFile(official) as src, zipfile.ZipFile(tmp, "w") as out:
        for info in src.infolist():
            payload = src.read(info.filename)
            if info.filename.endswith(IOS_LIB_SUFFIX):
                payload = data
                replaced = True
            out.writestr(info, payload)
    if not replaced:
        tmp.unlink(missing_ok=True)
        fail(f"{official} has no member ending in {IOS_LIB_SUFFIX}")
    tmp.replace(dest)


def build_ios(src: Path, out: Path, jobs: int, optimize: str, official_zip: Path | None,
              track: Track | None = None) -> None:
    track = track or current_track()
    profile = ios_profile(out / "godot_build_profile.ios.json", track)
    flags = [*release_flags("ios", "arm64", optimize), "simulator=no"]
    scons_release(src, jobs, flags, profile, platform="ios", track=track)
    library = one_product(
        src,
        lambda name: "template_release" in name and name.endswith(".a") and "simulator" not in name and "ios" in name,
    )
    official = official_zip if official_zip is not None else official_ios_zip(src.parent, track)
    dest = out / IOS_ZIP
    repack_ios(official, library, dest)
    stripped = out / IOS_STRIPPED
    if stripped.resolve() != dest.resolve():
        shutil.copy2(dest, stripped)
    (out / IOS_KIND).write_text("local\n", encoding="utf-8")
    print(f"{dest}  {dest.stat().st_size} bytes  sha256 {sha256(dest)}")
    print(f"static library {library.name}  {library.stat().st_size} bytes")
    print("local stripped template, not pinned. prepare-ios uses it until "
          "ios.sha256 is set. With no local zip, release exports use the official template.")


def show(path: Path) -> str:
    try:
        return str(path.relative_to(ROOT))
    except ValueError:
        return str(path)


def ios_pinned_sha(lock: dict) -> str | None:
    """The lock's ios.sha256, or None when iOS is unpinned. A bad value fails."""
    sha = (lock.get("ios") or {}).get("sha256")
    if sha is None or sha == "":
        return None
    if not isinstance(sha, str) or re.fullmatch(r"[0-9a-f]{64}", sha) is None:
        fail(
            "tools/godot_templates.lock.json ios.sha256 must be a sha256 hex "
            f"string or null, not {sha!r}"
        )
    return sha


def ios_release(lock: dict) -> str | None:
    """The release the pinned ios.zip is on. Locks written before the iOS
    note had a `release` kept it on the Android release."""
    return (lock.get("ios") or {}).get("release") or lock.get("release")


def read_ios_kind(out: Path) -> str | None:
    path = out / IOS_KIND
    if not path.is_file():
        return None
    text = path.read_text(encoding="utf-8").strip()
    return text.split()[0] if text else None


def write_ios_kind(out: Path, kind: str) -> None:
    (out / IOS_KIND).write_text(kind + "\n", encoding="utf-8")


def assert_zip(path: Path) -> None:
    with path.open("rb") as handle:
        sig = handle.read(2)
    if sig != b"PK":
        fail(f"{show(path)} is not a zip file")


def installed_ios_template() -> Path | None:
    path = official_templates() / IOS_ZIP
    return path if path.is_file() else None


def stock_ios_zip(dry_run: bool) -> tuple[Path | None, bool]:
    """The official ios.zip, and whether a real run still has to download it.

    The second value is true only for a dry run whose editor templates are
    not installed. A real run downloads the sha512-pinned export templates
    instead of reporting that.
    """
    installed = installed_ios_template()
    if installed is not None:
        return installed, False
    if dry_run:
        return None, True
    cached = official_ios_zip(Path.home() / ".cache" / "salt-line" / f"godot-{GODOT_TAG}")
    return cached, False


def fetch_pinned_ios(lock: dict, dest: Path) -> bool:
    """Download the lock's ios.zip into dest. False when the release has none."""
    release = ios_release(lock)
    want = ios_pinned_sha(lock)
    if not release or not want:
        return False
    if shutil.which("gh") is None:
        print("gh is not installed; not downloading pinned ios.zip", file=sys.stderr)
        return False
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        cmd = [
            "gh", "release", "download", str(release), "--repo", REPO,
            "--dir", tmp, "--pattern", IOS_ZIP,
        ]
        print("+ " + " ".join(cmd), flush=True)
        if subprocess.run(cmd, check=False).returncode != 0:
            return False
        got = Path(tmp) / IOS_ZIP
        if not got.is_file():
            return False
        digest = sha256(got)
        if digest != want:
            print(f"downloaded ios.zip sha256 {digest}, the lock says {want}", file=sys.stderr)
            return False
        if dest.exists():
            dest.unlink()
        shutil.move(str(got), dest)
    return True


def _matches_pin(path: Path, want: str) -> bool:
    return path.is_file() and sha256(path) == want


def prepare_ios(
    out: Path,
    *,
    require: bool = False,
    dry_run: bool = False,
    lock: dict | None = None,
    fetch: Callable[[dict, Path], bool] | None = None,
    stock: Callable[[bool], tuple[Path | None, bool]] | None = None,
) -> str:
    """Make out/ios.zip a template the iOS release export can open.

    Returns ``pinned``, ``local``, or ``official``. A pinned sha256 wins
    when a local file or the lock's release matches. Otherwise a zip from
    ``just ios-template`` is kept. With neither, the official Godot ios.zip
    is copied in and a warning is printed. ``require`` makes that fallback
    an error. ``dry_run`` prints the choice and writes nothing.
    ``STRIPPED_ENGINE=off`` forces the official template.
    """
    if lock is None:
        lock = read_lock()
    if fetch is None:
        fetch = fetch_pinned_ios
    if stock is None:
        stock = stock_ios_zip
    want = ios_pinned_sha(lock)
    off = os.environ.get("STRIPPED_ENGINE") == "off"
    dest = out / IOS_ZIP
    stripped = out / IOS_STRIPPED
    kind = read_ios_kind(out)

    def unpinned_local(path: Path) -> bool:
        if off or want or not path.is_file():
            return False
        if path == stripped:
            return True
        return path == dest and kind in (None, "local")

    chosen: Path | None = None
    chosen_kind = ""
    if not off and want:
        for candidate in (stripped, dest):
            if _matches_pin(candidate, want):
                chosen = candidate
                chosen_kind = "pinned"
                break
        if chosen is None and not dry_run and fetch(lock, stripped) and _matches_pin(stripped, want):
            chosen = stripped
            chosen_kind = "pinned"
    if chosen is None and unpinned_local(stripped):
        chosen = stripped
        chosen_kind = "local"
    elif chosen is None and unpinned_local(dest):
        chosen = dest
        chosen_kind = "local"

    if chosen is not None:
        label = "pinned stripped" if chosen_kind == "pinned" else "local stripped (not pinned)"
        print(
            f"{show(dest)}: {label} iOS template, sha256 {sha256(chosen)}"
            + (" (dry run)" if dry_run else "")
        )
        if not dry_run:
            out.mkdir(parents=True, exist_ok=True)
            if chosen.resolve() != dest.resolve():
                shutil.copyfile(chosen, dest)
            write_ios_kind(out, chosen_kind)
        return chosen_kind

    if want and not off and dry_run:
        if require:
            fail(
                f"no local ios.zip matches pinned sha256 {want}. "
                "--require does not fall back to the official template, and a "
                "dry run does not download the release"
            )
        print(
            f"dry run: no local ios.zip matches pinned sha256 {want}. "
            f"Export will download release {ios_release(lock)} "
            f"(pattern {IOS_ZIP}) "
            "and, if that file is missing or does not match, use the official "
            f"Godot {GODOT_VERSION} iOS template."
        )
        stock_path, will_download = stock(True)
        if stock_path is None and not will_download:
            fail(
                "the official iOS template is not installed at "
                f"{official_templates() / IOS_ZIP} and could not be downloaded"
            )
        if stock_path is None:
            print(
                f"dry run: official template is not installed at "
                f"{official_templates() / IOS_ZIP}; the fallback would download {TEMPLATES_NAME}"
            )
        else:
            print(f"dry run: official fallback is {show(stock_path)}")
        return "official"

    if off:
        reason = "STRIPPED_ENGINE=off"
    elif want:
        reason = (
            f"pinned ios.zip sha256 {want} is not local and release "
            f"{ios_release(lock)} has no matching file"
        )
    else:
        reason = (
            "ios.zip is not pinned (tools/godot_templates.lock.json "
            "ios.sha256 is null) and there is no local zip from `just ios-template`"
        )
    if require:
        fail(f"{reason}. Refusing to fall back to the official iOS template")

    stock_path, will_download = stock(dry_run)
    if stock_path is None and will_download:
        where = official_templates() / IOS_ZIP
        warn(
            f"{reason}. The iOS release export will download the official Godot "
            f"{GODOT_VERSION} template ({TEMPLATES_NAME}; sha512 pinned) because "
            f"{where} is not installed."
        )
        print(f"dry run: would install the official ios.zip to {show(dest)}")
        return "official"
    if stock_path is None:
        fail(
            f"{reason}. The official iOS template is not installed at "
            f"{official_templates() / IOS_ZIP} and could not be downloaded."
        )
    warn(
        f"{reason}. The iOS release export will use the official Godot "
        f"{GODOT_VERSION} template ({show(stock_path)}), not Salt Line's stripped "
        "engine. Build the stripped one with `just ios-template` on a Mac, "
        "or pin the zip from the godot-templates-ios workflow."
    )
    print(f"{show(dest)}: official iOS template" + (" (dry run)" if dry_run else ""))
    if dry_run:
        return "official"
    out.mkdir(parents=True, exist_ok=True)
    # An official copy is the fallback itself. Anything else at the preset
    # path is a build-ios product (kind `local`, or an older zip with no
    # kind file) and should survive being replaced.
    if dest.is_file() and kind != "official" and not stripped.is_file():
        shutil.copyfile(dest, stripped)
        print(f"kept the local stripped zip at {show(stripped)}")
    assert_zip(stock_path)
    if not dest.is_file() or sha256(dest) != sha256(stock_path):
        shutil.copyfile(stock_path, dest)
    write_ios_kind(out, "official")
    return "official"


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    k = sub.add_parser("key")
    k.add_argument("--track", choices=("current", "next"), default="current")
    pl = sub.add_parser("plan")
    pl.add_argument("kind", choices=("android", "ios"))
    pl.add_argument("--all", action="store_true")
    pl.add_argument("--rebuild-next", action="store_true")
    pl.add_argument("--github-output", type=Path)
    nr = sub.add_parser("needs-repin")
    nr.add_argument("--github-output", type=Path)
    a = sub.add_parser("prepare-android")
    a.add_argument("--debug", action="store_true")
    b = sub.add_parser("build")
    b.add_argument("platform", choices=sorted(PLATFORM_FLAGS))
    b.add_argument("--arch")
    b.add_argument("--track", choices=("current", "next"), default="current")
    b.add_argument("--src", type=Path, help="default ~/.cache/salt-line/godot-<tag>")
    b.add_argument("--out", type=Path, default=DEFAULT_OUT)
    b.add_argument("-j", "--jobs", type=int, default=os.cpu_count() or 4)
    ios_build = sub.add_parser("build-ios")
    ios_build.add_argument("--track", choices=("current", "next"), default="current")
    ios_build.add_argument("--src", type=Path, help="default ~/.cache/salt-line/godot-<tag>")
    ios_build.add_argument("--out", type=Path, default=DEFAULT_OUT)
    ios_build.add_argument("-j", "--jobs", type=int, default=os.cpu_count() or 4)
    ios_build.add_argument("--optimize", choices=("size", "size_extra"), default="size_extra")
    ios_build.add_argument("--official-zip", type=Path)
    ios_prep = sub.add_parser("prepare-ios")
    ios_prep.add_argument("--out", type=Path, default=DEFAULT_OUT)
    ios_prep.add_argument("--require", action="store_true")
    ios_prep.add_argument("--dry-run", action="store_true")
    f = sub.add_parser("fetch")
    f.add_argument("--out", type=Path, default=DEFAULT_OUT)
    f.add_argument("--require", action="store_true")
    p = sub.add_parser("package-android")
    p.add_argument("engine", type=Path)
    p.add_argument("--official", type=Path, default=None)
    p.add_argument("--out", type=Path, default=DEFAULT_OUT / "android_release.apk")
    v = sub.add_parser("verify-android")
    v.add_argument("apk", type=Path)
    v.add_argument("--engine", type=Path, required=True)
    u = sub.add_parser("use")
    u.add_argument("preset")
    u.add_argument("template")
    lk = sub.add_parser("lock")
    lk_src = lk.add_mutually_exclusive_group()
    lk_src.add_argument("--dir", type=Path, default=DEFAULT_OUT)
    lk_src.add_argument("--release", action="store_true")
    lk.add_argument("--no-ios", action="store_true",
                    help="with --release: let a Godot move leave ios.sha256 null when the release has no ios.zip")
    args = ap.parse_args()

    def source(track: Track) -> Path:
        return (args.src or Path.home() / ".cache" / "salt-line" / f"godot-{track.tag}").resolve()

    if args.cmd == "key":
        print(key(track_named(args.track)))
    elif args.cmd == "plan":
        write_plan(plan(args.kind, args.all, args.rebuild_next), args.github_output,
                   repin=args.kind == "android" and needs_repin())
    elif args.cmd == "needs-repin":
        need = needs_repin()
        print("the current key is published and the lock is behind it" if need else "nothing to re-pin")
        if args.github_output:
            with args.github_output.open("a", encoding="utf-8") as out:
                out.write(f"repin={'true' if need else 'false'}\n")
    elif args.cmd == "prepare-android":
        prepare_android(args.debug)
    elif args.cmd == "build":
        track = track_named(args.track)
        build(args.platform, args.arch, source(track), args.out.resolve(), args.jobs, track)
    elif args.cmd == "build-ios":
        track = track_named(args.track)
        official = args.official_zip.resolve() if args.official_zip else None
        build_ios(source(track), args.out.resolve(), args.jobs, args.optimize, official, track)
    elif args.cmd == "prepare-ios":
        prepare_ios(args.out.resolve(), require=args.require, dry_run=args.dry_run)
    elif args.cmd == "fetch":
        fetch(args.out.resolve(), args.require)
    elif args.cmd == "package-android":
        package_android(args.engine, args.official or official_templates() / "android_release.apk", args.out)
    elif args.cmd == "verify-android":
        verify_android(args.apk, args.engine)
    elif args.cmd == "use":
        if not os.path.isabs(args.template):
            fail("the template path must be absolute: Godot resolves it from its own working directory")
        set_preset_template(args.preset, args.template)
    elif args.cmd == "lock":
        if args.release:
            lock_from_release(no_ios=args.no_ios)
        elif args.no_ios:
            fail("--no-ios only applies to lock --release")
        else:
            write_lock(args.dir.resolve())


if __name__ == "__main__":
    main()
