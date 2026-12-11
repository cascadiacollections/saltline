"""The post-export Android guard (GNU build-id and custom_build), and the
staged template tracks and lock rules."""

import contextlib
import dataclasses
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

import godot_template


# PT_NOTE from the locked template
# godot-templates-4.7.2-96290a6ebc101c9c (Android ident, then GNU build-id).
# readelf -n reports 6e02778aefa20b02e07d13992af735b9f6d7978e, which is also
# the id in the 29 November 2026 release APK (run 46242336930).
REFERENCE_NOTE = bytes.fromhex(
    "080000008400000001000000416e64726f696400180000007232390000000000"
    "0000000000000000000000000000000000000000000000000000000000000000"
    "0000000000000000000000000000000000000000000000003134323036383635"
    "0000000000000000000000000000000000000000000000000000000000000000"
    "0000000000000000000000000000000000000000000000000400000014000000"
    "03000000474e55006e02778aefa20b02e07d13992af735b9f6d7978e"
)
REFERENCE_BUILD_ID = "6e02778aefa20b02e07d13992af735b9f6d7978e"
LIB = f"lib/{godot_template.ANDROID_ABI}/libgodot_android.so"
ROOT = Path(__file__).resolve().parent.parent


def _u16(n: int) -> bytes:
    return n.to_bytes(2, "little")


def _u32(n: int) -> bytes:
    return n.to_bytes(4, "little")


def _u64(n: int) -> bytes:
    return n.to_bytes(8, "little")


def _note(name: str, ntype: int, desc: bytes, align: int = 4) -> bytes:
    raw = name.encode("ascii") + b"\0"

    def pad(size: int) -> int:
        return (align - size % align) % align

    return (
        _u32(len(raw)) + _u32(len(desc)) + _u32(ntype)
        + raw + bytes(pad(len(raw)))
        + desc + bytes(pad(len(desc)))
    )


def _elf(note: bytes, extra: bytes = b"", sections: bool = True) -> bytes:
    """ELF64 little-endian shared object whose note blob is `note`."""
    phoff = 64
    note_off = phoff + 56
    shoff = note_off + len(note) + len(extra)
    ident = b"\x7fELF\x02\x01\x01" + bytes(9)
    header = (
        ident + _u16(3) + _u16(183) + _u32(1) + _u64(0)
        + _u64(phoff) + _u64(shoff if sections else 0) + _u32(0)
        + _u16(64) + _u16(56) + _u16(1)
        + _u16(64 if sections else 0) + _u16(2 if sections else 0) + _u16(0)
    )
    assert len(header) == 64
    # p_type PT_NOTE, p_flags PF_R, p_offset, vaddr, paddr, filesz, memsz, align.
    program = (
        _u32(4) + _u32(4) + _u64(note_off) + _u64(0) + _u64(0)
        + _u64(len(note)) + _u64(len(note)) + _u64(4)
    )
    assert len(program) == 56
    body = header + program + note + extra
    if not sections:
        return body

    def shdr(sh_type: int, off: int, size: int) -> bytes:
        return (
            _u32(0) + _u32(sh_type) + _u64(2) + _u64(0) + _u64(off) + _u64(size)
            + _u32(0) + _u32(0) + _u64(4) + _u64(0)
        )

    assert len(shdr(0, 0, 0)) == 64
    return body + shdr(0, 0, 0) + shdr(7, note_off, len(note))


def _engine(build_id: bytes = bytes.fromhex(REFERENCE_BUILD_ID), custom: bool = True) -> bytes:
    note = REFERENCE_NOTE
    if build_id != bytes.fromhex(REFERENCE_BUILD_ID):
        note = _note("Android", 1, b"\x00" * 4) + _note("GNU", 3, build_id)
    extra = b"\x004.7.2.stable.custom_build\x00" if custom else b"\x004.7.2.stable.official\x00"
    return _elf(note, extra)


def _apk(path: Path, engine: bytes, compress_type: int = zipfile.ZIP_STORED) -> None:
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr(LIB, engine, compress_type=compress_type)


class GnuBuildId(unittest.TestCase):
    def test_reference_note_in_a_section(self):
        self.assertEqual(len(REFERENCE_NOTE), 188)
        self.assertEqual(godot_template.gnu_build_id(_elf(REFERENCE_NOTE)), REFERENCE_BUILD_ID)

    def test_reference_note_with_section_headers_removed(self):
        self.assertEqual(
            godot_template.gnu_build_id(_elf(REFERENCE_NOTE, sections=False)),
            REFERENCE_BUILD_ID,
        )

    def test_build_id_after_an_unaligned_descriptor(self):
        blob = _note("X", 1, b"\x01") + _note("GNU", 3, bytes.fromhex("aabbccdd"))
        self.assertEqual(godot_template.gnu_build_id(_elf(blob)), "aabbccdd")

    def test_rejects_a_file_that_is_not_elf64(self):
        with self.assertRaisesRegex(ValueError, "64-bit"):
            godot_template.gnu_build_id(b"\x7fELF\x01\x01" + b"\x00" * 64)

    def test_rejects_a_note_that_is_not_a_build_id(self):
        with self.assertRaisesRegex(ValueError, "no GNU build-id"):
            godot_template.gnu_build_id(_elf(_note("Android", 1, b"\x00" * 4)))

    def test_rejects_two_build_ids(self):
        blob = _note("GNU", 3, b"\x11\x22") + _note("GNU", 3, b"\x33\x44")
        with self.assertRaisesRegex(ValueError, "more than one"):
            godot_template.gnu_build_id(_elf(blob))

    def test_parser_matches_readelf(self):
        exe = shutil.which("llvm-readelf") or shutil.which("readelf")
        if exe is None:
            self.skipTest("readelf is not installed")
        elf = _elf(REFERENCE_NOTE)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "engine.so"
            path.write_bytes(elf)
            out = subprocess.check_output([exe, "-n", str(path)], text=True, stderr=subprocess.STDOUT)
        self.assertIn(REFERENCE_BUILD_ID, out.replace(":", "").lower())


class VerifyAndroid(unittest.TestCase):
    def test_matching_engine_prints_both_ids_and_the_size(self):
        engine = _engine()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            apk, template, summary = root / "SaltLine.apk", root / "engine.so", root / "summary.md"
            template.write_bytes(engine)
            _apk(apk, engine)
            with mock.patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}):
                stdout = io.StringIO()
                with mock.patch("sys.stdout", stdout):
                    godot_template.verify_android(apk, template)
            text = stdout.getvalue()
            self.assertIn(f"{LIB}: {len(engine)} bytes (stored)", text)
            self.assertEqual(text.count(REFERENCE_BUILD_ID), 2)
            self.assertIn("custom_build: present", text)
            written = summary.read_text(encoding="utf-8")
            self.assertIn(f"{len(engine):,}", written)
            self.assertEqual(written.count(REFERENCE_BUILD_ID), 2)
            self.assertIn("custom_build: present", written)

    def test_deflated_library_reports_its_uncompressed_size(self):
        engine = _engine()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            apk, template = root / "SaltLine.apk", root / "engine.so"
            template.write_bytes(engine)
            _apk(apk, engine, zipfile.ZIP_DEFLATED)
            stdout = io.StringIO()
            with mock.patch("sys.stdout", stdout):
                godot_template.verify_android(apk, template)
            self.assertIn(f"{len(engine)} bytes (deflated)", stdout.getvalue())

    def test_build_id_mismatch_fails_after_printing_both(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            apk, template = root / "SaltLine.apk", root / "engine.so"
            template.write_bytes(_engine())
            _apk(apk, _engine(build_id=b"\xab" * 20))
            stdout, stderr = io.StringIO(), io.StringIO()
            with mock.patch("sys.stdout", stdout), mock.patch("sys.stderr", stderr):
                with self.assertRaises(SystemExit) as raised:
                    godot_template.verify_android(apk, template)
            self.assertEqual(raised.exception.code, 1)
            self.assertIn(REFERENCE_BUILD_ID, stdout.getvalue())
            self.assertIn("abababababababababababababababababababab", stdout.getvalue())
            self.assertIn("does not match", stderr.getvalue())

    def test_missing_custom_build_fails(self):
        engine = _engine(custom=False)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            apk, template = root / "SaltLine.apk", root / "engine.so"
            # The template is a source build; the APK's library is not.
            template.write_bytes(_engine())
            _apk(apk, engine)
            stdout, stderr = io.StringIO(), io.StringIO()
            with mock.patch("sys.stdout", stdout), mock.patch("sys.stderr", stderr):
                with self.assertRaises(SystemExit):
                    godot_template.verify_android(apk, template)
            self.assertIn("custom_build: MISSING", stdout.getvalue())
            self.assertIn("custom_build", stderr.getvalue())

    def test_missing_template_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            apk = root / "SaltLine.apk"
            _apk(apk, _engine())
            stdout, stderr = io.StringIO(), io.StringIO()
            with mock.patch("sys.stdout", stdout), mock.patch("sys.stderr", stderr):
                with self.assertRaises(SystemExit):
                    godot_template.verify_android(apk, root / "missing.so")
            self.assertIn(REFERENCE_BUILD_ID, stdout.getvalue())
            self.assertIn("template build-id: MISSING", stdout.getvalue())
            self.assertIn("not found", stderr.getvalue())

    def test_apk_without_the_engine_library_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            apk = Path(tmp) / "SaltLine.apk"
            with zipfile.ZipFile(apk, "w") as archive:
                archive.writestr("lib/x86_64/libgodot_android.so", b"nope")
            stderr = io.StringIO()
            with mock.patch("sys.stderr", stderr):
                with self.assertRaises(SystemExit):
                    godot_template.verify_android(apk, Path(tmp) / "engine.so")
            self.assertIn(LIB, stderr.getvalue())

    def test_cli_accepts_a_matching_apk(self):
        engine = _engine()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            apk, template = root / "SaltLine.apk", root / "engine.so"
            template.write_bytes(engine)
            _apk(apk, engine)
            proc = subprocess.run(
                [sys.executable, str(ROOT / "tools" / "godot_template.py"),
                 "verify-android", str(apk), "--engine", str(template)],
                check=False, capture_output=True, text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stdout.count(REFERENCE_BUILD_ID), 2)
            self.assertIn(f"{len(engine)} bytes (stored)", proc.stdout)


class PlatformPatches(unittest.TestCase):
    """tools/godot_patches/<platform>/: one platform's engine only."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        (self.dir / "0001-shared.patch").write_text("shared")
        (self.dir / "ios").mkdir()
        (self.dir / "ios" / "0001-ios.patch").write_text("ios")

    def test_a_platform_patch_is_outside_the_shared_set_and_the_android_key(self) -> None:
        with mock.patch.object(godot_template, "PATCHES", self.dir):
            before = godot_template.key()
            self.assertEqual([p.name for p in godot_template.patches()], ["0001-shared.patch"])
            self.assertEqual([p.name for p in godot_template.platform_patches("ios")], ["0001-ios.patch"])
            self.assertEqual(godot_template.platform_patches("android"), [])
            (self.dir / "ios" / "0001-ios.patch").write_text("changed")
            self.assertEqual(godot_template.key(), before)

    def test_an_ios_release_applies_shared_then_its_own_and_takes_them_off_in_reverse(self) -> None:
        calls = []

        def run(cmd, cwd=None):
            if cmd[:2] == ["git", "apply"]:
                calls.append(("off" if "--reverse" in cmd else "on", Path(cmd[-1]).name))
            else:
                calls.append(("scons",))

        with mock.patch.object(godot_template, "PATCHES", self.dir), \
                mock.patch.object(godot_template, "run", side_effect=run), \
                mock.patch.object(godot_template, "fetch_source"), \
                mock.patch.object(godot_template, "check_profile"):
            godot_template.scons_release(self.dir, 1, [], self.dir / "profile.json", platform="ios")
        self.assertEqual(calls, [
            ("on", "0001-shared.patch"), ("on", "0001-ios.patch"), ("scons",),
            ("off", "0001-ios.patch"), ("off", "0001-shared.patch"),
        ])


gt = godot_template
ENGINE = gt.output_name("android", "arm64")


class TrackFixture(unittest.TestCase):
    """A scratch profile, patches, recipe file and lock, so nothing here
    depends on the committed ones."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.profile = self.dir / "profile.json"
        self.profile.write_text('{"disabled_build_options": {"disable_3d": false}}')
        self.patches = self.dir / "patches"
        self.patches.mkdir()
        (self.patches / "0001-a.patch").write_text("a")
        self.recipe = self.dir / "workflow.yml"
        self.recipe.write_text("on: push\n")
        self.lock = self.dir / "lock.json"
        for name, value in (("PROFILE", self.profile), ("PATCHES", self.patches),
                            ("PORTABLE_RECIPE", (self.recipe,)), ("LOCK", self.lock), ("NEXT", None)):
            patcher = mock.patch.object(gt, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        env = mock.patch.dict(os.environ, {"GODOT_VERSION": ""})
        env.start()
        self.addCleanup(env.stop)

    def next_track(self, **change) -> "gt.Track":
        track = gt.Track(name="next", version="4.8", commit="6" * 40, profile=self.profile,
                         patches=self.patches, templates_sha512="0" * 128)
        return dataclasses.replace(track, **change)

    def write_lock(self, **fields) -> dict:
        lock = {"godot": gt.GODOT_TAG, "commit": gt.GODOT_COMMIT, "key": gt.key(),
                "inputs": gt.engine_inputs(), "release": gt.release_tag(gt.key()),
                "files": {ENGINE: "a" * 64}, "ios": {"archive": "ios.zip", "release": None, "sha256": None}}
        lock.update(fields)
        self.lock.write_text(json.dumps(lock))
        return lock


class Keys(TrackFixture):
    def test_a_missing_next_profile_is_refused(self) -> None:
        with mock.patch.object(gt, "NEXT", self.next_track(profile=self.dir / "nope.json")), \
                contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            gt.tracks()

    def test_a_recipe_change_moves_the_key_but_not_the_engine_inputs(self) -> None:
        key, inputs = gt.key(), gt.engine_inputs()
        self.recipe.write_text("on: push  # a bumped action pin\n")
        self.assertNotEqual(gt.key(), key)
        self.assertEqual(gt.engine_inputs(), inputs)

    def test_an_input_change_moves_both(self) -> None:
        key, inputs = gt.key(), gt.engine_inputs()
        (self.patches / "0002-b.patch").write_text("b")
        self.assertNotEqual(gt.engine_inputs(), inputs)
        self.assertNotEqual(gt.key(), key)

    def test_the_key_ignores_a_tracks_name_and_file_paths(self) -> None:
        # Promotion moves NEXT's profile onto the shared file; the build it
        # was published under must keep its key.
        moved = self.dir / "profile.next.json"
        moved.write_text(json.dumps(json.loads(self.profile.read_text()), indent=4))
        twin = self.next_track(version=gt.GODOT_VERSION, commit=gt.GODOT_COMMIT, profile=moved)
        self.assertEqual(gt.key(twin), gt.key())
        with mock.patch.object(gt, "NEXT", twin), contextlib.redirect_stderr(io.StringIO()), \
                self.assertRaises(SystemExit):
            gt.tracks()

    def test_next_gets_its_own_key_and_release(self) -> None:
        nxt = self.next_track()
        with mock.patch.object(gt, "NEXT", nxt):
            current, staged = gt.tracks()
        self.assertEqual((current.name, staged.name), ("current", "next"))
        self.assertNotEqual(gt.key(staged), gt.key(current))
        self.assertEqual(gt.release_tag(gt.key(staged), staged), f"godot-templates-4.8-{gt.key(staged)}")

    def test_only_the_current_track_is_held_to_ci_godot_version(self) -> None:
        with mock.patch.dict(os.environ, {"GODOT_VERSION": gt.GODOT_VERSION}):
            gt.key(self.next_track())  # 4.8 is not CI's version, and that is fine
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                gt.key(self.next_track(name="current"))

    def test_the_workflow_reads_the_pin_from_the_plan(self) -> None:
        # godot-templates.yml is hashed into every key, so a promotion that
        # had to edit it would move the key it just published.
        text = (ROOT / ".github" / "workflows" / "godot-templates.yml").read_text(encoding="utf-8")
        self.assertNotIn(gt.GODOT_COMMIT, text)
        self.assertNotIn(gt.GODOT_TAG, text)
        self.assertIn("tag: ${{ matrix.tag }}", text)
        self.assertIn("commit: ${{ matrix.commit }}", text)
        self.assertIn("profile: ${{ matrix.profile }}", text)


class LockState(TrackFixture):
    def test_exact(self) -> None:
        self.assertEqual(gt.lock_state(self.write_lock())[0], "exact")

    def test_a_recipe_change_keeps_the_pinned_engine(self) -> None:
        lock = self.write_lock()
        self.recipe.write_text("on: push  # changed\n")
        self.assertEqual(gt.lock_state(lock)[0], "recipe")

    def test_an_engine_change_does_not(self) -> None:
        lock = self.write_lock()
        self.profile.write_text('{"disabled_build_options": {}}')
        self.assertIsNone(gt.lock_state(lock)[0])

    def test_a_lock_without_inputs_must_match_exactly(self) -> None:
        lock = self.write_lock()
        del lock["inputs"]
        self.recipe.write_text("on: push  # changed\n")
        self.assertIsNone(gt.lock_state(lock)[0])
        self.assertIsNone(gt.lock_state({})[0])


class Fetch(TrackFixture):
    def setUp(self) -> None:
        super().setUp()
        self.payload = b"pinned engine"
        self.write_lock(files={ENGINE: hashlib_sha256(self.payload)})
        self.out = self.dir / "out"

    def download(self, release, names, into):
        (into / ENGINE).write_bytes(self.payload)
        return True

    def fetch(self, require: bool) -> str:
        err = io.StringIO()
        with mock.patch.object(gt, "download", side_effect=self.download), \
                contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
            gt.fetch(self.out, require)
        return err.getvalue()

    def test_recipe_drift_ships_the_pinned_engine_with_a_warning(self) -> None:
        self.recipe.write_text("on: push  # changed\n")
        self.assertIn("build code changed", self.fetch(require=False))
        self.assertEqual((self.out / ENGINE).read_bytes(), self.payload)

    def test_a_release_tag_refuses_recipe_drift(self) -> None:
        self.recipe.write_text("on: push  # changed\n")
        with self.assertRaises(SystemExit) as raised:
            self.fetch(require=True)
        self.assertEqual(raised.exception.code, 1)
        self.assertFalse((self.out / ENGINE).exists())

    def test_an_engine_change_falls_back_and_a_tag_fails(self) -> None:
        (self.patches / "0002-b.patch").write_text("b")
        with self.assertRaises(SystemExit) as raised:
            self.fetch(require=False)
        self.assertEqual(raised.exception.code, 0)
        self.assertFalse((self.out / ENGINE).exists())
        with self.assertRaises(SystemExit) as raised:
            self.fetch(require=True)
        self.assertEqual(raised.exception.code, 1)

    def test_a_lock_naming_another_release_is_refused(self) -> None:
        self.write_lock(files={ENGINE: hashlib_sha256(self.payload)}, release="godot-templates-elsewhere")
        with self.assertRaises(SystemExit) as raised:
            self.fetch(require=False)
        self.assertEqual(raised.exception.code, 1)

    def test_a_drifted_lock_still_checks_the_hash(self) -> None:
        self.recipe.write_text("on: push  # changed\n")
        self.payload = b"something else"
        with self.assertRaises(SystemExit) as raised:
            self.fetch(require=False)
        self.assertEqual(raised.exception.code, 1)


def hashlib_sha256(data: bytes) -> str:
    import hashlib
    return hashlib.sha256(data).hexdigest()


class Plan(TrackFixture):
    def setUp(self) -> None:
        super().setUp()
        nxt = mock.patch.object(gt, "NEXT", self.next_track())
        nxt.start()
        self.addCleanup(nxt.stop)
        self.published: dict[str, list[str]] = {}

    def plan(self, kind: str, build_all: bool = False, rebuild_next: bool = False) -> list[dict]:
        with contextlib.redirect_stderr(io.StringIO()):
            return gt.plan(kind, build_all, rebuild_next, assets=self.published.get)

    def test_android_builds_every_unpublished_track(self) -> None:
        self.write_lock()
        self.assertEqual([e["track"] for e in self.plan("android")], ["current", "next"])
        self.published[gt.release_tag(gt.key())] = [ENGINE, "ios.zip"]
        (entry,) = self.plan("android")
        self.assertEqual(entry["track"], "next")
        self.assertEqual(entry["tag"], "4.8-stable")
        self.assertEqual(entry["commit"], "6" * 40)
        self.assertTrue(entry["publish"])

    def test_ios_waits_for_the_android_release(self) -> None:
        self.write_lock(ios={"archive": "ios.zip", "release": "r", "sha256": "b" * 64})
        self.published[gt.release_tag(gt.key())] = [ENGINE, "ios.zip"]
        self.assertEqual(self.plan("ios"), [])
        nxt = gt.tracks()[1]
        self.published[gt.release_tag(gt.key(nxt), nxt)] = [ENGINE]
        (entry,) = self.plan("ios")
        self.assertEqual((entry["track"], entry["publish"]), ("next", True))

    def test_a_published_next_ios_zip_is_not_rebuilt_unless_asked(self) -> None:
        # A promotion may already pin it; a rebuild is not byte-identical.
        self.write_lock(ios={"archive": "ios.zip", "release": "r", "sha256": "b" * 64})
        self.published[gt.release_tag(gt.key())] = [ENGINE, "ios.zip"]
        nxt = gt.tracks()[1]
        self.published[gt.release_tag(gt.key(nxt), nxt)] = [ENGINE, "ios.zip"]
        self.assertEqual(self.plan("ios"), [])
        (entry,) = self.plan("ios", rebuild_next=True)
        self.assertEqual((entry["track"], entry["publish"]), ("next", True))

    def test_the_build_flags_come_from_the_engine_inputs(self) -> None:
        self.write_lock()
        flags = [json.loads(e["flags"]) for e in self.plan("android")]
        self.assertEqual(flags, [["swappy=no"], ["swappy=no"]])
        # The action adds its own release flags; they must be the ones
        # engine_inputs hashes, or a change to them would pass as recipe.
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "portable_build", ROOT / ".github" / "actions" / "build-godot-template" / "build.py")
        assert spec is not None and spec.loader is not None
        build = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(build)
        self.assertEqual(build.COMMON, gt.COMMON_FLAGS)

    def test_a_lock_behind_an_already_published_key_is_re_pinned(self) -> None:
        self.write_lock()
        self.assertFalse(gt.needs_repin(self.published.get))
        self.write_lock(key="0" * 16, release=gt.release_tag("0" * 16))
        self.assertFalse(gt.needs_repin(self.published.get))  # not published yet: publish re-pins
        self.published[gt.release_tag(gt.key())] = [ENGINE]
        self.assertTrue(gt.needs_repin(self.published.get))

    def test_only_a_missing_release_counts_as_unpublished(self) -> None:
        def gh(stderr: str):
            return mock.patch.object(gt.subprocess, "run", return_value=subprocess.CompletedProcess(
                [], 1, stdout="", stderr=stderr))
        with gh("release not found\n"):
            self.assertIsNone(gt.release_assets("x"))
        with gh("HTTP 502: Bad Gateway\n"), contextlib.redirect_stderr(io.StringIO()), \
                self.assertRaises(SystemExit):
            gt.release_assets("x")

    def test_ios_builds_current_only_while_unpinned(self) -> None:
        self.write_lock()  # ios.sha256 null
        self.published[gt.release_tag(gt.key())] = [ENGINE]
        self.assertEqual([(e["track"], e["publish"]) for e in self.plan("ios")], [("current", True)])
        self.write_lock(ios={"archive": "ios.zip", "release": "r", "sha256": "b" * 64})
        self.assertEqual(self.plan("ios"), [])
        self.assertEqual([(e["track"], e["publish"]) for e in self.plan("ios", build_all=True)],
                         [("current", False)])

    def test_github_outputs(self) -> None:
        self.write_lock()
        out = self.dir / "github_output"
        with contextlib.redirect_stdout(io.StringIO()):
            gt.write_plan(self.plan("android"), out)
        lines = dict(line.split("=", 1) for line in out.read_text().splitlines())
        self.assertEqual(lines["repin"], "false")
        self.assertEqual(lines["any"], "true")
        self.assertEqual(lines["current"], "true")
        self.assertEqual([e["track"] for e in json.loads(lines["matrix"])["include"]], ["current", "next"])
        with contextlib.redirect_stdout(io.StringIO()):
            gt.write_plan([], out)
        self.assertIn("any=false\n", out.read_text())


class LockFromRelease(TrackFixture):
    """`lock --release` with gh replaced: the files a release download
    would bring, and an attestation check that passes."""

    def gh(self, files: dict[str, bytes], attested: bool = True):
        def run(cmd, check=False, **kwargs):
            if cmd[:3] == ["gh", "release", "download"]:
                into = Path(cmd[cmd.index("--dir") + 1])
                for name, data in files.items():
                    (into / name).write_bytes(data)
                return subprocess.CompletedProcess(cmd, 0)
            if cmd[:3] == ["gh", "attestation", "verify"]:
                self.verified.append((Path(cmd[3]).name, cmd[cmd.index("--signer-workflow") + 1],
                                      cmd[cmd.index("--source-ref") + 1]))
                return subprocess.CompletedProcess(cmd, 0 if attested else 1)
            raise AssertionError(cmd)
        return mock.patch.object(gt.subprocess, "run", side_effect=run)

    def setUp(self) -> None:
        super().setUp()
        self.verified: list[tuple[str, str, str]] = []

    def relock(self, files: dict[str, bytes], no_ios: bool = False, attested: bool = True) -> dict:
        with self.gh(files, attested), contextlib.redirect_stdout(io.StringIO()), \
                contextlib.redirect_stderr(io.StringIO()):
            gt.lock_from_release(no_ios=no_ios)
        return json.loads(self.lock.read_text())

    def test_a_repin_keeps_the_ios_pin_on_its_own_release(self) -> None:
        self.write_lock(key="0" * 16, release="godot-templates-old",
                        ios={"archive": "ios.zip", "sha256": "b" * 64})  # an older lock: no ios.release
        got = self.relock({ENGINE: b"engine"})
        self.assertEqual(got["key"], gt.key())
        self.assertEqual(got["inputs"], gt.engine_inputs())
        self.assertEqual(got["files"], {ENGINE: hashlib_sha256(b"engine")})
        self.assertEqual(got["ios"], {"archive": "ios.zip", "release": "godot-templates-old", "sha256": "b" * 64})
        self.assertEqual(self.verified, [(ENGINE, gt.SIGNER_WORKFLOW, "refs/heads/main")])

    def test_a_promotion_needs_the_new_ios_zip(self) -> None:
        self.write_lock(godot="4.6-stable", ios={"archive": "ios.zip", "release": "old", "sha256": "b" * 64})
        with self.assertRaises(SystemExit):
            self.relock({ENGINE: b"engine"})
        got = self.relock({ENGINE: b"engine"}, no_ios=True)
        self.assertEqual(got["ios"], {"archive": "ios.zip", "release": None, "sha256": None})

    def test_a_promotion_pins_the_attested_ios_zip_from_the_same_release(self) -> None:
        self.write_lock(godot="4.6-stable", ios={"archive": "ios.zip", "release": "old", "sha256": "b" * 64})
        got = self.relock({ENGINE: b"engine", "ios.zip": b"zip"})
        self.assertEqual(got["ios"], {"archive": "ios.zip", "release": gt.release_tag(gt.key()),
                                      "sha256": hashlib_sha256(b"zip")})
        self.assertIn(("ios.zip", f"{gt.REPO}/.github/workflows/godot-templates-ios.yml", "refs/heads/main"),
                      self.verified)

    def test_an_unattested_build_is_refused(self) -> None:
        before = self.write_lock(key="0" * 16)
        with self.assertRaises(SystemExit):
            self.relock({ENGINE: b"engine"}, attested=False)
        self.assertEqual(json.loads(self.lock.read_text()), before)


if __name__ == "__main__":
    unittest.main()
