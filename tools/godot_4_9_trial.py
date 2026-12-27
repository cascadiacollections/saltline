#!/usr/bin/env python3
"""Opt-in Godot 4.9-dev1 trial. The 4.8 pin is unchanged.

    godot_4_9_trial.py guard-stable
        Fail if this checkout no longer ships 4.8, or if the trial lock
        disagrees with the 4.8 compare pin.

    godot_4_9_trial.py provenance [--version TAG]
        Download each release's SHA512-SUMS.txt and require the lock's
        editor and template digests to match the published file.

    godot_4_9_trial.py run [--version TAG]
        Provenance, then install the official Linux editors and export
        templates, run cargo test, import and export Salt Line on 4.8-stable
        and the trial version, and write build/godot-4.9-trial/report.md.
        Linux only. Does not rebuild stripped templates.

    godot_4_9_trial.py check-patches SRC
        Report whether the three patches in tools/godot_patches apply to
        the Godot tree at SRC. Does not modify the patches or the tree.
"""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import zipfile
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Generator

import godot_template

ROOT = godot_template.ROOT
LOCK_PATH = ROOT / "tools" / "godot_4_9_trial.lock.json"
REPORT_DIR = ROOT / "build" / "godot-4.9-trial"
HOST_RELEASE = ROOT / "target" / "release" / "libsalt_line_godot.so"
HOST_DEBUG = ROOT / "target" / "debug" / "libsalt_line_godot.so"
PATCH_ROOT = ROOT / "tools" / "godot_patches"
SUMS_NAME = "SHA512-SUMS.txt"
DEFAULT_TRIAL = "4.9-dev1"
VERSION_RE = re.compile(
    r"^(?P<version>\d+\.\d+(?:\.\d+)?\.(?:stable|beta\d*|rc\d*|dev\d*))\."
    r"(?P<build>official|custom_build)\.(?P<hash>[0-9a-f]{9})\s*$"
)
INTERESTING = re.compile(
    r"SCRIPT ERROR|Parse Error|GDExtension|Failed to load|does not exist|is deprecated|ERROR:",
    re.IGNORECASE,
)
PATCHES = (
    PATCH_ROOT / "0001-gles3-update-2d-textures-in-place.patch",
    PATCH_ROOT / "ios" / "0001-ios-gles-context-for-any-opengl3-driver.patch",
    PATCH_ROOT / "ios" / "0002-ios-launch-arguments-per-device-model.patch",
)


class TrialError(Exception):
    """A trial check failed. The stable pin is left alone."""


def load_lock() -> dict[str, Any]:
    return json.loads(LOCK_PATH.read_text(encoding="utf-8"))


LOCK = load_lock()


def trial() -> dict[str, Any]:
    return LOCK["trial"]


def compare() -> dict[str, Any]:
    return LOCK["compare"]


def specs() -> list[dict[str, Any]]:
    return [compare(), trial()]


def sha256(path: Path) -> str:
    return godot_template.sha256(path)


def sha512(path: Path) -> str:
    digest = hashlib.sha512()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def cache_dir() -> Path:
    override = os.environ.get("GODOT_TRIAL_CACHE", "").strip()
    if override:
        return Path(override)
    return Path.home() / ".cache" / "salt-line" / "godot-4.9-trial"


def requested_version(version: str | None = None) -> str:
    raw = (version or os.environ.get("GODOT_TRIAL_VERSION") or DEFAULT_TRIAL).strip()
    if raw != trial()["godot"]:
        raise TrialError(
            f"godot_version {raw!r} is not the trial lock ({trial()['godot']}). "
            "This lane pins one godot-builds release."
        )
    return raw


def guard_stable() -> None:
    """The shipping pin is still 4.8, and the trial compare pin matches it."""
    if godot_template.GODOT_VERSION != "4.8" or godot_template.GODOT_TAG != "4.8-stable":
        raise TrialError(
            f"tools/godot_template.py pins {godot_template.GODOT_TAG}, not 4.8-stable"
        )
    if godot_template.GODOT_COMMIT != compare()["commit"]:
        raise TrialError("tools/godot_template.py commit does not match the trial's 4.8 compare pin")
    stable_lock = json.loads(godot_template.LOCK.read_text(encoding="utf-8"))
    if stable_lock.get("godot") != "4.8-stable" or stable_lock.get("commit") != compare()["commit"]:
        raise TrialError("tools/godot_templates.lock.json is no longer the 4.8 pin")
    if stable_lock.get("key") != godot_template.key():
        raise TrialError(
            "tools/godot_templates.lock.json key does not match the current 4.8 inputs; "
            "the trial must not move that key"
        )
    for relative in (
        ".github/workflows/ci.yml",
        ".github/workflows/engine-validation.yml",
        ".github/workflows/testflight.yml",
    ):
        text = (ROOT / relative).read_text(encoding="utf-8")
        if not re.search(r'(?m)^  GODOT_VERSION: "4\.8"$', text):
            raise TrialError(f"{relative} no longer sets GODOT_VERSION: \"4.8\"")
    features = (ROOT / "project.godot").read_text(encoding="utf-8")
    if '"4.8"' not in features:
        raise TrialError("project.godot config/features no longer names 4.8")
    cargo = (ROOT / "crates" / "salt-line-godot" / "Cargo.toml").read_text(encoding="utf-8")
    if 'features = ["api-4-7"' not in cargo:
        raise TrialError("salt-line-godot no longer pins api-4-7")
    if trial()["godot"] != DEFAULT_TRIAL:
        raise TrialError(f"trial lock is {trial()['godot']}, expected {DEFAULT_TRIAL}")
    if trial()["commit"] != "1d0a6fe97e8e19781f4915dafa6f745f795ce73e":
        raise TrialError("trial lock commit is not 4.9-dev1 (1d0a6fe97)")


def parse_sums(text: str) -> dict[str, str]:
    found: dict[str, str] = {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        digest, name = line.split(None, 1)
        found[name.lstrip("*").strip()] = digest
    return found


def provenance_errors(published: dict[str, str], artifacts: dict[str, Any]) -> list[str]:
    errors = []
    for artifact in artifacts.values():
        name = artifact["name"]
        if name not in published:
            errors.append(f"SHA512-SUMS.txt has no {name}")
        elif published[name] != artifact["sha512"]:
            errors.append(f"{name} lock sha512 does not match the published SHA512-SUMS.txt")
    return errors


def fetch_text(url: str) -> str:
    return subprocess.check_output(["curl", "-fsSL", "--retry", "3", url], text=True)


def check_provenance() -> dict[str, Any]:
    """Lock digests match the godot-builds SHA512-SUMS.txt for both versions."""
    checked = {}
    for spec in specs():
        url = spec["builds_release"].rstrip("/") + "/" + SUMS_NAME
        published = parse_sums(fetch_text(url))
        errors = provenance_errors(published, spec["artifacts"])
        if errors:
            raise TrialError(f"{spec['godot']}: " + "; ".join(errors))
        checked[spec["id"]] = {"sums": url, "artifacts": list(spec["artifacts"])}
        print(f"provenance ok: {spec['godot']} ({url})")
    return checked


def editor_version_error(text: str, spec: dict[str, Any]) -> str | None:
    match = VERSION_RE.match(text.strip().splitlines()[-1] if text.strip() else "")
    if not match:
        return f"unrecognized Godot version {text.strip()!r}"
    if match.group("version") != spec["editor_version"]:
        return f"editor is {match.group('version')}, lock says {spec['editor_version']}"
    if match.group("hash") != spec["commit_prefix"]:
        return f"editor commit {match.group('hash')} is not {spec['commit_prefix']} ({spec['commit']})"
    return None


def download(url: str, dest: Path, digest: str) -> None:
    if dest.is_file() and sha512(dest) == digest:
        print(f"cached {dest.name}")
        return
    dest.parent.mkdir(parents=True, exist_ok=True)
    partial = dest.with_name(dest.name + ".partial")
    print(f"download {url}")
    subprocess.run(["curl", "-fL", "--retry", "3", "-o", str(partial), url], check=True)
    got = sha512(partial)
    if got != digest:
        partial.unlink(missing_ok=True)
        raise TrialError(f"{dest.name} sha512 {got} does not match the trial lock")
    partial.replace(dest)


def artifact_path(cache: Path, spec: dict[str, Any], kind: str) -> Path:
    artifact = spec["artifacts"][kind]
    path = cache / artifact["name"]
    url = spec["builds_release"].rstrip("/") + "/" + artifact["name"]
    download(url, path, artifact["sha512"])
    return path


def godot_data_dir() -> Path:
    if sys.platform == "darwin":
        return Path.home() / "Library" / "Application Support" / "Godot"
    if sys.platform == "win32":
        return Path(os.environ["APPDATA"]) / "Godot"
    return Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local" / "share")) / "godot"


def templates_root() -> Path:
    return godot_data_dir() / "export_templates"


def templates_ready(dest: Path, version: str) -> bool:
    return (
        (dest / "version.txt").is_file()
        and (dest / "version.txt").read_text(encoding="utf-8").strip() == version
        and (dest / "linux_release.x86_64").is_file()
    )


def install_templates(tpz: Path, spec: dict[str, Any]) -> Path:
    version = spec["editor_version"]
    dest = templates_root() / version
    if not templates_ready(dest, version):
        if dest.exists():
            shutil.rmtree(dest)
        dest.mkdir(parents=True)
        print(f"install templates -> {dest}")
        with zipfile.ZipFile(tpz) as archive:
            raw = archive.read("templates/version.txt").decode().strip()
            if raw != version:
                raise TrialError(f"{tpz.name} version.txt is {raw!r}, lock says {version}")
            root = dest.resolve()
            for info in archive.infolist():
                name = info.filename
                if not name.startswith("templates/") or name.endswith("/"):
                    continue
                relative = name[len("templates/") :]
                out = (dest / relative).resolve()
                if not out.is_relative_to(root):
                    raise TrialError(f"template archive has an unsafe path {name}")
                out.parent.mkdir(parents=True, exist_ok=True)
                with archive.open(info) as src, out.open("wb") as dst:
                    shutil.copyfileobj(src, dst)
                mode = info.external_attr >> 16
                if mode & 0o111:
                    out.chmod(out.stat().st_mode | 0o755)
    binary = dest / "linux_release.x86_64"
    binary.chmod(binary.stat().st_mode | 0o755)
    text = subprocess.run(
        [str(binary), "--version"], check=True, capture_output=True, text=True, timeout=60
    ).stdout
    error = editor_version_error(text, spec)
    if error:
        raise TrialError(f"{version} template binary: {error}")
    print(f"template {version}: {text.strip()}")
    return dest


def install_editor(archive: Path, spec: dict[str, Any], cache: Path) -> tuple[Path, str]:
    name = spec["artifacts"]["editor_linux_x86_64"]["name"]
    binary_name = name[: -len(".zip")] if name.endswith(".zip") else name
    dest = cache / binary_name
    if not dest.is_file():
        with zipfile.ZipFile(archive) as zipped:
            zipped.extract(binary_name, cache)
        dest.chmod(0o755)
    completed = subprocess.run(
        [str(dest), "--version"], check=True, capture_output=True, text=True, timeout=60
    )
    text = completed.stdout.strip()
    error = editor_version_error(text, spec)
    if error:
        raise TrialError(error)
    print(f"editor {text}")
    return dest, text


def install_spec(spec: dict[str, Any], cache: Path) -> dict[str, Any]:
    editor_zip = artifact_path(cache, spec, "editor_linux_x86_64")
    templates_zip = artifact_path(cache, spec, "export_templates")
    editor, version_text = install_editor(editor_zip, spec, cache)
    templates = install_templates(templates_zip, spec)
    return {
        "editor": editor,
        "templates": templates,
        "version_text": version_text,
        "template_version_text": (templates / "version.txt").read_text(encoding="utf-8").strip(),
    }


@contextmanager
def self_contained_editor(editor: Path) -> Generator[Path, None, None]:
    """A throwaway editor so the trial does not write the developer's settings.

    Export templates stay in the shared Godot data dir; this links them in,
    because a self-contained editor looks beside its own binary.
    """
    build = ROOT / "build"
    build.mkdir(exist_ok=True)
    (build / ".gdignore").touch()
    temporary = tempfile.TemporaryDirectory(prefix="godot-trial-editor-", dir=build)
    try:
        stage = Path(temporary.name)
        dest = stage / editor.name
        shutil.copy2(editor, dest)
        dest.chmod(0o755)
        (stage / "_sc_").touch()
        data = stage / "editor_data"
        data.mkdir()
        (data / "export_templates").symlink_to(templates_root(), target_is_directory=True)
        yield dest
    finally:
        temporary.cleanup()


def require_host_extension() -> None:
    if not HOST_RELEASE.is_file():
        raise TrialError(
            "missing target/release/libsalt_line_godot.so "
            "(cargo build --release -p salt-line-godot)"
        )
    HOST_DEBUG.parent.mkdir(parents=True, exist_ok=True)
    if not HOST_DEBUG.is_file():
        shutil.copy2(HOST_RELEASE, HOST_DEBUG)


def run_godot(editor: Path, args: list[str], spec: dict[str, Any], env: dict[str, str]) -> None:
    run_env = dict(env)
    run_env["GODOT_BIN"] = str(editor)
    run_env["GODOT_TEMPLATE_VERSION"] = spec["editor_version"]
    subprocess.run(["bash", "tools/godot_headless.sh", *args], cwd=ROOT, env=run_env, check=True)


def interesting_lines(text: str) -> list[str]:
    found: list[str] = []
    for raw in text.splitlines():
        line = raw.strip()
        if line and INTERESTING.search(line) and line not in found:
            found.append(line)
    return found[:80]


def only_in_trial(trial_lines: list[str], stable_lines: list[str]) -> list[str]:
    stable = set(stable_lines)
    return [line for line in trial_lines if line not in stable]


def inspect_package(path: Path) -> dict[str, Any]:
    if not path.is_file():
        raise TrialError(f"missing package {path}")
    info: dict[str, Any] = {
        "path": str(path.relative_to(ROOT)) if path.is_relative_to(ROOT) else str(path),
        "bytes": path.stat().st_size,
        "kind": "file",
        "sha256": sha256(path),
    }
    libraries = []
    for sibling in sorted(path.parent.glob("*salt_line_godot*")):
        if sibling.is_file():
            libraries.append({"name": sibling.name, "bytes": sibling.stat().st_size, "sha256": sha256(sibling)})
    info["libraries"] = libraries
    return info


def find_library(package: dict[str, Any], suffix: str) -> dict[str, Any] | None:
    for library in package.get("libraries") or []:
        if library["name"].endswith(suffix):
            return library
    return None


def smoke_launch(exe: Path, png: Path) -> dict[str, Any]:
    if png.exists():
        png.unlink()
    log_path = png.with_suffix(".log")
    with log_path.open("w", encoding="utf-8") as handle:
        process = subprocess.Popen(
            [str(exe), "--headless", "--", "--salt-seed", "20260907", "--salt-screen", "12",
             "--salt-shot", str(png.resolve()), "--salt-shot-at", "0.5"],
            cwd=ROOT, stdout=handle, stderr=subprocess.STDOUT, start_new_session=True,
        )
        for _ in range(90):
            if png.is_file() and png.stat().st_size > 8:
                break
            if process.poll() is not None:
                break
            try:
                process.wait(timeout=1)
            except subprocess.TimeoutExpired:
                continue
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass  # the process group already exited before SIGTERM
    try:
        process.wait(timeout=3)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass  # the process group already exited before SIGKILL
        process.wait(timeout=3)
    ok = png.is_file() and png.read_bytes()[:4] == b"\x89PNG"
    tail = log_path.read_text(encoding="utf-8", errors="replace")[-2000:] if log_path.is_file() else ""
    if not ok:
        raise TrialError(f"{exe.name} did not render a PNG. Last log:\n{tail}")
    return {"png_bytes": png.stat().st_size, "log_tail": tail[-500:]}


def run_cargo_tests() -> dict[str, Any]:
    completed = subprocess.run(
        ["cargo", "test", "--locked", "--workspace"],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    log = (completed.stdout or "") + (completed.stderr or "")
    REPORT_DIR.mkdir(parents=True, exist_ok=True)
    (REPORT_DIR / "cargo-test.log").write_text(log, encoding="utf-8")
    if completed.returncode != 0:
        raise TrialError(f"cargo test --locked --workspace failed ({completed.returncode})")
    print("cargo test --locked --workspace: ok")
    return {"ok": True, "returncode": 0}


def export_one(spec: dict[str, Any], installed: dict[str, Any], out: Path) -> dict[str, Any]:
    godot_dir = ROOT / ".godot"
    if godot_dir.exists():
        shutil.rmtree(godot_dir)
    out.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    with self_contained_editor(installed["editor"]) as editor:
        run_godot(editor, ["--frame-delay", "800", "--import"], spec, env)
        log_path = godot_dir / "import.log"
        import_text = log_path.read_text(encoding="utf-8", errors="replace") if log_path.is_file() else ""
        (out / "import.log").write_text(import_text, encoding="utf-8")
        loaded = "GDExtension" in import_text or "salt_line" in import_text.lower()
        if "Failed to load" in import_text or "Can't open GDExtension" in import_text:
            raise TrialError(f"{spec['godot']} failed to load the GDExtension")
        linux = out / "SaltLine.x86_64"
        run_godot(editor, ["--export-release", "Linux", str(linux)], spec, env)
        if not linux.is_file():
            raise TrialError(f"{spec['godot']} Linux export produced no binary")
        linux.chmod(linux.stat().st_mode | 0o755)
        smoked = smoke_launch(linux, out / "smoke.png")
    templates = installed["templates"]
    return {
        "id": spec["id"],
        "editor_version": installed["version_text"],
        "template_version": installed["template_version_text"],
        "commit": spec["commit"],
        "import_lines": interesting_lines(import_text),
        "gdextension_mentioned": loaded,
        "linux": inspect_package(linux),
        "smoke": smoked,
        "template_linux_x86_64_bytes": (templates / "linux_release.x86_64").stat().st_size,
        "templates": "official",
    }


def delta(left: int | None, right: int | None) -> str:
    if left is None or right is None:
        return "—"
    sign = "+" if right - left > 0 else ""
    return f"{sign}{right - left:,} B"


def size_rows(stable: dict[str, Any], preview: dict[str, Any]) -> list[tuple[str, str, str, str]]:
    def linux_bytes(result: dict[str, Any]) -> int | None:
        linux = result.get("linux") or {}
        return linux.get("bytes")

    rows_src = [
        ("Linux export (engine + pck)", linux_bytes(stable), linux_bytes(preview)),
        ("libsalt_line_godot.so beside the Linux export",
         (find_library(stable.get("linux") or {}, "libsalt_line_godot.so") or {}).get("bytes"),
         (find_library(preview.get("linux") or {}, "libsalt_line_godot.so") or {}).get("bytes")),
        ("Official linux_release.x86_64 template",
         stable.get("template_linux_x86_64_bytes"), preview.get("template_linux_x86_64_bytes")),
    ]
    rendered = []
    for label, left, right in rows_src:
        left_text = f"{left:,} B" if isinstance(left, int) else "—"
        right_text = f"{right:,} B" if isinstance(right, int) else "—"
        rendered.append((label, left_text, right_text, delta(left if isinstance(left, int) else None,
                                                             right if isinstance(right, int) else None)))
    return rendered


def patch_apply_status(src: Path) -> list[dict[str, Any]]:
    results = []
    for patch in PATCHES:
        completed = subprocess.run(
            ["git", "apply", "--check", "--verbose", str(patch)],
            cwd=src,
            capture_output=True,
            text=True,
        )
        relative = str(patch.relative_to(ROOT))
        results.append({
            "patch": relative,
            "applies": completed.returncode == 0,
            "detail": (completed.stderr or completed.stdout).strip(),
        })
    return results


def check_patches(src: Path) -> list[dict[str, Any]]:
    if not (src / ".git").exists() and not (src / "version.py").is_file():
        raise TrialError(f"{src} is not a Godot source tree")
    results = patch_apply_status(src)
    for item in results:
        state = "applies" if item["applies"] else "does not apply"
        print(f"{item['patch']}: {state}")
        if item["detail"]:
            print(item["detail"])
    return results


def render_markdown(report: dict[str, Any]) -> str:
    stable = report["exports"].get(compare()["id"], {})
    preview = report["exports"].get(trial()["id"], {})
    lines = [
        "# Godot 4.9-dev1 trial",
        "",
        "Official Linux editor and export templates. 4.8 stays the shipping pin. Not a release build.",
        "",
        f"- 4.8-stable editor: `{stable.get('editor_version', 'not run')}`",
        f"- 4.9-dev1 editor: `{preview.get('editor_version', 'not run')}`",
        f"- Shipping 4.8 template lock key: `{report.get('stable_lock_key', '')}`",
        f"- cargo test: `{'ok' if (report.get('cargo_test') or {}).get('ok') else 'not run'}`",
        "",
        "| | 4.8-stable official | 4.9-dev1 official | delta |",
        "| --- | ---: | ---: | ---: |",
    ]
    if stable and preview and "linux" in stable and "linux" in preview:
        for label, left, right, change in size_rows(stable, preview):
            lines.append(f"| {label} | {left} | {right} | {change} |")
    else:
        lines.append("| (export incomplete) | | | |")
    lines.append("")
    introduced = report.get("warnings_only_on_4_9") or []
    lines.append("## Lines only in the 4.9-dev1 import log")
    lines.append("")
    if introduced:
        lines.extend(f"- `{line}`" for line in introduced)
    else:
        lines.append("None of the filtered import lines (script errors, GDExtension failures, "
                     "deprecations) were unique to 4.9-dev1.")
    lines.append("")
    patches = report.get("patches") or []
    if patches:
        lines.append("## Engine patches against this Godot tree")
        lines.append("")
        for item in patches:
            state = "applies cleanly" if item.get("applies") else "does not apply"
            lines.append(f"- `{item['patch']}`: {state}")
        lines.append("")
    for note in report.get("notes") or []:
        lines.append(f"- {note}")
    if report.get("error"):
        lines.extend(["", f"Stopped: {report['error']}"])
    lines.append("")
    return "\n".join(lines)


def write_report(report: dict[str, Any]) -> None:
    REPORT_DIR.mkdir(parents=True, exist_ok=True)
    (REPORT_DIR / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    text = render_markdown(report)
    (REPORT_DIR / "report.md").write_text(text, encoding="utf-8")
    print(text)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as handle:
            handle.write(text)


def dirty_tracked() -> set[str]:
    text = subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True)
    names = set()
    for line in text.splitlines():
        if line.startswith("??"):
            continue
        names.add(line[3:])
    return names


def untracked_paths() -> set[str]:
    text = subprocess.check_output(["git", "status", "--porcelain", "-uall"], cwd=ROOT, text=True)
    return {line[3:] for line in text.splitlines() if line.startswith("?? ")}


def restore_worktree(before_dirty: set[str], before_untracked: set[str]) -> list[str]:
    """Put back files Godot rewrote. Leave the trial's own untracked files."""
    notes = []
    new_dirty = sorted(dirty_tracked() - before_dirty)
    if new_dirty:
        diffs = []
        for relative in new_dirty:
            path = ROOT / relative
            if path.is_file():
                original = subprocess.check_output(["git", "show", f"HEAD:{relative}"], cwd=ROOT)
                current = path.read_bytes()
                if original != current:
                    diff = "".join(difflib.unified_diff(
                        original.decode("utf-8", "replace").splitlines(True),
                        current.decode("utf-8", "replace").splitlines(True),
                        fromfile=relative, tofile=relative,
                    ))
                    diffs.append(diff[:4000])
        subprocess.run(["git", "checkout", "--", *new_dirty], cwd=ROOT, check=True)
        notes.append("restored " + ", ".join(new_dirty))
        notes.extend(diffs)
    for relative in sorted(untracked_paths() - before_untracked):
        if relative.startswith("build/") or relative.startswith("target/"):
            continue
        path = ROOT / relative
        if path.is_file():
            path.unlink()
        elif path.is_dir():
            shutil.rmtree(path)
        notes.append(f"removed untracked {relative}")
    return notes


@contextmanager
def preserve_project() -> Generator[list[str], None, None]:
    """Restore files an editor run rewrites, including between the two versions."""
    before_dirty = dirty_tracked()
    before_untracked = untracked_paths()
    saved = {path: path.read_bytes() for path in (ROOT / "project.godot", ROOT / "export_presets.cfg")}
    notes: list[str] = []
    try:
        yield notes
    finally:
        for path, data in saved.items():
            if not path.is_file() or path.read_bytes() == data:
                continue
            diff = "".join(difflib.unified_diff(
                data.decode("utf-8", "replace").splitlines(True),
                path.read_text(encoding="utf-8", errors="replace").splitlines(True),
                fromfile=str(path.relative_to(ROOT)), tofile=str(path.relative_to(ROOT)),
            ))
            if diff:
                notes.append(diff[:4000])
            path.write_bytes(data)
        notes.extend(restore_worktree(before_dirty, before_untracked))


def cmd_run(version: str | None) -> None:
    requested_version(version)
    guard_stable()
    require_host_extension()
    check_provenance()
    cache = cache_dir()
    installed = {spec["id"]: install_spec(spec, cache) for spec in specs()}
    report: dict[str, Any] = {
        "stable_lock_key": json.loads(godot_template.LOCK.read_text(encoding="utf-8"))["key"],
        "exports": {},
        "worktree": [],
        "notes": [
            "Used official Linux templates. The stripped 4.8 engine "
            "pinned in tools/godot_templates.lock.json was not rebuilt or substituted.",
            "4.9-dev1 source tag is not published on godotengine/godot; official builds "
            f"are commit {trial()['commit']}.",
        ],
    }
    failure: str | None = None
    try:
        report["cargo_test"] = run_cargo_tests()
        for spec in specs():
            print(f"== export {spec['godot']}")
            with preserve_project() as notes:
                report["exports"][spec["id"]] = export_one(spec, installed[spec["id"]], REPORT_DIR / spec["id"])
            report["worktree"].extend(notes)
        stable = report["exports"][compare()["id"]]
        preview = report["exports"][trial()["id"]]
        report["warnings_only_on_4_9"] = only_in_trial(preview["import_lines"], stable["import_lines"])
        smoke_stable = (stable.get("smoke") or {}).get("png_bytes")
        smoke_preview = (preview.get("smoke") or {}).get("png_bytes")
        if smoke_stable and smoke_preview:
            report["notes"].append(
                f"Headless smoke PNG: 4.8-stable {smoke_stable} bytes, 4.9-dev1 {smoke_preview} bytes."
            )
    except (TrialError, subprocess.CalledProcessError, OSError) as exc:
        failure = str(exc)
        report["error"] = failure
    finally:
        write_report(report)
    if failure:
        raise TrialError(failure)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("guard-stable")
    provenance_parser = sub.add_parser("provenance")
    provenance_parser.add_argument("--version", default=None)
    run_parser = sub.add_parser("run")
    run_parser.add_argument("--version", default=None)
    patch_parser = sub.add_parser("check-patches")
    patch_parser.add_argument("src", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.cmd == "guard-stable":
            guard_stable()
            print("stable pin is 4.8; trial lock matches 4.9-dev1")
        elif args.cmd == "provenance":
            requested_version(args.version)
            check_provenance()
        elif args.cmd == "run":
            cmd_run(args.version)
        elif args.cmd == "check-patches":
            results = check_patches(args.src.resolve())
            if not all(item["applies"] for item in results):
                return 1
    except TrialError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
