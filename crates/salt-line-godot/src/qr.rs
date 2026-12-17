//! A share code as a QR symbol, for a friend's camera (DESIGN §9.7, "QR
//! CODE"). Engine-free.
//!
//! A replay's `SR…` code is Crockford base32, digits and capitals only, so
//! it is QR alphanumeric text: 5.5 bits a character, about 350 characters
//! for a 60-shot run, a version 10 symbol (57 modules). The symbol is the
//! code and nothing else, no link: the game reads a code out of any text a
//! camera app copies (`Record::from_clipboard`), so a later wrapper (a web
//! page, a scheme) can be added without making today's symbols unreadable.
//! A link should stay all capitals (`HTTPS://HOST/R/SR…`): one lower-case
//! letter puts the whole symbol in byte mode, about 45% bigger, and a
//! 60-shot run down to one pixel a module.
//!
//! The encoder is Project Nayuki's `qrcodegen` (MIT), the reference
//! implementation: error correction from Low up, raised to the strongest
//! level that still fits the smallest version (`boost_ecl`), mask chosen by
//! the standard's penalty score. This module only decides where the symbol
//! goes on the buffer, and at what whole scale.
//!
//! # Where it goes
//!
//! ```text
//!   +----------------------------------------------+
//!   |          SCAN IT WITH ANOTHER PHONE          |  TOP
//!   |              . . . . . . . . . .             |  quiet zone
//!   |              .  #### # #  ####  .            |
//!   |              .  #  #  ##  #  #  .            |  the symbol,
//!   |              .  ####  # # ####  .            |  `scale` pixels
//!   |              .   # ## #  ## #   .            |  a module
//!   |              .  #### # # ## #   .            |
//!   |              . . . . . . . . . .             |  quiet zone
//!   | COPY THE TEXT THERE, THEN REPLAYS > PASTE CODE |  BOTTOM
//!   |                 TAP TO CLOSE                 |
//!   +----------------------------------------------+
//! ```
//!
//! The whole screen is the light ground, so the quiet zone is light by
//! construction; the room left for the symbol keeps the captions outside
//! it. The scale is the largest whole number of pixels a module at which
//! the symbol and its quiet zone fit that room, never a fraction: every
//! module is the same square of pixels, as every sprite is (DESIGN §5.1).
//! A code too long to fit at one pixel a module is not shown (`place` is
//! `None`) and the game says so; COPY CODE still works for it.

use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};

/// Light modules round the symbol, the standard's quiet zone.
pub const QUIET: i32 = 4;
/// Pixels above the room for the symbol (inside the screen's corner pad):
/// a caption line, 4 rows from the pad, and one blank row under it. The
/// rest of the margin is the quiet zone, inside the room.
pub const TOP: i32 = 10;
/// Pixels below it: one blank row, then two caption lines 8 rows apart,
/// the last 4 rows from the pad.
pub const BOTTOM: i32 = 18;

/// A QR symbol: `size` by `size` modules, dark or light.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Qr {
    size: i32,
    dark: Vec<bool>,
}

impl Qr {
    /// `text` as a symbol, or `None` past what version 40 holds (4,296
    /// alphanumeric characters at Low, more than `MAX_CODE_CHARS`).
    pub fn encode(text: &str) -> Option<Qr> {
        let segments = QrSegment::make_segments(text);
        let code = QrCode::encode_segments_advanced(
            &segments,
            QrCodeEcc::Low,
            Version::MIN,
            Version::MAX,
            None,
            true,
        )
        .ok()?;
        let size = code.size();
        let dark = (0..size)
            .flat_map(|y| (0..size).map(move |x| (x, y)))
            .map(|(x, y)| code.get_module(x, y))
            .collect();
        Some(Qr { size, dark })
    }

    /// Modules a side.
    pub fn size(&self) -> i32 {
        self.size
    }

    /// Whether the module at `(x, y)` is dark. Off the symbol is light,
    /// as the quiet zone is.
    pub fn dark(&self, x: i32, y: i32) -> bool {
        (0..self.size).contains(&x)
            && (0..self.size).contains(&y)
            && self.dark[(y * self.size + x) as usize]
    }
}

/// Where a symbol is drawn: its top-left module's corner, and the pixels a
/// module.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Placed {
    pub x: i32,
    pub y: i32,
    pub scale: i32,
}

impl Placed {
    /// The symbol's side in pixels, without its quiet zone.
    pub fn side(&self, size: i32) -> i32 {
        size * self.scale
    }
}

/// Where a `size`-module symbol goes on a `w` by `h` buffer whose top and
/// bottom `pad` rows are the screen's corners (`Display::corner_pad`): the
/// largest whole scale at which it and its quiet zone fit between the
/// captions, centred there. `None` when even one pixel a module is too big.
pub fn place(size: i32, w: i32, h: i32, pad: i32) -> Option<Placed> {
    let room_h = h - 2 * pad - TOP - BOTTOM;
    let span = size + 2 * QUIET;
    let scale = room_h.min(w) / span;
    if size <= 0 || scale < 1 {
        return None;
    }
    let side = size * scale;
    Some(Placed {
        x: (w - side) / 2,
        y: pad + TOP + (room_h - side) / 2,
        scale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The symbol as a grey image, light ground and a margin round it, and
    /// read back by an independent decoder (`rqrr`, a port of quirc).
    fn read(qr: &Qr, scale: i32) -> String {
        let side = (qr.size() + 2 * QUIET) * scale;
        let img =
            rqrr::PreparedImage::prepare_from_greyscale(side as usize, side as usize, |x, y| {
                let (mx, my) = (x as i32 / scale - QUIET, y as i32 / scale - QUIET);
                if qr.dark(mx, my) {
                    0
                } else {
                    255
                }
            });
        let mut img = img;
        let grids = img.detect_grids();
        assert_eq!(grids.len(), 1, "one symbol");
        grids[0].decode().expect("decodes").1
    }

    #[test]
    fn a_replay_code_reads_back_as_itself() {
        // The size of a 60-shot run's code: a version 10 symbol.
        let code = format!("SR{}", "0123456789ABCDEFGHJKMNPQRSTVWXYZ".repeat(11));
        let qr = Qr::encode(&code).unwrap();
        assert_eq!(qr.size(), 57, "version 10");
        assert_eq!(read(&qr, 1), code);
        assert_eq!(read(&qr, 3), code);
    }

    #[test]
    fn off_the_symbol_is_light() {
        let qr = Qr::encode("SR0").unwrap();
        let n = qr.size();
        for (x, y) in [(-1, 0), (0, -1), (n, 0), (0, n), (-5, -5), (n + 3, n + 3)] {
            assert!(!qr.dark(x, y), "({x}, {y})");
        }
        // The finder pattern's corner module is dark.
        assert!(qr.dark(0, 0));
    }

    #[test]
    fn past_version_40_there_is_no_symbol() {
        assert!(Qr::encode(&"7".repeat(4296 * 2)).is_none());
        assert!(Qr::encode(&"Z".repeat(4296)).is_some());
    }

    #[test]
    fn the_scale_is_whole_and_the_symbol_sits_between_the_captions() {
        for (w, h) in [(320, 180), (400, 180), (320, 216), (400, 216)] {
            for pad in [0, 6, 10] {
                for version in 1..=40 {
                    let size = 17 + 4 * version;
                    let Some(p) = place(size, w, h, pad) else {
                        // Too big even at one pixel a module.
                        assert!(size + 2 * QUIET > h - 2 * pad - TOP - BOTTOM);
                        continue;
                    };
                    let side = p.side(size);
                    let quiet = QUIET * p.scale;
                    assert!(p.y - quiet >= pad + TOP, "{w}x{h} pad {pad} v{version}");
                    assert!(p.y + side + quiet <= h - pad - BOTTOM);
                    assert!(p.x - quiet >= 0 && p.x + side + quiet <= w);
                    // The largest whole scale: one more would not fit.
                    let bigger = (size + 2 * QUIET) * (p.scale + 1);
                    assert!(bigger > h - 2 * pad - TOP - BOTTOM);
                }
            }
        }
    }

    #[test]
    fn a_long_run_fits_a_phone_at_two_pixels_a_module() {
        // 180 rows, a phone's rounded corners (6 today, 10 at the most
        // the tests try): version 10, about 350 characters, gets two
        // pixels a module.
        for pad in [0, 6, 10] {
            assert_eq!(place(57, 320, 180, pad).unwrap().scale, 2, "pad {pad}");
        }
        assert_eq!(place(0, 400, 180, 6), None);
    }

    /// The longest code a phone shows: at 180 rows with the deepest corner
    /// pad tested elsewhere (10), every code up to 1,800 characters (a run
    /// of some 300 shots) fits at one pixel a module or more.
    #[test]
    fn a_phone_shows_codes_up_to_1800_characters() {
        let fits = |n: usize| {
            let qr = Qr::encode(&format!("SR{}", "Z".repeat(n - 2))).unwrap();
            place(qr.size(), 320, 180, 10).is_some()
        };
        assert!(fits(1800));
        assert!(!fits(2600));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// Any text in a share code's alphabet, at any length a symbol
        /// that fits a phone holds, reads back as itself.
        #[test]
        fn any_code_reads_back(code in "SR[0-9A-HJKMNP-TV-Z]{0,600}", scale in 1i32..3) {
            let qr = Qr::encode(&code).unwrap();
            prop_assert_eq!(read(&qr, scale), code);
        }
    }
}
