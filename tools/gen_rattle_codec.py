#!/usr/bin/env python3
"""Write the Rattle proof copy of the dual-build share-code codec.

`verify/codec/src/share.rs` is the rustc half. This script adds the
contracts Rattle needs (`#[never_panics]`, `requires`, the `BitWriter`
ghost field) and writes `verify/codec/rattle/src/codec.rt`. CI runs it
with `--check` so the two halves cannot drift.
"""

from __future__ import annotations

import argparse
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
SHARE = ROOT / "verify/codec/src/share.rs"
CODEC_RT = ROOT / "verify/codec/rattle/src/codec.rt"
VECTORS = ROOT / "verify/codec/src/vectors.rs"
RATTLE_VECTORS = ROOT / "verify/codec/rattle/src/vectors.rs"

HEADER = """//! Rattle proof copy of the dual-build share-code codec.
//! Same algorithms as `verify/codec/src/share.rs`, with contracts.

"""

BITWRITER = """pub struct BitWriter {
    bytes: Vec<u8>,
    used: u32,
}"""

BITWRITER_GHOST = """pub struct BitWriter {
    bytes: Vec<u8>,
    used: u32,
    ghost ok: { used ≤ 7 },
}"""


def render_codec_rt(share: str) -> str:
    if BITWRITER not in share:
        raise SystemExit("share.rs: BitWriter layout changed; update gen_rattle_codec.py")
    src = share.replace(BITWRITER, BITWRITER_GHOST, 1)
    lines = src.splitlines(True)
    out = [HEADER]
    for line in lines:
        stripped = line.lstrip()
        indent = line[: len(line) - len(stripped)]
        if stripped.startswith("pub fn ") or stripped.startswith("fn "):
            prev = out[-1] if out else ""
            if "never_panics" not in prev:
                out.append(f"{indent}#[never_panics]\n")
        out.append(line)
    text = "".join(out)
    put = "    pub fn put(&mut self, v: u32, n: u32) {\n"
    get = "    pub fn get(&mut self, n: u32) -> Option<u32> {\n"
    if put not in text or get not in text:
        raise SystemExit("share.rs: put/get signatures changed; update gen_rattle_codec.py")
    text = text.replace(
        put,
        "    pub fn put(&mut self, v: u32, n: u32)\n        requires { n ≤ 32 }\n    {\n",
        1,
    )
    text = text.replace(
        get,
        "    pub fn get(&mut self, n: u32) -> Option<u32>\n        requires { n ≤ 32 }\n    {\n",
        1,
    )
    return text


def render_rattle_vectors(vectors: str) -> str:
    return vectors.replace("crate::share", "crate::codec")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    codec = render_codec_rt(SHARE.read_text())
    vectors = render_rattle_vectors(VECTORS.read_text())
    if args.check:
        ok = True
        if CODEC_RT.read_text() != codec:
            print("verify/codec/rattle/src/codec.rt is stale; run tools/gen_rattle_codec.py", file=sys.stderr)
            ok = False
        if RATTLE_VECTORS.read_text() != vectors:
            print("verify/codec/rattle/src/vectors.rs is stale; run tools/gen_rattle_codec.py", file=sys.stderr)
            ok = False
        return 0 if ok else 1
    CODEC_RT.write_text(codec)
    RATTLE_VECTORS.write_text(vectors)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
