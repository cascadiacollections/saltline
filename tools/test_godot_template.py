"""The post-export Android guard: GNU build-id and custom_build."""

import io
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


if __name__ == "__main__":
    unittest.main()
