#!/usr/bin/env python3
# /// script
# requires-python = ">=3.10"
# dependencies = ["numpy>=2", "pillow>=11"]
# ///
"""Build the layered overlay's 256-entry palette and its lookup table.

In play the overlay (everything over the sky and the ground) is uploaded as
one byte a pixel, an index into this palette, and coloured on the GPU
(`overlay_palette.rs`). Every colour the overlay can hold must therefore be
an entry, exactly:

* entry 0 is transparent;
* the fixed colours, exactly: the 16 roles (`palette.rs` FALLBACK, checked
  against `art/palette_16.png`), each biome's swapped roles, the biome cap
  and debris colours (`biome.rs`);
* the rest come from the 4x sprite art (tanks, barrels, structures), by
  k-means over its pixels with the fixed colours as frozen centres. The art
  is snapped to the palette when it loads.

The lookup table maps an RGB666 key (the top six bits of each channel) to
the nearest entry, and each entry's own key to itself, so a palette colour
converts to its index exactly and any other colour snaps to a near one.
Entries' keys must therefore differ; the build fails if two fixed colours
share one and nudges a free one that does.

    uv run tools/build_overlay_palette.py          # writes art/overlay_palette.*
    uv run tools/build_overlay_palette.py --check  # fails if they are stale
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "crates/salt-line-godot/src"
OUT_PAL = ROOT / "art/overlay_palette.rgb"
OUT_LUT = ROOT / "art/overlay_palette.lut"
SPRITES = [
    "barrel_strip_5deg", "barrel_strip_auger", "barrel_strip_ballast",
    "barrel_strip_cluster", "barrel_strip_forced_march", "barrel_strip_sabot",
    "tank_base", "tank_ballast", "tank_forced_march",
    "tower_intact", "tower_leaning", "tower_collapsed",
    "derrick", "derrick_leaning", "derrick_collapsed",
    "pylon", "pylon_leaning", "pylon_collapsed",
    "radio_mast", "radio_mast_leaning", "radio_mast_collapsed",
    "silo", "silo_leaning", "silo_collapsed",
]
SEED = 20261201
ITERATIONS = 40


def fixed_colours() -> list[tuple[int, int, int]]:
    pal = (SRC / "palette.rs").read_text()
    block = pal[pal.index("const FALLBACK") : pal.index("];", pal.index("const FALLBACK"))]
    base = [(int(r), int(g), int(b)) for r, g, b in re.findall(r"\[(\d+), (\d+), (\d+), 255\]", block)]
    assert len(base) == 16, base
    sheet = Image.open(ROOT / "art/palette_16.png").convert("RGB")
    cell = sheet.width // 16
    px = np.asarray(sheet)
    y = min(cell // 2, sheet.height - 1)
    sampled = [tuple(int(v) for v in px[y, i * cell + cell // 2]) for i in range(16)]
    if sampled != base:
        sys.exit("art/palette_16.png no longer matches palette.rs FALLBACK; update one of them")
    biome = (SRC / "biome.rs").read_text()
    biome = biome[: biome.index("#[cfg(test)]")]
    extra = [(int(r), int(g), int(b)) for r, g, b in re.findall(r"rgba\((\d+), (\d+), (\d+)\)", biome)]
    out: list[tuple[int, int, int]] = []
    for c in base + extra:
        if c not in out:
            out.append(c)
    return out


def sprite_pixels() -> tuple[np.ndarray, np.ndarray]:
    counts: dict[tuple[int, int, int], int] = {}
    for name in SPRITES:
        im = np.asarray(Image.open(ROOT / f"art/detail/{name}.png").convert("RGBA")).reshape(-1, 4)
        op = im[im[:, 3] == 255][:, :3]
        cols, n = np.unique(op, axis=0, return_counts=True)
        for c, k in zip(map(tuple, cols.tolist()), n.tolist()):
            counts[c] = counts.get(c, 0) + k
    cols = np.array(list(counts.keys()), dtype=np.float64)
    weights = np.array(list(counts.values()), dtype=np.float64)
    return cols, weights


def key(c: np.ndarray) -> np.ndarray:
    c = c.astype(np.int64)
    return ((c[..., 0] >> 2) << 12) | ((c[..., 1] >> 2) << 6) | (c[..., 2] >> 2)


def nearest(points: np.ndarray, centres: np.ndarray) -> np.ndarray:
    out = np.empty(len(points), dtype=np.int64)
    for i in range(0, len(points), 1 << 15):
        p = points[i : i + (1 << 15)]
        d = ((p[:, None, :] - centres[None, :, :]) ** 2).sum(-1)
        out[i : i + len(p)] = d.argmin(1)
    return out


def build() -> tuple[bytes, bytes]:
    fixed = np.array(fixed_colours(), dtype=np.float64)
    fk = key(fixed)
    if len(set(fk.tolist())) != len(fk):
        sys.exit("two fixed colours share an RGB666 key")
    free_n = 255 - len(fixed)
    cols, w = sprite_pixels()
    rng = np.random.default_rng(SEED)
    # Seed the free centres with colours far from the fixed ones (weighted).
    d_fixed = ((cols[:, None, :] - fixed[None]) ** 2).sum(-1).min(1)
    p = w * d_fixed
    free = cols[rng.choice(len(cols), size=free_n, replace=False, p=p / p.sum())].copy()
    for _ in range(ITERATIONS):
        centres = np.vstack([fixed, free])
        a = nearest(cols, centres) - len(fixed)
        for j in range(free_n):
            m = a == j
            if m.any():
                free[j] = (cols[m] * w[m, None]).sum(0) / w[m].sum()
    free = np.clip(np.rint(free), 0, 255)
    # Distinct keys: move a free entry to the nearest free RGB666 cell when
    # its key is taken (by a fixed colour or an earlier free entry).
    taken = set(fk.tolist())
    offsets = sorted(
        ((dr, dg, db) for dr in (-4, 0, 4) for dg in (-4, 0, 4) for db in (-4, 0, 4)),
        key=lambda o: sum(abs(v) for v in o),
    )
    for j in range(free_n):
        for o in offsets:
            c = np.clip(free[j] + np.array(o), 0, 255)
            if int(key(c)) not in taken:
                break
        else:
            sys.exit(f"no free RGB666 key near {free[j]}")
        free[j] = c
        taken.add(int(key(c)))
    pal = np.vstack([[[0, 0, 0]], fixed, free]).astype(np.uint8)
    assert len(pal) == 256
    # LUT: each RGB666 cell's centre to the nearest opaque entry, then every
    # entry's own key to itself.
    g = np.arange(64)
    cells = np.stack(np.meshgrid(g, g, g, indexing="ij"), -1).reshape(-1, 3) * 4 + 2
    lut = (nearest(cells.astype(np.float64), pal[1:].astype(np.float64)) + 1).astype(np.uint8)
    for i in range(1, 256):
        lut[int(key(pal[i]))] = i
    return pal.tobytes(), lut.tobytes()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--preview", type=Path, help="write a before/after sprite sheet PNG here")
    args = ap.parse_args()
    pal, lut = build()
    if args.check:
        ok = OUT_PAL.exists() and OUT_LUT.exists() and OUT_PAL.read_bytes() == pal and OUT_LUT.read_bytes() == lut
        print("overlay palette is up to date" if ok else "overlay palette is stale: run tools/build_overlay_palette.py")
        return 0 if ok else 1
    OUT_PAL.write_bytes(pal)
    OUT_LUT.write_bytes(lut)
    print(f"wrote {OUT_PAL.relative_to(ROOT)} and {OUT_LUT.relative_to(ROOT)}")
    if args.preview:
        p = np.frombuffer(pal, np.uint8).reshape(256, 3)
        l = np.frombuffer(lut, np.uint8)
        rows = []
        for name in SPRITES:
            im = np.asarray(Image.open(ROOT / f"art/detail/{name}.png").convert("RGBA")).copy()
            q = im.copy()
            q[..., :3] = p[l[key(im[..., :3])]]
            rows.append(np.concatenate([im, q], 1))
        wmax = max(r.shape[1] for r in rows)
        sheet = np.concatenate([np.pad(r, ((2, 2), (0, wmax - r.shape[1]), (0, 0))) for r in rows], 0)
        bg = Image.new("RGBA", (sheet.shape[1], sheet.shape[0]), (110, 134, 168, 255))
        bg.alpha_composite(Image.fromarray(sheet))
        bg.save(args.preview)
        print(f"preview: {args.preview}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
