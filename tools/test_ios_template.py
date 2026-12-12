"""iOS release template selection. These tests never compile Godot or talk to Apple."""
import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
import zipfile
from collections.abc import Callable
from pathlib import Path
from unittest import mock

import godot_template as gt

ROOT = Path(__file__).resolve().parent.parent


def tiny_zip(path: Path, payload: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr("payload.txt", payload)


class LockAndProfileTests(unittest.TestCase):
    def test_the_android_key_stays_put_when_ios_is_pinned(self):
        lock = json.loads((ROOT / "tools" / "godot_templates.lock.json").read_text(encoding="utf-8"))
        # An engine bump moves the key before the godot-templates workflow on
        # main publishes the new build; the follow-up lock change pins it
        # (docs/godot-templates.md, "Bumping Godot"). Until then the lock still
        # names the previous engine, and fetch falls back with a warning.
        if lock["godot"] == gt.GODOT_TAG:
            self.assertEqual(gt.key(), lock["key"])
        else:
            self.assertEqual(lock["godot"], "4.7.2-stable")
        self.assertEqual(lock["key"], "c381d799fc6864ef")
        self.assertEqual(
            lock["files"]["libgodot.android.template_release.arm64.so"],
            "45fc761468406b9243665a14866a8652657495288478fde6e04c3c80ceaba702",
        )
        self.assertEqual(lock["ios"]["archive"], "ios.zip")
        # Null between a lock change that clears the pin and the pin of the
        # rebuilt zip (docs/godot-templates.md), else a sha256.
        sha = lock["ios"]["sha256"]
        self.assertTrue(sha is None or (isinstance(sha, str) and len(sha) == 64), sha)
        # iOS build helpers must stay out of the Android key.
        for name in ("build_ios", "prepare_ios", "repack_ios", "ios_profile"):
            self.assertNotIn(getattr(gt, name), gt.RECIPE)

    def test_the_ios_preset_starts_compatibility_on_the_iphone_se(self):
        # ios/0002 reads godot_cmdline_models from Info.plist; the preset's
        # additional_plist_content must parse as plist keys of the root dict.
        import plistlib
        import re

        presets = (ROOT / "export_presets.cfg").read_text(encoding="utf-8")
        found = re.search(r'^application/additional_plist_content="(.*?)"$', presets, re.M | re.S)
        assert found is not None, "no additional_plist_content in the iOS preset"
        # One line: tools/godot_template.py reads the presets with configparser,
        # which rejects continuation lines that start with "<".
        self.assertNotIn("\n", found.group(1))
        doc = f'<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>{found.group(1)}</dict></plist>'
        models = plistlib.loads(doc.encode("utf-8"))["godot_cmdline_models"]
        compat = ["--rendering-method", "gl_compatibility"]
        self.assertEqual(models, {"iPhone12,8": compat, "iPhone14,6": compat})

    def test_ios_ships_compatibility_because_the_blit_shader_needs_glslang(self):
        # Mobile's boot splash compiles a GLSL blit through glslang. This
        # profile turns that module off, so the shader object is null and
        # command_bind_push_constants faults at offset 0x28.
        project = (ROOT / "project.godot").read_text(encoding="utf-8")
        self.assertIn('renderer/rendering_method.ios="gl_compatibility"', project)
        self.assertNotIn('renderer/rendering_method.ios="mobile"', project)
        committed = json.loads(gt.PROFILE.read_text(encoding="utf-8"))
        self.assertIs(committed["disabled_build_options"]["module_glslang_enabled"], False)

    def test_ios_profile_keeps_metal_and_the_rest_of_the_cuts(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = gt.ios_profile(Path(tmp) / "godot_build_profile.ios.json")
            profile = json.loads(path.read_text(encoding="utf-8"))
        committed = json.loads(gt.PROFILE.read_text(encoding="utf-8"))
        self.assertNotIn("metal", profile["disabled_build_options"])
        self.assertIn("metal", committed["disabled_build_options"])
        # 4.8 turns metal off whenever rendering_device is off (SConstruct).
        self.assertNotIn("rendering_device", profile["disabled_build_options"])
        self.assertIs(committed["disabled_build_options"]["rendering_device"], False)
        self.assertTrue(profile["disabled_build_options"]["disable_3d"])
        self.assertEqual(profile["disabled_build_options"]["vulkan"], False)
        flags = gt.release_flags("ios", "arm64", "size_extra")
        self.assertIn("platform=ios", flags)
        self.assertIn("debug_symbols=no", flags)
        self.assertNotIn("swappy=no", flags)

    def test_repack_replaces_only_the_device_library(self):
        device = "libgodot.ios.release.xcframework/ios-arm64/libgodot.a"
        simulator = "libgodot.ios.release.xcframework/ios-arm64_x86_64-simulator/libgodot.a"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            official = root / "official.zip"
            with zipfile.ZipFile(official, "w") as archive:
                archive.writestr(device, b"stock")
                archive.writestr(simulator, b"sim")
                archive.writestr("Info.plist", b"plist")
            library = root / "libgodot.a"
            library.write_bytes(b"stripped-engine")
            dest = root / "ios.zip"
            gt.repack_ios(official, library, dest)
            with zipfile.ZipFile(dest) as archive:
                self.assertEqual(archive.read(device), b"stripped-engine")
                self.assertEqual(archive.read(simulator), b"sim")
                self.assertEqual(archive.read("Info.plist"), b"plist")

    def test_repack_refuses_a_zip_without_the_device_library(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            official = root / "official.zip"
            with zipfile.ZipFile(official, "w") as archive:
                archive.writestr("Info.plist", b"plist")
            library = root / "libgodot.a"
            library.write_bytes(b"engine")
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                gt.repack_ios(official, library, root / "ios.zip")
            self.assertFalse((root / "ios.zip").exists())

    def test_an_android_relock_keeps_the_ios_note(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            lock_path = root / "lock.json"
            lock_path.write_text(json.dumps({
                "godot": gt.GODOT_TAG,
                "ios": {"archive": "ios.zip", "sha256": None},
            }), encoding="utf-8")
            out = root / "out"
            out.mkdir()
            engine = out / gt.output_name("android", "arm64")
            engine.write_bytes(b"engine")
            with mock.patch.object(gt, "LOCK", lock_path):
                gt.write_lock(out)
            got = json.loads(lock_path.read_text(encoding="utf-8"))
            self.assertEqual(got["key"], gt.key())
            self.assertEqual(got["files"][engine.name], gt.sha256(engine))
            self.assertEqual(got["ios"], {"archive": "ios.zip", "sha256": None})

    def test_the_release_preset_names_the_prepared_zip(self):
        preset = (ROOT / "export_presets.cfg").read_text(encoding="utf-8")
        ios = preset.split('name="iOS"', 1)[1].split('name="Linux ARM64"', 1)[0]
        self.assertIn('custom_template/release="./build/godot-templates/ios.zip"', ios)
        self.assertNotIn("custom_template/debug", ios)
        just = (ROOT / "Justfile").read_text(encoding="utf-8")
        self.assertIn("godot_template.py build-ios", just)
        self.assertIn("godot_template.py prepare-ios", just)
        workflow = (ROOT / ".github" / "workflows" / "godot-templates-ios.yml").read_text(encoding="utf-8")
        self.assertIn("macos-latest", workflow)
        self.assertIn("build-ios", workflow)
        self.assertIn("ios.zip", workflow)
        self.assertIn("godot-templates-ios.yml", (ROOT / "tools" / "godot_template.py").read_text(encoding="utf-8"))


class PrepareTests(unittest.TestCase):
    def setUp(self) -> None:
        self._env = os.environ.copy()
        os.environ.pop("STRIPPED_ENGINE", None)
        self.tmp = tempfile.TemporaryDirectory()
        self.out = Path(self.tmp.name) / "out"
        self.stock = Path(self.tmp.name) / "templates" / "ios.zip"
        tiny_zip(self.stock, b"official")
        self.fetched: list[Path] = []

    def tearDown(self) -> None:
        os.environ.clear()
        os.environ.update(self._env)
        self.tmp.cleanup()

    def fetch(self, _lock: dict, _dest: Path) -> bool:
        self.fetched.append(_dest)
        return False

    def stock_fn(self, _dry_run: bool) -> tuple[Path | None, bool]:
        return (self.stock if self.stock.is_file() else None), False

    def prepare(
        self,
        lock: dict,
        *,
        dry_run: bool = False,
        require: bool = False,
        fetch: Callable[[dict, Path], bool] | None = None,
        stock: Callable[[bool], tuple[Path | None, bool]] | None = None,
    ) -> str:
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            kind = gt.prepare_ios(
                self.out,
                lock=lock,
                dry_run=dry_run,
                require=require,
                fetch=self.fetch if fetch is None else fetch,
                stock=self.stock_fn if stock is None else stock,
            )
        self.err = err.getvalue()
        return kind

    def test_unpinned_export_uses_the_official_template_and_says_so(self):
        kind = self.prepare({"ios": {"sha256": None}})
        self.assertEqual(kind, "official")
        self.assertIn("official", self.err.lower())
        self.assertIn("not Salt Line's stripped", self.err)
        self.assertEqual((self.out / "ios.zip").read_bytes(), self.stock.read_bytes())
        self.assertEqual((self.out / "ios.zip.kind").read_text(encoding="utf-8").strip(), "official")
        self.assertEqual(self.fetched, [])

    def test_dry_run_prints_the_fallback_and_writes_nothing(self):
        kind = self.prepare({"ios": {}}, dry_run=True)
        self.assertEqual(kind, "official")
        self.assertFalse(self.out.exists())
        self.assertEqual(self.fetched, [])

    def test_a_local_build_is_kept_when_nothing_is_pinned(self):
        tiny_zip(self.out / "ios.zip", b"local-build")
        kind = self.prepare({"ios": {"sha256": None}})
        self.assertEqual(kind, "local")
        self.assertIn(b"local-build", (self.out / "ios.zip").read_bytes())
        self.assertEqual((self.out / "ios.zip.kind").read_text(encoding="utf-8").strip(), "local")

    def test_ios_stripped_zip_is_copied_into_the_preset_path(self):
        tiny_zip(self.out / "ios-stripped.zip", b"from-build-ios")
        kind = self.prepare({"ios": {"sha256": None}})
        self.assertEqual(kind, "local")
        self.assertIn(b"from-build-ios", (self.out / "ios.zip").read_bytes())

    def test_a_matching_pin_wins_over_the_official_template(self):
        tiny_zip(self.out / "ios.zip", b"pinned-bytes")
        digest = gt.sha256(self.out / "ios.zip")
        kind = self.prepare({"ios": {"sha256": digest}, "release": "godot-templates-test"})
        self.assertEqual(kind, "pinned")
        self.assertIn(b"pinned-bytes", (self.out / "ios.zip").read_bytes())
        self.assertEqual(self.fetched, [])

    def test_a_missed_pin_falls_back_and_keeps_the_local_build(self):
        tiny_zip(self.out / "ios.zip", b"local-build")
        (self.out / "ios.zip.kind").write_text("local\n", encoding="utf-8")
        kind = self.prepare({"ios": {"sha256": "ab" * 32}, "release": "godot-templates-missing"})
        self.assertEqual(kind, "official")
        self.assertEqual((self.out / "ios.zip").read_bytes(), self.stock.read_bytes())
        self.assertIn(b"local-build", (self.out / "ios-stripped.zip").read_bytes())
        self.assertEqual(len(self.fetched), 1)

    def test_stripped_engine_off_uses_the_official_template(self):
        tiny_zip(self.out / "ios.zip", b"local-build")
        (self.out / "ios.zip.kind").write_text("local\n", encoding="utf-8")
        os.environ["STRIPPED_ENGINE"] = "off"
        kind = self.prepare({"ios": {"sha256": None}})
        self.assertEqual(kind, "official")
        self.assertEqual((self.out / "ios.zip").read_bytes(), self.stock.read_bytes())
        self.assertTrue((self.out / "ios-stripped.zip").is_file())

    def test_require_refuses_the_official_fallback(self):
        with self.assertRaises(SystemExit):
            self.prepare({"ios": {"sha256": None}}, require=True)
        self.assertFalse((self.out / "ios.zip").exists())

    def test_a_bad_pin_is_an_error(self):
        with self.assertRaises(SystemExit):
            self.prepare({"ios": {"sha256": "not-a-hash"}})

    def test_cli_dry_run_uses_an_installed_official_template(self):
        templates = Path(self.tmp.name) / "share" / "godot" / "export_templates" / gt.template_release_dir()
        tiny_zip(templates / "ios.zip", b"installed-official")
        out = Path(self.tmp.name) / "cli-out"
        env = os.environ.copy()
        env["XDG_DATA_HOME"] = str(Path(self.tmp.name) / "share")
        env.pop("STRIPPED_ENGINE", None)
        proc = subprocess.run(
            [sys.executable, str(ROOT / "tools" / "godot_template.py"), "prepare-ios", "--dry-run", "--out", str(out)],
            cwd=ROOT,
            env=env,
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        # When the lock pins ios.zip, a dry run names that digest beside the
        # official fallback.
        lock = json.loads((ROOT / "tools" / "godot_templates.lock.json").read_text(encoding="utf-8"))
        if lock["ios"]["sha256"]:
            self.assertIn(lock["ios"]["sha256"], proc.stdout)
        self.assertIn("official", proc.stdout.lower())
        self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
