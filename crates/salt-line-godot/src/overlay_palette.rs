//! The layered overlay's 256 colours, for uploading it as one byte a pixel.
//!
//! In play the overlay (everything over the sky and the ground, see
//! `backdrop`) changes every frame and is uploaded every frame, so its bytes
//! are the cost. It holds only colours from this palette: the sixteen
//! roles, every biome's roles and its cap and debris colours, exactly, and
//! the sprite art reduced to the entries left (sprites are snapped when they
//! load, the arc's blend when it is drawn). It is uploaded as indices and
//! coloured by a canvas shader (`game.rs`), which looks the same colours up.
//!
//! `art/overlay_palette.rgb` is the 256 colours (entry 0 is transparent),
//! `art/overlay_palette.lut` maps an RGB666 key to the nearest entry, with
//! every entry's own key to itself. Both are built by
//! `tools/build_overlay_palette.py`; rerun it after changing a role, a biome
//! colour or the sprite art (`every_fixed_colour_is_an_entry` fails if a fixed
//! colour is missing; sprite art is snapped whatever the palette).

use crate::palette::Rgba;

/// The palette, 256 RGB triples. Entry 0 stands for transparent.
static PALETTE: &[u8; 768] = include_bytes!("../../../art/overlay_palette.rgb");

/// RGB666 key to entry.
static LUT: &[u8; 1 << 18] = include_bytes!("../../../art/overlay_palette.lut");

#[inline]
fn key(c: Rgba) -> usize {
    ((c[0] as usize >> 2) << 12) | ((c[1] as usize >> 2) << 6) | (c[2] as usize >> 2)
}

/// The entry for `c`: 0 for transparent, else the nearest colour's, which
/// is `c`'s own when `c` is a palette colour.
#[inline]
pub fn index(c: Rgba) -> u8 {
    if c[3] == 0 {
        0
    } else {
        LUT[key(c)]
    }
}

/// The colour of entry `i`, opaque; transparent black for 0.
#[inline]
pub fn colour(i: u8) -> Rgba {
    if i == 0 {
        return [0; 4];
    }
    let at = i as usize * 3;
    [PALETTE[at], PALETTE[at + 1], PALETTE[at + 2], 255]
}

/// `c` as the overlay can hold it: the nearest palette colour, opaque, or
/// `c` itself if transparent.
#[inline]
pub fn snap(c: Rgba) -> Rgba {
    if c[3] == 0 {
        c
    } else {
        colour(LUT[key(c)])
    }
}

/// Snap every opaque pixel of an RGBA buffer, in place (sprite art, once,
/// when it loads).
pub fn snap_all(rgba: &mut [u8]) {
    for p in rgba.as_chunks_mut::<4>().0 {
        if p[3] != 0 {
            *p = snap(*p);
        }
    }
}

/// `rgba`'s pixels as entries, into `out` (a quarter of its length).
pub fn indices_into(rgba: &[u8], out: &mut [u8]) {
    for (o, p) in out.iter_mut().zip(rgba.as_chunks::<4>().0) {
        *o = index(*p);
    }
}

/// The palette as Godot colours, for the shader's uniform.
pub fn colours() -> impl Iterator<Item = Rgba> {
    (0..=255u8).map(colour)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::biome::Biome;
    use crate::palette::Palette;

    fn exact(c: Rgba) -> bool {
        colour(index(c)) == c
    }

    #[test]
    fn every_entry_round_trips_and_zero_is_transparent() {
        assert_eq!(colour(0), [0; 4]);
        assert_eq!(index([0; 4]), 0);
        assert_eq!(index([200, 10, 10, 0]), 0, "any transparent pixel");
        for i in 1..=255u8 {
            assert_eq!(index(colour(i)), i, "entry {i}");
        }
    }

    #[test]
    fn every_fixed_colour_is_an_entry() {
        let base = Palette::default();
        for b in [
            Biome::Salt,
            Biome::Snow,
            Biome::Forest,
            Biome::Desert,
            Biome::Night,
            Biome::Volcanic,
        ] {
            let themed = b.palette(&base);
            for (slot, c) in themed.colours.iter().enumerate() {
                assert!(exact(*c), "{b:?} slot {slot} {c:?}");
            }
            if let Some((c, _)) = b.cap() {
                assert!(exact(c), "{b:?} cap {c:?}");
            }
            assert!(exact(b.debris(&themed)), "{b:?} debris");
        }
    }

    #[test]
    fn snapping_is_idempotent_and_near() {
        for c in [[1, 2, 3, 255], [250, 128, 7, 255], [90, 107, 89, 255]] {
            let s = snap(c);
            assert!(exact(s));
            assert_eq!(snap(s), s);
            let d: i32 = (0..3).map(|i| (c[i] as i32 - s[i] as i32).pow(2)).sum();
            assert!(d < 64 * 64, "{c:?} -> {s:?}");
        }
    }

    #[test]
    fn indices_convert_a_buffer() {
        let px = [colour(7), [0; 4], colour(200)].concat();
        let mut out = [9; 3];
        indices_into(&px, &mut out);
        assert_eq!(out, [7, 0, 200]);
    }
}
