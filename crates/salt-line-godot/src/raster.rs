//! Software painter with logical world coordinates and optional 4x source art.
//!
//! The native canvas remains the palette snapshot/fallback path. Detailed
//! canvases retain the same logical bounds but store four display pixels per
//! unit. Logical writes fill blocks; source sprites copy their actual pixels.
//! Terrain masks and material selection always come from the heightfield.
//! Barrel rotations and source resampling happen offline. The engine composites
//! detailed frames flat, preserving painter order and per-pixel arc blending.

use godot::builtin::PackedByteArray;
use salt_line_sim::rng::mix64;
use salt_line_sim::run::Screen;
use salt_line_sim::terrain::{Heightfield, Material, ROCK_DEPTH, SAND_DEPTH};
use salt_line_sim::SCREEN_H;

use crate::font;
use crate::palette::{slot, Palette, Rgba};
use crate::strips::{self, STRIPS};

/// Source-art soil samples, ordered sand, rock, bedrock.
const DETAIL_SOIL: &[u8; 3 * 64 * 64 * 4] = include_bytes!("../../../art/detail/soil.rgba");

/// 4x4 Bayer matrix: the values 0 to 15 laid out so that any threshold
/// switches on pixels spread as evenly as possible. The only dithering in
/// the game is the sky gradient and the material transition band — DESIGN
/// §5.2 is explicit that dithering everything is the other common low-res
/// failure.
pub const BAYER: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// The dither threshold for buffer or world pixel `(x, y)`, strictly between
/// 0 and 1 (1/32 to 31/32). A blend fraction above it takes the second
/// colour.
#[inline]
fn bayer(x: i32, y: i32) -> f64 {
    let bx = x.rem_euclid(4) as usize;
    let by = y.rem_euclid(4) as usize;
    (BAYER[by][bx] as f64 + 0.5) / 16.0
}

/// The colour a shot's own marks are drawn in (the shell head, the
/// landing mark, the muzzle and impact flashes), and an optional backing
/// colour drawn one pixel around them first. A run draws them in the alert
/// colour with no backing; local versus draws them in the shooter's colour
/// on a dark backing, since the right player's colour is the sky's own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ink {
    pub colour: Rgba,
    pub backing: Option<Rgba>,
}

impl Ink {
    /// `colour` with no backing.
    pub fn plain(colour: Rgba) -> Ink {
        Ink {
            colour,
            backing: None,
        }
    }
}

/// An RGBA8 backing image with logical layout bounds.
///
/// **Adding a way to write pixels.** Every write must go through
/// [`Canvas::mark`] (the clear, the strip comparison and the kept strips
/// all rest on it), and through [`Canvas::writing`]: a probed frame must
/// fold into each strip's hash everything that decides the pixels written
/// there instead of writing them, and a clipped one must write only within
/// its strips (see "kept strips" below, and `put_detail` for the shape). A
/// write that cannot do both calls [`Canvas::lose`] first. The proptest
/// `a_kept_canvas_is_the_canvas_drawn_afresh` should learn the new call.
pub struct Canvas {
    /// Width in buffer pixels.
    pub w: i32,
    /// Height in buffer pixels.
    pub h: i32,
    /// Physical pixels, row by row, four bytes each; `pixel_w() * pixel_h()`.
    px: Vec<u8>,
    scale: i32,
    /// Which of [`BANDS`] row bands of display rows have been written since
    /// the canvas was last all transparent, bit `b` for band `b`. Every
    /// band not marked is wholly transparent, so [`Canvas::clear`] clears
    /// only the marked ones and [`Canvas::touched`] can vouch for the rest.
    dirty: u64,
    /// For each display row, the column tiles it has been written in since
    /// the canvas was last all transparent: every pixel of the row outside
    /// them is transparent black too, so a clear and the strip comparison
    /// (`strips::Shadow`) need look only within them.
    cols: Vec<Written>,
    /// The strip (`strips::rows`) each display row is in, and each strip's
    /// rows: looked up for every call a hashing or clipped pass carries
    /// out, rather than worked out with three divisions a time.
    strip_at: Vec<u8>,
    strip_rows: [(i32, i32); STRIPS],
    /// How drawing calls are carried out: see [`Canvas::probe`].
    pass: Pass,
    /// While probing, the running hash of the calls that reach each strip.
    probe: [u64; STRIPS],
    /// In a pass that hashes, whether the frame has cleared the canvas:
    /// only then do its calls alone say what the frame holds (`writing`).
    cleared: bool,
    /// In a pass that hashes, a call came that cannot be folded: the
    /// hashes are lost (and a dry pass's frame must be drawn as ever).
    lost: bool,
    /// Where `row_mut` lets a probed frame write.
    scratch: Vec<u8>,
    /// Whether the last frame changed more than [`BUSY_ABOVE`] strips: then
    /// the next is drawn whole and hashed as it goes (`Pass::Both`) rather
    /// than probed first, since a probe that finds most strips changed is
    /// work on top of the frame's own. The landing shake used to change
    /// every strip for a dozen frames running; a sprite's clear rows no
    /// longer count.
    busy: bool,
    /// For a `Pass::Both` frame: whether the hashes it started from were
    /// good, so that the strips it changed can be told.
    kept_was_ok: bool,
    /// The hash of the calls that drew what each strip holds, and whether
    /// that is still so: any write outside a clipped pass ends it.
    kept: [u64; STRIPS],
    kept_ok: bool,
    /// The strips whose pixels may have changed since
    /// [`Canvas::take_redrawn`] last asked, bit `i` for strip `i`, or
    /// (`redrawn_all`) possibly any of them: every write outside a frame
    /// begun with [`Canvas::probe`] counts as any.
    redrawn: u16,
    redrawn_all: bool,
    /// While a frame is hashed, strips where an opaque write has touched
    /// inset `k` of the frame's border (bit `i` of `insets[k]` for strip
    /// `i`). Inset 0 is the edge itself, then one and two buffer pixels in.
    /// A border punch folds into a strip only when it would erase something
    /// there. Reset when the hashes are.
    insets: [u16; 3],
}

/// How a [`Canvas`] carries out drawing calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    /// Each call writes its pixels: the only pass most canvases know.
    Draw,
    /// No call writes. Each is folded into the hash of every strip
    /// (`strips::rows`) it would write in.
    Probe,
    /// Each call writes only its rows within the strips of this mask, bit
    /// `i` for strip `i`.
    Clip(u16),
    /// Each call writes its pixels and is folded too: one pass that leaves
    /// the strips' hashes known, for a frame expected to change most of
    /// them (a probe first would be work thrown away).
    Both,
}

impl Pass {
    /// Whether calls are folded into the strips' hashes: probing, drawing
    /// and hashing at once, and in debug builds clipped too, to check that
    /// the frame drawn is the frame probed (`Canvas::kept`).
    #[inline]
    fn folds(self) -> bool {
        matches!(self, Pass::Probe | Pass::Both)
            || (cfg!(debug_assertions) && matches!(self, Pass::Clip(_)))
    }
}

/// What a probe of a frame found ([`Canvas::probed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probed {
    /// The frame wrote before clearing the canvas, or overwrote all of it
    /// (`fill`, `copy_from`), so from there the pass drew it for real: it
    /// is done. Every flat frame. (Also a frame drawn whole and hashed as
    /// it went whose hashes were lost: it is drawn all the same.)
    Drawn,
    /// After clearing, the frame made a call the probe cannot stand in for
    /// (`row_mut`, `copy_columns`), and nothing was written. Draw it, as
    /// ever.
    Lost,
    /// Only the strips of this mask (bit `i` for strip `i`) would come out
    /// different from what the canvas holds. If any, draw the frame again
    /// (only those strips are cleared and written), then call
    /// [`Canvas::kept`].
    Strips(u16),
    /// The pass was not a dry one: the frame before changed most strips,
    /// or what the canvas held was not known, so this frame was drawn whole
    /// and hashed as it went. It is done; the strips of this mask came out
    /// different.
    Redrawn(u16),
}

/// Every strip.
pub const ALL_STRIPS: u16 = (1 << STRIPS) - 1;

/// A frame that changed more strips than this is taken as a sign that the
/// next will too: see `Canvas::busy`.
const BUSY_ABOVE: u32 = STRIPS as u32 / 2;

/// Where every strip's hash starts: no call yet.
const PROBE_SEED: u64 = 0x5A17_11E5_0FF5_E7ED;

/// `h` with one more word folded in. For a given `h` no two words give the
/// same result, so two runs of calls that differ in one word never hash
/// alike, and any other two do only by a 64-bit accident.
#[inline]
fn fold(h: u64, word: u64) -> u64 {
    let h = (h ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^ (h >> 29)
}

/// `h` with `bytes` folded in, eight at a time. The caller folds their
/// count in first (as columns).
#[inline]
fn fold_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    let (words, rest) = bytes.as_chunks::<8>();
    for w in words {
        h = fold(h, u64::from_le_bytes(*w));
    }
    if !rest.is_empty() {
        let mut last = [0u8; 8];
        last[..rest.len()].copy_from_slice(rest);
        h = fold(h, u64::from_le_bytes(last));
    }
    h
}

/// Two coordinates as one word.
#[inline]
fn pair(a: i32, b: i32) -> u64 {
    (a as u32 as u64) << 32 | b as u32 as u64
}

/// The first word of a call's record in a strip's hash: its kind, and the
/// display rows `y0..y1` (within the buffer) it is told for. The kind comes
/// first and settles, with the words after it, how many words the record
/// has, so a run of records can be read only one way: two frames hash
/// alike only if they make the same calls, or by a 64-bit accident.
#[inline]
fn head(kind: u64, y0: i32, y1: i32) -> u64 {
    kind << 56 | pair(y0, y1)
}

/// A colour as one word.
#[inline]
fn colour(c: Rgba) -> u64 {
    u32::from_le_bytes(c) as u64
}

/// The kinds of record. A fill is followed by its columns and colour; a
/// row of pixels or of a sprite by its columns, then that many pixels'
/// bytes; a whole row of a sprite's art by its columns, then the row's
/// hash (`Sprite::row_hash`); a blend by its column and scale, its colour,
/// its alpha, then what is beneath each of its pixels in the strip; a
/// punch of the border by which insets, one word.
const FILLED: u64 = 1;
const PIXELS: u64 = 2;
const SPRITE: u64 = 3;
const SPRITE_FLIPPED: u64 = 4;
const BLENDED: u64 = 5;
const SPRITE_ROW: u64 = 6;
const SPRITE_ROW_FLIPPED: u64 = 7;
const PUNCH: u64 = 8;

/// How many buffer pixels of the frame's edge count as its border. A
/// collapse's outline sits on the middle one; a hit's flash uses all three.
const BORDER: i32 = 3;

/// Whether `bytes` holds an opaque pixel. RGBA8, length a multiple of 4.
#[inline]
fn any_opaque(bytes: &[u8]) -> bool {
    bytes.as_chunks::<4>().0.iter().any(|p| p[3] != 0)
}

/// The columns of one display row that may hold paint, as a mask of column
/// tiles: bit `t` for display columns `t * tw..(t + 1) * tw`, where `tw` is
/// [`Written::tile_w`] of the row's width. A mask means something only with
/// the width it was made for: `strips::Shadow` reads the canvas's masks
/// with its own width, which is the canvas's `pixel_w` (it is reset on any
/// resize). These tiles are not `strips::Shadow::tiles`, the coarser grid
/// of 32 per strip that says which parts of an uploaded strip are drawn.
///
/// One span from the leftmost write to the rightmost was coarser: the HUD
/// draws at both ends of a row, so on a Galaxy A16 the span covered about
/// three times the tiles that held paint, and the clear and the strip
/// comparison read all of it every frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Written(u64);

impl Written {
    /// No column written.
    pub const NONE: Written = Written(0);

    /// Width in display columns of a tile of a row `pw` wide: at most 64
    /// tiles a row, none narrower than 8 columns, and a power of two, so
    /// that finding a column's tile is a shift, not a division: the ground
    /// is drawn a pixel at a time, each one marked.
    #[inline]
    pub fn tile_w(pw: i32) -> i32 {
        1 << Self::tile_shift(pw)
    }

    /// [`tile_w`](Self::tile_w) as a power of two: its exponent.
    #[inline]
    fn tile_shift(pw: i32) -> u32 {
        (((pw + 63) / 64).max(8) as u32)
            .next_power_of_two()
            .trailing_zeros()
    }

    /// The tiles covering display columns `x0..x1` of a row `pw` wide.
    #[inline]
    pub fn span(pw: i32, x0: i32, x1: i32) -> Written {
        let (x0, x1) = (x0.max(0), x1.min(pw));
        if x1 <= x0 {
            return Written::NONE;
        }
        let shift = Self::tile_shift(pw);
        let (t0, t1) = (x0 >> shift, (x1 - 1) >> shift);
        Written((u64::MAX >> (63 - t1)) & (u64::MAX << t0))
    }

    /// Every column of a row `pw` wide.
    pub fn all(pw: i32) -> Written {
        Self::span(pw, 0, pw)
    }

    #[inline]
    pub fn union(self, other: Written) -> Written {
        Written(self.0 | other.0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether display column `x` of a row `pw` wide is within.
    #[cfg(test)]
    pub fn contains(self, pw: i32, x: i32) -> bool {
        (0..pw).contains(&x) && self.0 & (1 << (x / Self::tile_w(pw))) != 0
    }

    /// The written columns of a row `pw` wide as runs `x0..x1`, adjacent
    /// tiles joined, left to right.
    #[inline]
    pub fn runs(self, pw: i32) -> impl Iterator<Item = (i32, i32)> {
        let tw = Self::tile_w(pw);
        let mut bits = self.0;
        std::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let t0 = bits.trailing_zeros();
            let t1 = t0 + (bits >> t0).trailing_ones();
            bits &= u64::MAX.checked_shl(t1).unwrap_or(0);
            Some((t0 as i32 * tw, (t1 as i32 * tw).min(pw)))
        })
    }
}

/// How many row bands [`Canvas`] tracks writes in.
const BANDS: i32 = 64;

impl Canvas {
    /// A transparent buffer of `w` by `h` buffer pixels, at least 1 by 1.
    pub fn new(w: i32, h: i32) -> Self {
        let (w, h) = (w.max(1), h.max(1));
        let mut canvas = Canvas {
            w,
            h,
            px: vec![0; (w * h * 4) as usize],
            scale: 1,
            dirty: 0,
            cols: vec![Written::NONE; h as usize],
            strip_at: Vec::new(),
            strip_rows: [(0, 0); STRIPS],
            pass: Pass::Draw,
            probe: [PROBE_SEED; STRIPS],
            cleared: false,
            lost: false,
            scratch: Vec::new(),
            busy: false,
            kept_was_ok: false,
            kept: [PROBE_SEED; STRIPS],
            kept_ok: false,
            redrawn: 0,
            redrawn_all: true,
            insets: [0; 3],
        };
        canvas.lay_strips();
        canvas
    }

    /// Artwork pixels per logical world unit. Coordinates and hit geometry
    /// remain logical; only the backing image changes resolution.
    pub fn detailed(w: i32, h: i32) -> Self {
        let mut canvas = Self::new(w, h);
        canvas.scale = 4;
        canvas.px = vec![0; (canvas.pixel_w() * canvas.pixel_h() * 4) as usize];
        canvas.cols = vec![Written::NONE; canvas.pixel_h() as usize];
        canvas.lay_strips();
        canvas
    }

    pub fn scale(&self) -> i32 {
        self.scale
    }
    pub fn pixel_w(&self) -> i32 {
        self.w * self.scale
    }
    pub fn pixel_h(&self) -> i32 {
        self.h * self.scale
    }

    /// The row band display row `py` is in.
    #[inline]
    fn band(&self, py: i32) -> i32 {
        py * BANDS / self.pixel_h()
    }

    /// The first display row of band `b` (the buffer's height for `BANDS`).
    fn band_start(&self, b: i32) -> i32 {
        (b * self.pixel_h() + BANDS - 1) / BANDS
    }

    /// Note a write to display columns `px0..px1` of display rows
    /// `py0..py1` (within the buffer).
    #[inline]
    fn mark(&mut self, px0: i32, px1: i32, py0: i32, py1: i32) {
        // Every write comes through here, so no write can leave the kept
        // hashes vouching for pixels they did not draw; a pass that knows
        // what it drew says so again when it is done (`kept`, `probed`).
        self.kept_ok = false;
        if self.pass == Pass::Draw {
            self.redrawn_all = true;
        }
        let (b0, b1) = (self.band(py0), self.band(py1 - 1));
        let span = Written::span(self.pixel_w(), px0, px1);
        for cols in &mut self.cols[py0 as usize..py1 as usize] {
            *cols = cols.union(span);
        }
        self.dirty |= (u64::MAX >> (63 - b1)) & (u64::MAX << b0);
    }

    /// The display columns of row `py` that may have been written since
    /// the canvas was last all transparent; every pixel of the row outside
    /// them is transparent black. Empty for a row not written, or one off
    /// the buffer.
    #[inline]
    pub fn written(&self, py: i32) -> Written {
        self.cols.get(py as usize).copied().unwrap_or(Written::NONE)
    }

    /// Whether any of display rows `py0..py1` may have been written since
    /// the canvas was last all transparent. False means every pixel in them
    /// is transparent black.
    pub fn touched(&self, py0: i32, py1: i32) -> bool {
        let (py0, py1) = (py0.max(0), py1.min(self.pixel_h()));
        if py1 <= py0 {
            return false;
        }
        let (b0, b1) = (self.band(py0), self.band(py1 - 1));
        self.dirty & (u64::MAX >> (63 - b1)) & (u64::MAX << b0) != 0
    }

    /// Write a display pixel without changing the logical drawing grid.
    pub fn put_detail(&mut self, x: i32, y: i32, c: Rgba) {
        if x < 0 || y < 0 || x >= self.pixel_w() || y >= self.pixel_h() {
            return;
        }
        let pass = self.writing();
        if pass.folds() {
            // One pixel is a fill of one pixel, and is told the same.
            self.fold_rows(FILLED, y, y + 1, &[pair(x, x + 1), colour(c)]);
            // A later punch only hears about pixels that were painted.
            // `fill_detail` notes its own; this write does not go through it.
            if c != [0, 0, 0, 0] {
                self.note_display_pixel(x, y);
            }
        }
        match pass {
            Pass::Probe => return,
            Pass::Clip(mask) if mask & (1 << self.strip_of(y)) == 0 => return,
            Pass::Draw | Pass::Both | Pass::Clip(_) => {}
        }
        self.mark(x, x + 1, y, y + 1);
        let i = ((y * self.pixel_w() + x) * 4) as usize;
        self.px[i..i + 4].copy_from_slice(&c);
    }

    /// Paint display pixels `x..` of row `y` from `rgba`, packed RGBA8, as
    /// a [`Canvas::put_detail`] of each pixel left to right would.
    ///
    /// On a plain drawing pass, with the whole run on the buffer, that is
    /// one bounds check, one dirty mark and one copy for the run, which is
    /// what makes a detailed ground layer affordable: a world of it is
    /// millions of pixels, redrawn whole on every new screen. Any other pass
    /// folds or clips pixel by pixel, so it goes through `put_detail`.
    pub fn put_detail_row(&mut self, x: i32, y: i32, rgba: &[u8]) {
        debug_assert_eq!(rgba.len() % 4, 0, "a row of whole pixels");
        let n = (rgba.len() / 4) as i32;
        if self.pass == Pass::Draw
            && x >= 0
            && y >= 0
            && x + n <= self.pixel_w()
            && y < self.pixel_h()
        {
            if n > 0 {
                self.mark(x, x + n, y, y + 1);
                let i = ((y * self.pixel_w() + x) * 4) as usize;
                self.px[i..i + rgba.len()].copy_from_slice(rgba);
            }
            return;
        }
        for (k, &c) in rgba.as_chunks::<4>().0.iter().enumerate() {
            self.put_detail(x + k as i32, y, c);
        }
    }

    /// Paint a display-pixel rectangle from tightly packed RGBA8.
    ///
    /// `rgba` is `w` by `h`, row by row. A source pixel with alpha 0 is left
    /// alone, so a scaled plate can skip the samples its sprite skips. The
    /// rectangle is clipped to the buffer. One dirty mark covers whatever of
    /// it landed inside, which is what a later strip upload consults.
    pub fn blit_rgba(&mut self, x: i32, y: i32, w: i32, h: i32, rgba: &[u8]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let expect = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4));
        assert_eq!(Some(rgba.len()), expect, "blit_rgba byte count");
        let (pw, ph) = (self.pixel_w(), self.pixel_h());
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(pw);
        let y1 = (y + h).min(ph);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let src_stride = w as usize * 4;
        let src_x = (x0 - x) as usize;
        let count = (x1 - x0) as usize;
        let pass = self.writing();
        if pass.folds() {
            for row in y0..y1 {
                let src_off = (row - y) as usize * src_stride + src_x * 4;
                let bytes = &rgba[src_off..src_off + count * 4];
                // A row of nothing but transparent pixels is not drawn
                // (`blit_rgba_rows` skips it), so it is not folded: moving
                // it must not redraw a strip it never paints.
                if !any_opaque(bytes) {
                    continue;
                }
                let i = self.strip_of(row);
                let h = fold(self.probe[i], head(PIXELS, row, row + 1));
                let h = fold(h, pair(x0, x1));
                self.probe[i] = fold_bytes(h, bytes);
                self.note_opaque_run(x0, row, bytes);
            }
        }
        match pass {
            Pass::Draw | Pass::Both => self.blit_rgba_rows(x, y, w, x0, x1, y0, y1, rgba),
            Pass::Probe => {}
            Pass::Clip(mask) => {
                let (spans, n) = self.clip_rows(mask, y0, y1);
                for &(a, b) in &spans[..n] {
                    self.blit_rgba_rows(x, y, w, x0, x1, a, b, rgba);
                }
            }
        }
    }

    /// [`blit_rgba`](Self::blit_rgba)'s rows `y0..y1`, already clipped.
    #[allow(clippy::too_many_arguments)]
    fn blit_rgba_rows(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        x0: i32,
        x1: i32,
        y0: i32,
        y1: i32,
        rgba: &[u8],
    ) {
        let dst_stride = self.pixel_w() as usize * 4;
        let src_stride = w as usize * 4;
        let src_x = (x0 - x) as usize;
        let count = (x1 - x0) as usize;
        for row in y0..y1 {
            let src_off = (row - y) as usize * src_stride + src_x * 4;
            let src = &rgba[src_off..src_off + count * 4];
            // A clear row is not paint. Marking it would make a two-pixel
            // move dirty a strip whose pixels did not change.
            if !any_opaque(src) {
                continue;
            }
            self.mark(x0, x1, row, row + 1);
            let dst_off = row as usize * dst_stride + x0 as usize * 4;
            if src.iter().skip(3).step_by(4).all(|&a| a != 0) {
                self.px[dst_off..dst_off + count * 4].copy_from_slice(src);
            } else {
                for col in 0..count {
                    let s = col * 4;
                    if src[s + 3] == 0 {
                        continue;
                    }
                    let d = dst_off + s;
                    self.px[d..d + 4].copy_from_slice(&src[s..s + 4]);
                }
            }
        }
    }

    /// Copy display columns `src_x..src_x + w` of every row of `src` over
    /// display columns `dst_x..` of this canvas. Both must be the same
    /// height in display pixels, and the columns within both.
    pub fn copy_columns(&mut self, src: &Canvas, src_x: i32, dst_x: i32, w: i32) {
        assert_eq!(
            self.pixel_h(),
            src.pixel_h(),
            "copy_columns between heights"
        );
        assert!(src_x >= 0 && dst_x >= 0 && w >= 0);
        assert!(src_x + w <= src.pixel_w() && dst_x + w <= self.pixel_w());
        if w == 0 || self.lose() {
            return;
        }
        self.mark(dst_x, dst_x + w, 0, self.pixel_h());
        let (ds, ss) = (self.pixel_w() as usize * 4, src.pixel_w() as usize * 4);
        let (sx, dx, n) = (src_x as usize * 4, dst_x as usize * 4, w as usize * 4);
        for y in 0..self.pixel_h() as usize {
            self.px[y * ds + dx..y * ds + dx + n]
                .copy_from_slice(&src.px[y * ss + sx..y * ss + sx + n]);
        }
    }

    /// Display row `py` (within the buffer) as RGBA8 bytes, to write whole.
    pub fn row_mut(&mut self, py: i32) -> &mut [u8] {
        let stride = self.pixel_w() as usize * 4;
        if self.lose() {
            // Probing: somewhere to write that is not the canvas.
            self.scratch.clear();
            self.scratch.resize(stride, 0);
            return &mut self.scratch;
        }
        self.mark(0, self.pixel_w(), py, py + 1);
        &mut self.px[py as usize * stride..(py as usize + 1) * stride]
    }

    /// Fill display columns `px0..px1` of display rows `py0..py1` with
    /// `c`, clipped to the buffer.
    fn fill_detail(&mut self, px0: i32, py0: i32, px1: i32, py1: i32, c: Rgba) {
        let (px0, px1) = (px0.max(0), px1.min(self.pixel_w()));
        let (py0, py1) = (py0.max(0), py1.min(self.pixel_h()));
        if px1 <= px0 || py1 <= py0 {
            return;
        }
        let pass = self.writing();
        if pass.folds() {
            self.fold_rows(FILLED, py0, py1, &[pair(px0, px1), colour(c)]);
            // Anything but transparent black: the punch erases whatever
            // is not, whatever its alpha (as `put_detail` notes).
            if c != [0, 0, 0, 0] {
                self.note_opaque_display_rect(px0, px1, py0, py1);
            }
        }
        match pass {
            Pass::Draw | Pass::Both => self.fill_rows(px0, px1, py0, py1, c),
            Pass::Probe => {}
            Pass::Clip(mask) => {
                let (spans, n) = self.clip_rows(mask, py0, py1);
                for &(a, b) in &spans[..n] {
                    self.fill_rows(px0, px1, a, b, c);
                }
            }
        }
    }

    /// [`fill_detail`](Self::fill_detail), already clipped.
    #[inline]
    fn fill_rows(&mut self, px0: i32, px1: i32, py0: i32, py1: i32, c: Rgba) {
        self.mark(px0, px1, py0, py1);
        let stride = self.pixel_w() as usize * 4;
        for y in py0 as usize..py1 as usize {
            let row = &mut self.px[y * stride + px0 as usize * 4..y * stride + px1 as usize * 4];
            for p in row.as_chunks_mut::<4>().0 {
                *p = c;
            }
        }
    }

    /// Change size, clearing the buffer only if the size actually changed.
    pub fn resize(&mut self, w: i32, h: i32) {
        let (w, h) = (w.max(1), h.max(1));
        if w != self.w || h != self.h {
            self.w = w;
            self.h = h;
            self.px = vec![0; (self.pixel_w() * self.pixel_h() * 4) as usize];
            self.dirty = 0;
            self.cols = vec![Written::NONE; self.pixel_h() as usize];
            self.lay_strips();
            self.lose();
        }
    }

    /// Every pixel to transparent black, which `Canvas::palette_text`
    /// shows as `.`. Only the row bands written since the last clear
    /// (`dirty`) hold anything else, and only in the columns written
    /// (`cols`), so only those are cleared.
    ///
    /// Probing, nothing is cleared: the strips' hashes start over, as what
    /// the frame holds does. Clipped, only the pass's strips are cleared.
    /// Drawing and hashing at once, both: all is cleared, and the hashes
    /// start over.
    pub fn clear(&mut self) {
        match self.pass {
            Pass::Draw => {
                self.kept_ok = false;
                self.redrawn_all = true;
            }
            Pass::Probe => {
                self.probe = [PROBE_SEED; STRIPS];
                self.insets = [0; 3];
                self.cleared = true;
                return;
            }
            Pass::Clip(mask) => {
                // (Folded again in debug builds, to check against the
                // probe: see `kept`.)
                self.probe = [PROBE_SEED; STRIPS];
                self.insets = [0; 3];
                return self.clear_strips(mask);
            }
            Pass::Both => {
                // A real clear, hashed from here: until the pass ends, the
                // old hashes vouch for nothing.
                self.kept_ok = false;
                self.probe = [PROBE_SEED; STRIPS];
                self.insets = [0; 3];
                self.cleared = true;
            }
        }
        let pw = self.pixel_w();
        let stride = pw as usize * 4;
        let mut bits = self.dirty;
        while bits != 0 {
            let b = bits.trailing_zeros() as i32;
            bits &= bits - 1;
            for y in self.band_start(b) as usize..self.band_start(b + 1) as usize {
                for (x0, x1) in std::mem::take(&mut self.cols[y]).runs(pw) {
                    self.px[y * stride + x0 as usize * 4..y * stride + x1 as usize * 4].fill(0);
                }
            }
        }
        self.dirty = 0;
    }

    pub fn fill(&mut self, c: Rgba) {
        self.overwrite();
        for p in self.px.chunks_exact_mut(c.len()) {
            p.copy_from_slice(&c);
        }
        self.dirty = u64::MAX;
        let pw = self.pixel_w();
        self.cols.fill(Written::all(pw));
    }

    /// Set one pixel. Anything off the buffer is dropped, so every drawing
    /// routine can run partly off the edge without clipping for itself.
    #[inline]
    pub fn put(&mut self, x: i32, y: i32, c: Rgba) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let s = self.scale;
        self.fill_detail(x * s, y * s, (x + 1) * s, (y + 1) * s, c);
    }

    /// Alpha-blended write, for the one translucent mark (the last arc).
    /// `alpha` is 0 (nothing) to 255 (opaque); the result is always opaque,
    /// and its colour is off the palette unless `alpha` is 255.
    ///
    /// A pixel this canvas has not painted (transparent) is blended with
    /// `under(px, py)`, in display pixels (`put_detail`'s coordinates, the
    /// logical ones at scale 1): the colour a layer beneath shows there
    /// (`backdrop::Backdrop::under`). The layered frame leaves the sky and
    /// the ground out of this canvas, so a translucent mark over them needs
    /// their colour to come out as in the flat frame, and to stay opaque:
    /// the overlay's pixels must be fully transparent or fully opaque. This
    /// is the only blending write, so there is no way to blend without
    /// saying what is beneath.
    #[inline]
    pub fn put_blend_on(
        &mut self,
        x: i32,
        y: i32,
        c: Rgba,
        alpha: u8,
        under: impl Fn(i32, i32) -> Rgba,
    ) {
        if alpha == 255 {
            return self.put(x, y, c);
        }
        if x < 0 || y < 0 || x >= self.w || y >= self.h || alpha == 0 {
            return;
        }
        let s = self.scale;
        let pass = self.writing();
        if pass.folds() {
            // What it writes depends on what the frame has painted there,
            // which the calls before it (folded already) decide, and on
            // what is beneath, folded here.
            self.fold_rows(
                BLENDED,
                y * s,
                (y + 1) * s,
                &[pair(x, s), colour(c), alpha as u64],
            );
            for py in y * s..(y + 1) * s {
                let i = self.strip_of(py);
                for px in x * s..(x + 1) * s {
                    self.probe[i] = fold(self.probe[i], colour(under(px, py)));
                }
            }
            // The blend writes an opaque pixel, so a later punch of the
            // border has to know it was there.
            self.note_opaque_display_rect(x * s, (x + 1) * s, y * s, (y + 1) * s);
        }
        match pass {
            Pass::Draw | Pass::Both => self.blend_rows(x, c, alpha, &under, y * s, (y + 1) * s),
            Pass::Probe => {}
            Pass::Clip(mask) => {
                let (spans, n) = self.clip_rows(mask, y * s, (y + 1) * s);
                for &(a, b) in &spans[..n] {
                    self.blend_rows(x, c, alpha, &under, a, b);
                }
            }
        }
    }

    /// [`put_blend_on`](Self::put_blend_on) for display rows `py0..py1` of
    /// logical column `x`.
    #[inline]
    fn blend_rows(
        &mut self,
        x: i32,
        c: Rgba,
        alpha: u8,
        under: &impl Fn(i32, i32) -> Rgba,
        py0: i32,
        py1: i32,
    ) {
        self.mark(x * self.scale, (x + 1) * self.scale, py0, py1);
        let a = alpha as u32;
        for py in py0..py1 {
            for dx in 0..self.scale {
                let px = x * self.scale + dx;
                let i = ((py * self.pixel_w() + px) * 4) as usize;
                if self.px[i + 3] == 0 {
                    let u = under(px, py);
                    self.px[i..i + 3].copy_from_slice(&u[..3]);
                }
                for (dst, src) in self.px[i..i + 3].iter_mut().zip(c.iter()) {
                    *dst = ((*src as u32 * a + *dst as u32 * (255 - a)) / 255) as u8;
                }
                self.px[i + 3] = 255;
            }
        }
    }

    /// The pixel at `(x, y)`, transparent if off the buffer or unpainted.
    #[inline]
    pub fn get(&self, x: i32, y: i32) -> Rgba {
        debug_assert!(
            !matches!(self.pass, Pass::Probe | Pass::Clip(_)),
            "a frame read its canvas while probed or clipped"
        );
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return [0; 4];
        }
        let i =
            (((y * self.scale + self.scale / 2) * self.pixel_w() + x * self.scale + self.scale / 2)
                * 4) as usize;
        [self.px[i], self.px[i + 1], self.px[i + 2], self.px[i + 3]]
    }

    /// The display pixel at `(px, py)` (`put_detail`'s coordinates),
    /// transparent if off the buffer or unpainted.
    #[inline]
    pub fn get_detail(&self, px: i32, py: i32) -> Rgba {
        debug_assert!(
            !matches!(self.pass, Pass::Probe | Pass::Clip(_)),
            "a frame read its canvas while probed or clipped"
        );
        if px < 0 || py < 0 || px >= self.pixel_w() || py >= self.pixel_h() {
            return [0; 4];
        }
        let i = ((py * self.pixel_w() + px) * 4) as usize;
        [self.px[i], self.px[i + 1], self.px[i + 2], self.px[i + 3]]
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
        if w <= 0 || h <= 0 {
            return;
        }
        // Clip in buffer pixels first, as `put` would pixel by pixel.
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(self.w), (y + h).min(self.h));
        let s = self.scale;
        self.fill_detail(x0 * s, y0 * s, x1 * s, y1 * s, c);
    }

    pub fn rect_outline(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
        for i in x..x + w {
            self.put(i, y, c);
            self.put(i, y + h - 1, c);
        }
        for j in y..y + h {
            self.put(x, j, c);
            self.put(x + w - 1, j, c);
        }
    }

    /// Clear the frame's border insets in `which` (bit `k` for inset `k`,
    /// 0 on the edge and then one and two buffer pixels in) wherever
    /// something opaque was drawn there, so the outline layer shows
    /// through. Inset `k` is the rectangle outline
    /// `rect_outline(k, k, w - 2k, h - 2k)`.
    ///
    /// Hashed, a strip gets one record — kind [`PUNCH`], then which insets
    /// — only when an earlier opaque write this frame touched that inset
    /// in it. A flash then leaves a strip whose border was already clear
    /// with the hash it had. Drawn, pixels that are already clear are left
    /// alone, and so are their written columns. The same record is folded
    /// on every hashing pass, the clipped one included, so a debug build's
    /// check sees the frame it probed.
    pub(crate) fn punch_border(&mut self, which: u8) {
        let which = which & ((1u8 << BORDER) - 1);
        if which == 0 {
            return;
        }
        let pass = self.writing();
        if pass.folds() {
            let mut hit = 0u16;
            for (k, &inset) in self.insets.iter().enumerate() {
                if which & (1u8 << (k as u32)) != 0 {
                    hit |= inset;
                }
            }
            for i in 0..STRIPS {
                if hit & (1 << i) == 0 {
                    continue;
                }
                let (y0, y1) = self.strip_rows[i];
                let h = fold(self.probe[i], head(PUNCH, y0, y1));
                self.probe[i] = fold(h, which as u64);
            }
        }
        if !matches!(pass, Pass::Probe) {
            self.erase_border(which);
        }
    }

    /// Whether display rectangle `px0..px1`, `py0..py1` meets the border.
    fn span_meets_border(&self, px0: i32, px1: i32, py0: i32, py1: i32) -> bool {
        let m = BORDER * self.scale;
        let (pw, ph) = (self.pixel_w(), self.pixel_h());
        px0 < m || px1 > pw - m || py0 < m || py1 > ph - m
    }

    /// Note an opaque display rectangle for [`punch_border`](Self::punch_border).
    fn note_opaque_display_rect(&mut self, px0: i32, px1: i32, py0: i32, py1: i32) {
        if px1 <= px0 || py1 <= py0 || !self.span_meets_border(px0, px1, py0, py1) {
            return;
        }
        let s = self.scale;
        let (pw, ph) = (self.pixel_w(), self.pixel_h());
        let (px0, px1) = (px0.max(0), px1.min(pw));
        let (py0, py1) = (py0.max(0), py1.min(ph));
        if px1 <= px0 || py1 <= py0 {
            return;
        }
        // Buffer pixels the rectangle covers, the last one included.
        self.note_opaque_buffer_rect(px0 / s, py0 / s, (px1 - 1) / s + 1, (py1 - 1) / s + 1);
    }

    /// `bytes` is a run of RGBA8 starting at display column `x0` of `row`.
    fn note_opaque_run(&mut self, x0: i32, row: i32, bytes: &[u8]) {
        let x1 = x0 + (bytes.len() / 4) as i32;
        if !self.span_meets_border(x0, x1, row, row + 1) {
            return;
        }
        for (n, px) in bytes.as_chunks::<4>().0.iter().enumerate() {
            if px[3] != 0 {
                self.note_display_pixel(x0 + n as i32, row);
            }
        }
    }

    /// Opaque samples of one sprite row. `bytes` is source columns `i0..`
    /// in order; `flipped` mirrors them about a region `w` wide whose
    /// destination left is `dx0`.
    fn note_sprite_row(
        &mut self,
        dx0: i32,
        w: i32,
        i0: i32,
        row: i32,
        bytes: &[u8],
        flipped: bool,
    ) {
        for (n, px) in bytes.as_chunks::<4>().0.iter().enumerate() {
            if px[3] == 0 {
                continue;
            }
            let i = i0 + n as i32;
            let x = if flipped { dx0 + w - 1 - i } else { dx0 + i };
            self.note_display_pixel(x, row);
        }
    }

    fn note_display_pixel(&mut self, px: i32, py: i32) {
        let s = self.scale;
        if px < 0 || py < 0 || px >= self.pixel_w() || py >= self.pixel_h() {
            return;
        }
        self.note_buffer_pixel(px / s, py / s);
    }

    /// Buffer rectangle `x0..x1`, `y0..y1`, opaque throughout. Only the
    /// border of it can meet an inset, so the middle is not walked.
    fn note_opaque_buffer_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        let (bw, bh) = (self.w, self.h);
        let (x0, x1) = (x0.max(0), x1.min(bw));
        let (y0, y1) = (y0.max(0), y1.min(bh));
        let inside = x0 >= BORDER && y0 >= BORDER && x1 <= bw - BORDER && y1 <= bh - BORDER;
        if x1 <= x0 || y1 <= y0 || inside {
            return;
        }
        for by in y0..y1 {
            if by < BORDER || by >= bh - BORDER {
                for bx in x0..x1 {
                    self.note_buffer_pixel(bx, by);
                }
            } else {
                for bx in x0..x1.min(BORDER) {
                    self.note_buffer_pixel(bx, by);
                }
                for bx in x0.max(bw - BORDER)..x1 {
                    self.note_buffer_pixel(bx, by);
                }
            }
        }
    }

    fn note_buffer_pixel(&mut self, bx: i32, by: i32) {
        let (bw, bh) = (self.w, self.h);
        if !(0..bw).contains(&bx) || !(0..bh).contains(&by) {
            return;
        }
        let s = self.scale;
        let strips = self.strips_of_rows(by * s, (by + 1) * s);
        for k in 0..BORDER {
            if bw <= 2 * k || bh <= 2 * k {
                continue;
            }
            let edge_x = bx == k || bx == bw - 1 - k;
            let edge_y = by == k || by == bh - 1 - k;
            let in_x = (k..bw - k).contains(&bx);
            let in_y = (k..bh - k).contains(&by);
            if (edge_y && in_x) || (edge_x && in_y) {
                self.insets[k as usize] |= strips;
            }
        }
    }

    fn strips_of_rows(&self, py0: i32, py1: i32) -> u16 {
        let (py0, py1) = (py0.max(0), py1.min(self.pixel_h()));
        if py1 <= py0 {
            return 0;
        }
        let mut mask = 0u16;
        for i in self.strip_of(py0)..=self.strip_of(py1 - 1) {
            mask |= 1 << i;
        }
        mask
    }

    fn erase_border(&mut self, which: u8) {
        let (bw, bh) = (self.w, self.h);
        for k in 0..BORDER {
            if which & (1u8 << (k as u32)) == 0 || bw <= 2 * k || bh <= 2 * k {
                continue;
            }
            self.erase_buffer_span(k, bw - k, k);
            self.erase_buffer_span(k, bw - k, bh - 1 - k);
            for by in (k + 1)..(bh - k - 1) {
                self.erase_buffer_span(k, k + 1, by);
                self.erase_buffer_span(bw - 1 - k, bw - k, by);
            }
        }
    }

    fn erase_buffer_span(&mut self, bx0: i32, bx1: i32, by: i32) {
        let s = self.scale;
        let (px0, px1) = (bx0 * s, bx1 * s);
        let (py0, py1) = (by * s, (by + 1) * s);
        match self.pass {
            Pass::Clip(mask) => {
                let (spans, n) = self.clip_rows(mask, py0, py1);
                for &(a, b) in &spans[..n] {
                    self.erase_pixels(px0, px1, a, b);
                }
            }
            Pass::Draw | Pass::Both => self.erase_pixels(px0, px1, py0, py1),
            Pass::Probe => {}
        }
    }

    /// Display rectangle to transparent black, and marked written, only
    /// where it was not already.
    fn erase_pixels(&mut self, px0: i32, px1: i32, py0: i32, py1: i32) {
        let stride = self.pixel_w() as usize * 4;
        for py in py0..py1 {
            for px in px0..px1 {
                let i = py as usize * stride + px as usize * 4;
                if self.px[i..i + 4] == [0, 0, 0, 0] {
                    continue;
                }
                self.px[i..i + 4].fill(0);
                self.mark(px, px + 1, py, py + 1);
            }
        }
    }

    pub fn hline(&mut self, x0: i32, x1: i32, y: i32, c: Rgba) {
        for x in x0.min(x1)..=x0.max(x1) {
            self.put(x, y, c);
        }
    }

    pub fn vline(&mut self, x: i32, y0: i32, y1: i32, c: Rgba) {
        for y in y0.min(y1)..=y0.max(y1) {
            self.put(x, y, c);
        }
    }

    /// Dotted vertical line — the Plumb Line guide (DESIGN §4).
    pub fn vline_dotted(&mut self, x: i32, y0: i32, y1: i32, c: Rgba, period: i32) {
        for y in y0.min(y1)..=y0.max(y1) {
            if y.rem_euclid(period) == 0 {
                self.put(x, y, c);
            }
        }
    }

    /// An icon from `icons`, with its digits picking from `colors`. `flip`
    /// mirrors it left to right.
    pub fn icon(&mut self, x: i32, y: i32, rows: &[&str], colors: &[Rgba], flip: bool) {
        for (j, row) in rows.iter().enumerate() {
            let w = row.len() as i32;
            for (i, b) in row.bytes().enumerate() {
                let Some(&c) = b.checked_sub(b'1').and_then(|k| colors.get(k as usize)) else {
                    continue;
                };
                let i = i as i32;
                let dx = if flip { w - 1 - i } else { i };
                self.put(x + dx, y + j as i32, c);
            }
        }
    }

    /// Set every pixel in `points` to `ink`'s colour, after putting its
    /// backing (if any) on their four neighbours, so each mark is ringed in
    /// the backing wherever it is not touching itself.
    pub fn put_inked(&mut self, points: &[(i32, i32)], ink: Ink) {
        if let Some(backing) = ink.backing {
            for &(x, y) in points {
                for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                    self.put(x + dx, y + dy, backing);
                }
            }
        }
        for &(x, y) in points {
            self.put(x, y, ink.colour);
        }
    }

    /// 3x5 text. Returns the x cursor after the string.
    pub fn text_small(&mut self, x: i32, y: i32, s: &str, c: Rgba) -> i32 {
        let mut cx = x;
        for ch in s.chars() {
            if let Some(g) = font::small_glyph(ch) {
                for (j, row) in g.iter().enumerate() {
                    for (i, bit) in row.bytes().enumerate() {
                        if bit == b'1' {
                            self.put(cx + i as i32, y + j as i32, c);
                        }
                    }
                }
            }
            cx += font::SMALL_ADVANCE as i32;
        }
        cx
    }

    /// 3x5 text with every glyph pixel drawn as a `scale` by `scale` block,
    /// for the few words a young player has to read across the room (the
    /// versus HIT and MISS, whose turn it is, who won). Whole blocks on the
    /// buffer's own grid, so it is still pixel type, only chunkier; the
    /// instruments stay at native size. Returns the x cursor after the
    /// string.
    pub fn text_small_scaled(&mut self, x: i32, y: i32, s: &str, c: Rgba, scale: i32) -> i32 {
        let mut cx = x;
        for ch in s.chars() {
            if let Some(g) = font::small_glyph(ch) {
                for (j, row) in g.iter().enumerate() {
                    for (i, bit) in row.bytes().enumerate() {
                        if bit == b'1' {
                            let (px, py) = (cx + i as i32 * scale, y + j as i32 * scale);
                            self.rect(px, py, scale, scale, c);
                        }
                    }
                }
            }
            cx += font::SMALL_ADVANCE as i32 * scale;
        }
        cx
    }

    /// 5x7 text — the shell counter and the wind value (DESIGN §5.6).
    pub fn text_big(&mut self, x: i32, y: i32, s: &str, c: Rgba) -> i32 {
        let mut cx = x;
        for ch in s.chars() {
            if let Some(g) = font::big_glyph(ch) {
                for (j, row) in g.iter().enumerate() {
                    for (i, bit) in row.bytes().enumerate() {
                        if bit == b'1' {
                            self.put(cx + i as i32, y + j as i32, c);
                        }
                    }
                }
            }
            cx += font::BIG_ADVANCE as i32;
        }
        cx
    }

    /// A UI plate: background, one-pixel border, no rounding, no shadow.
    pub fn plate(&mut self, x: i32, y: i32, w: i32, h: i32, pal: &Palette) {
        self.rect(x, y, w, h, pal.get(slot::UI_BG));
        self.rect_outline(x, y, w, h, pal.get(slot::SHADOW));
    }

    /// Raw byte access, for tests.
    #[cfg(test)]
    pub fn px_at(&self, i: usize) -> u8 {
        self.px[i]
    }

    /// The frame as text for snapshot tests: one character per pixel, the
    /// palette slot as a hex digit, `.` for untouched and `?` for a colour off
    /// the palette (a blend). A diff then shows exactly which pixels moved.
    #[cfg(test)]
    pub fn palette_text(&self, pal: &crate::palette::Palette) -> String {
        let mut out = String::with_capacity(((self.w + 1) * self.h) as usize);
        for row in self.px.as_chunks::<4>().0.chunks(self.w as usize) {
            for c in row {
                let ch = if c[3] == 0 {
                    '.'
                } else {
                    (0..16)
                        .find(|&i| pal.get(i) == *c)
                        .and_then(|i| char::from_digit(i as u32, 16))
                        .unwrap_or('?')
                };
                out.push(ch);
            }
            out.push('\n');
        }
        out
    }

    /// The frame as RGBA8 bytes, row by row.
    pub fn bytes(&self) -> &[u8] {
        &self.px
    }

    /// A transparent canvas the same size and scale as this one.
    pub fn blank_like(&self) -> Canvas {
        if self.scale == 1 {
            Canvas::new(self.w, self.h)
        } else {
            let mut canvas = Canvas::new(self.w, self.h);
            canvas.scale = self.scale;
            canvas.px = vec![0; (canvas.pixel_w() * canvas.pixel_h() * 4) as usize];
            canvas.cols = vec![Written::NONE; canvas.pixel_h() as usize];
            canvas.lay_strips();
            canvas
        }
    }

    /// Every pixel from `src`, which must be the same size and scale: one
    /// copy of the whole buffer.
    pub fn copy_from(&mut self, src: &Canvas) {
        assert!(
            (self.w, self.h, self.scale) == (src.w, src.h, src.scale),
            "copy_from between canvases of different shapes"
        );
        self.overwrite();
        self.px.copy_from_slice(&src.px);
        self.dirty = src.dirty;
        self.cols.clone_from(&src.cols);
    }

    // ------------------------------------------------------ kept strips
    //
    // Most of a play frame's overlay is the same from one frame to the
    // next: on a phone, nine tenths of what was cleared, drawn and compared
    // each frame lay in strips that came out as they were. So a frame can
    // be drawn in two passes. The first only asks (`probe`): every drawing
    // call is folded into a hash for each strip it would write in, and
    // nothing is written. A strip whose hash is the one its pixels were
    // drawn from would come out the same, because a strip's pixels are
    // decided by the calls that write in it, in order, and nothing else:
    // the calls' own arguments, the art's bytes, and what a blend finds
    // beneath are all folded in. The second pass draws the frame again,
    // clearing and writing only the strips that differ (`probed`, `kept`).
    //
    // So an unchanged frame costs one dry pass, and a frame that changes a
    // few strips a dry pass and a small real one. A frame that changes
    // most strips would cost a dry pass on top of all it cost before, so
    // while frames are doing that (the landing shake), and whenever what
    // the canvas holds is not known, the frame is drawn once, whole, and
    // hashed as it goes (`Pass::Both`): the hashes stay good for the frame
    // after, at the price of the folding.

    /// Start a dry pass: until [`probed`](Self::probed), drawing calls are
    /// hashed by strip instead of written. Only a frame that first clears
    /// the canvas is probed: a write before any clear, or a call that
    /// overwrites the whole canvas (`fill`, `copy_from`), ends the dry pass
    /// there and is carried out, with all that follows, as ever. So a flat
    /// frame is drawn once.
    ///
    /// When the last frame changed most strips, or what the canvas holds is
    /// not known, the pass is not dry: the frame is drawn whole and hashed
    /// as it goes ([`Probed::Redrawn`]), which costs one pass, not two.
    pub fn probe(&mut self) {
        self.pass = if self.busy || !self.kept_ok {
            Pass::Both
        } else {
            Pass::Probe
        };
        self.kept_was_ok = self.kept_ok;
        self.probe = [PROBE_SEED; STRIPS];
        self.insets = [0; 3];
        self.cleared = false;
        self.lost = false;
    }

    /// End the dry pass and say what it found. On [`Probed::Strips`] with
    /// any strip set, the canvas is left clipped to those strips for the
    /// frame to be drawn again.
    pub fn probed(&mut self) -> Probed {
        let pass = std::mem::replace(&mut self.pass, Pass::Draw);
        if !matches!(pass, Pass::Probe | Pass::Both) {
            // An overwrite, or a write before any clear, made it a real
            // pass on the way.
            self.busy = false;
            return Probed::Drawn;
        }
        if !self.cleared {
            // It neither cleared nor wrote: the canvas is as it was.
            return Probed::Strips(0);
        }
        if self.lost {
            self.kept_ok = false;
            self.busy = false;
            // Hashing as it drew, the frame is drawn all the same.
            return if pass == Pass::Both {
                Probed::Drawn
            } else {
                Probed::Lost
            };
        }
        let known = if pass == Pass::Both {
            self.kept_was_ok
        } else {
            self.kept_ok
        };
        let mask = if known {
            (0..STRIPS)
                .filter(|&i| self.kept[i] != self.probe[i])
                .fold(0, |m, i| m | 1 << i)
        } else {
            ALL_STRIPS
        };
        self.kept = self.probe;
        self.busy = mask.count_ones() > BUSY_ABOVE;
        if pass == Pass::Both {
            // Every strip was written, but one whose hash did not change
            // was given the pixels it had: only the others count as drawn
            // again. (Writes in this pass do not set `redrawn_all`.)
            self.kept_ok = true;
            self.redrawn |= mask;
            return Probed::Redrawn(mask);
        }
        self.redrawn |= mask;
        if mask != 0 {
            self.pass = Pass::Clip(mask);
            self.probe = [PROBE_SEED; STRIPS];
        }
        Probed::Strips(mask)
    }

    /// End the clipped pass [`probed`](Self::probed) asked for: every strip
    /// now holds what the probed frame's calls draw.
    pub fn kept(&mut self) {
        // The pass ends first: if the check below fails, the error screen
        // must find a canvas it can draw on.
        let pass = std::mem::replace(&mut self.pass, Pass::Draw);
        debug_assert!(matches!(pass, Pass::Clip(_)), "kept without a clipped pass");
        // The frame drawn must be the frame probed: the same calls, to
        // every strip, drawn or not.
        debug_assert!(
            self.probe == self.kept,
            "a frame drawn twice made other calls the second time"
        );
        self.kept_ok = matches!(pass, Pass::Clip(_));
    }

    /// Note which strip each display row is in, for the buffer's height.
    fn lay_strips(&mut self) {
        let h = self.pixel_h();
        self.strip_at = vec![0; h as usize];
        for i in 0..STRIPS {
            let (y0, y1) = strips::rows(h, i);
            self.strip_rows[i] = (y0, y1);
            self.strip_at[y0 as usize..y1 as usize].fill(i as u8);
        }
    }

    /// The strip display row `py` (within the buffer) is in.
    #[inline]
    fn strip_of(&self, py: i32) -> usize {
        self.strip_at[py as usize] as usize
    }

    /// The parts of display rows `py0..py1` (within the buffer, not empty)
    /// in the strips of `mask`, and how many parts.
    #[inline]
    fn clip_rows(&self, mask: u16, py0: i32, py1: i32) -> ([(i32, i32); STRIPS], usize) {
        let mut spans = [(0, 0); STRIPS];
        let mut n = 0;
        // needless_range_loop wants an iterator here, but the loop walks a
        // sub-range of strips and uses `i` for the mask bit too, as
        // `fold_rows` below does; the indexed form reads better.
        #[allow(clippy::needless_range_loop)]
        for i in self.strip_of(py0)..=self.strip_of(py1 - 1) {
            if mask & (1 << i) != 0 {
                let (y0, y1) = self.strip_rows[i];
                spans[n] = (py0.max(y0), py1.min(y1));
                n += 1;
            }
        }
        (spans, n)
    }

    /// Fold a call of this `kind` over display rows `py0..py1` (within the
    /// buffer, not empty) into the hash of every strip they reach: its
    /// [`head`] with the rows of it that are the strip's (only those, so
    /// that a tall call changing at one end leaves the strips at the other
    /// alone), then `words`.
    #[inline]
    fn fold_rows(&mut self, kind: u64, py0: i32, py1: i32, words: &[u64]) {
        for i in self.strip_of(py0)..=self.strip_of(py1 - 1) {
            let (y0, y1) = self.strip_rows[i];
            let rows = fold(self.probe[i], head(kind, py0.max(y0), py1.min(y1)));
            self.probe[i] = words.iter().fold(rows, |h, &w| fold(h, w));
        }
    }

    /// The pass a call about to write is carried out in. A probed frame
    /// that writes before it has cleared the canvas draws over whatever
    /// was there, so its calls alone would not say what it holds: from
    /// that first write the pass is a real one, and the frame is drawn
    /// once, as ever (a menu, which paints every pixel instead of
    /// clearing).
    #[inline]
    fn writing(&mut self) -> Pass {
        if matches!(self.pass, Pass::Probe | Pass::Both) && !self.cleared {
            self.pass = Pass::Draw;
        }
        self.pass
    }

    /// A call the probe cannot stand in for (one that writes part of the
    /// canvas at once, or a resize) is about to write. Probing, it must
    /// not, and the probe has lost the frame: returns true, for the caller
    /// to skip the write.
    fn lose(&mut self) -> bool {
        let pass = self.writing();
        debug_assert!(
            !matches!(pass, Pass::Clip(_)),
            "a clipped pass met a call its probe did not"
        );
        self.kept_ok = false;
        self.redrawn_all = true;
        // Hashing as it draws, the write goes ahead and only the hashes
        // are lost.
        self.lost |= matches!(pass, Pass::Probe | Pass::Both);
        pass == Pass::Probe
    }

    /// A call that overwrites every pixel is about to: whatever came before
    /// it no longer matters, so a dry pass becomes a real one here and the
    /// frame is drawn once.
    fn overwrite(&mut self) {
        // Whatever the pass, even a clipped one cut short by a panic (the
        // error screen starts with a fill): the canvas is whole again.
        self.pass = Pass::Draw;
        self.kept_ok = false;
        self.redrawn_all = true;
    }

    /// The strips that may hold other pixels than when this was last
    /// asked, bit `i` for strip `i`, or `None` for possibly any of them;
    /// then none. The rest hold what they held, byte for byte, with the
    /// same columns marked written: nothing has written in them since, or
    /// a frame drawn whole gave them the same calls again.
    pub fn take_redrawn(&mut self) -> Option<u16> {
        let all = std::mem::replace(&mut self.redrawn_all, false);
        let mask = std::mem::take(&mut self.redrawn);
        (!all).then_some(mask)
    }

    /// [`clear`](Self::clear) for the strips of `mask` alone.
    fn clear_strips(&mut self, mask: u16) {
        let (pw, h) = (self.pixel_w(), self.pixel_h());
        let stride = pw as usize * 4;
        for i in (0..STRIPS).filter(|i| mask & (1 << i) != 0) {
            let (y0, y1) = strips::rows(h, i);
            if y1 <= y0 {
                continue;
            }
            for y in y0 as usize..y1 as usize {
                for (x0, x1) in std::mem::take(&mut self.cols[y]).runs(pw) {
                    self.px[y * stride + x0 as usize * 4..y * stride + x1 as usize * 4].fill(0);
                }
            }
            // A band is clean again once none of its rows is written, in
            // this strip or (a band can straddle two) the next.
            for b in self.band(y0)..=self.band(y1 - 1) {
                let rows = self.band_start(b) as usize..self.band_start(b + 1) as usize;
                if self.cols[rows].iter().all(|c| c.is_empty()) {
                    self.dirty &= !(1 << b);
                }
            }
        }
    }

    pub fn to_packed(&self) -> PackedByteArray {
        PackedByteArray::from(self.px.as_slice())
    }
}

/// Where the camera is and how tall the buffer is this frame.
///
/// DESIGN §5.1: camera position is quantized to whole pixels every frame. A
/// camera at x=41.3 makes the entire terrain shimmer as it pans, and that is
/// the single most common way low-res games look cheap. `cam_x` is an `i32`
/// for exactly that reason — there is no float to forget to round.
#[derive(Clone, Copy, Debug)]
pub struct View {
    /// World x at the buffer's left edge, in world units (whole pixels).
    pub cam_x: i32,
    /// Buffer width, in buffer pixels.
    pub w: i32,
    /// Buffer height, in buffer pixels: 180, or more under Long Lens.
    pub h: i32,
}

impl View {
    /// World x (world units) to screen x (buffer pixels), rounded to the
    /// nearest whole pixel.
    #[inline]
    pub fn sx(&self, world_x: f64) -> i32 {
        (world_x.round() as i32) - self.cam_x
    }

    /// World y (up, 0 at the world floor) to screen y (down).
    ///
    /// Extra buffer height shows up as extra sky above the world, which is
    /// what Long Lens is for: shells arc above the viewport.
    #[inline]
    pub fn sy(&self, world_y: f64) -> i32 {
        self.h - 1 - (world_y.round() as i32)
    }

    /// The world row a screen row corresponds to.
    #[inline]
    pub fn world_row(&self, screen_y: i32) -> i32 {
        self.h - 1 - screen_y
    }
}

/// Sky gradient, dithered between bands. Ported from `gen_sprites.py::scene`
/// so the running game matches `art/scene_native_320x180.png`.
pub fn draw_sky(canvas: &mut Canvas, view: &View, pal: &Palette) {
    for y in 0..canvas.h {
        // Anchor the gradient to the world, not to the buffer, so Long Lens
        // adds sky at the top instead of shifting the whole ramp.
        let world_row = SCREEN_H as i32 - 1 - view.world_row(y);
        // `world_row` counts pixels down from the top of the 180-pixel world
        // (negative in Long Lens's extra sky), and `t` measures it in
        // 105-pixel steps: flat SKY_HI to 47 pixels down, SKY_HI to SKY_MID
        // over the next 58, SKY_MID to SKY_LO over the 44 after that.
        let t = world_row as f64 / 105.0;
        for x in 0..canvas.w {
            // Dither by world x, not buffer x, so the pattern pans with the
            // camera instead of crawling across the sky.
            let th = bayer(x + view.cam_x, y);
            let (lo, hi, f) = if t < 1.0 {
                (
                    slot::SKY_HI,
                    slot::SKY_MID,
                    ((t - 0.45) / 0.55).clamp(0.0, 1.0),
                )
            } else {
                (
                    slot::SKY_MID,
                    slot::SKY_LO,
                    ((t - 1.0) * 2.4).clamp(0.0, 1.0),
                )
            };
            // The dither threshold decides the whole ramp: at f <= 0 nothing
            // beats it and at f >= 1 everything does, so the flat ends fall
            // out of the same comparison.
            let c = if f > th { pal.get(hi) } else { pal.get(lo) };
            canvas.put(x, y, c);
        }
    }
}

/// Terrain: one solid vertical span per pixel column.
///
/// Material bands are measured from the *original* surface, not the current
/// one. On undamaged ground the two are identical — this is the banding in
/// `art/scene_native_320x180.png` — but in a crater it is the difference
/// between showing the rock and bedrock the shell actually exposed and
/// painting fresh sand at the bottom of a 40px pit. The rendered layers agree
/// with `Heightfield::material_at`, which is what the sim charges craters
/// against.
pub fn draw_terrain(canvas: &mut Canvas, view: &View, field: &Heightfield, pal: &Palette) {
    for sx in 0..canvas.w {
        let world_x = sx + view.cam_x;
        if world_x < 0 || world_x as usize >= field.len() {
            continue;
        }
        let col = world_x as usize;
        let surface = field.surface(col);
        let top = view.sy(surface);
        // How far below the original surface this column now starts.
        let offset = field.scar[col].max(0.0);

        for y in top.max(0)..canvas.h {
            let d = (y - top) as f64 + offset;
            let c = if d < SAND_DEPTH - 1.0 {
                pal.get(slot::SAND)
            } else if d < ROCK_DEPTH {
                pal.get(slot::ROCK)
            } else if d < ROCK_DEPTH + 8.0 {
                // Dithered transition into bedrock.
                if bayer(world_x, y) > (d - ROCK_DEPTH) / 8.0 {
                    pal.get(slot::ROCK)
                } else {
                    pal.get(slot::BEDROCK)
                }
            } else {
                pal.get(slot::BEDROCK)
            };
            if canvas.scale() == 4 {
                // Texture samples come from the board, while the material
                // selection and silhouette still come from the heightfield.
                let material = if c == pal.get(slot::SAND) {
                    0
                } else if c == pal.get(slot::ROCK) {
                    1
                } else {
                    2
                };
                // The column's four texels in a row are adjacent in the
                // board: `world_x * 4` mod 64 is a multiple of 4, at most 60.
                let tx = (world_x * 4).rem_euclid(64) as usize;
                for dy in 0..4 {
                    let ty = (view.world_row(y) * 4 - dy).rem_euclid(64) as usize;
                    let at = (material * 64 * 64 + ty * 64 + tx) * 4;
                    canvas.put_detail_row(sx * 4, y * 4 + dy, &DETAIL_SOIL[at..at + 16]);
                }
            } else {
                canvas.put(sx, y, c);
            }
        }

        // Crater rims get one pixel of the shadow tone on the inner edge,
        // wherever a neighbouring column stands 0.4 world units higher, and a
        // second pixel on a steeper wall (1.2 units).
        // That single line is what makes a crater read as depth rather than as
        // a bite taken out of the ground (DESIGN §5.5).
        let left = field.surface(col.saturating_sub(1));
        let right = field.surface((col + 1).min(field.len() - 1));
        if (left > surface + 0.4 || right > surface + 0.4) && top >= 0 {
            canvas.put(sx, top, pal.get(slot::SHADOW));
            if left > surface + 1.2 || right > surface + 1.2 {
                canvas.put(sx, top + 1, pal.get(slot::SHADOW));
            }
        }
    }
}

/// Sparse soil flecks and grass tufts, fixed to world columns. The grass is
/// removed by a crater because only the untouched surface can grow it.
pub fn draw_ground_detail(canvas: &mut Canvas, view: &View, screen: &Screen, pal: &Palette) {
    draw_ground_detail_around(canvas, view, screen, &[screen.muzzle_x], pal);
}

/// [`draw_ground_detail`] with no grass within 22 columns of any of `guns`
/// (world x of each emplacement): the screen's own for a run, both guns'
/// in versus.
pub fn draw_ground_detail_around(
    canvas: &mut Canvas,
    view: &View,
    screen: &Screen,
    guns: &[f64],
    pal: &Palette,
) {
    for sx in 0..canvas.w {
        let world_x = sx + view.cam_x;
        if world_x < 0 || world_x as usize >= screen.field.len() {
            continue;
        }
        let col = world_x as usize;
        let top = view.sy(screen.field.surface(col));
        if top < 4 || top >= canvas.h - 8 {
            continue;
        }
        let hash = detail_hash(screen, world_x);
        if screen.field.scar[col] < 2.0 && hash.is_multiple_of(17) {
            canvas.put(sx, top + 4 + ((hash >> 8) % 3) as i32, pal.get(slot::ROCK));
        }
        if !grass_grows(screen, world_x, hash) || guns.iter().any(|&g| near_gun(world_x, g)) {
            continue;
        }
        let grass = pal.get(slot::HULL_HI);
        canvas.put(sx, top - 1, grass);
        canvas.put(sx, top - 2, grass);
        canvas.put(sx - 1, top - 1, grass);
        if hash & 1 == 0 {
            canvas.put(sx + 1, top - 2, grass);
        }
    }
}

/// The hash that places a column's fleck and tuft, fixed to the world.
fn detail_hash(screen: &Screen, world_x: i32) -> u64 {
    mix64(screen.seed ^ (world_x as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// Whether column `world_x` (on the field) grows a tuft, guns aside: its
/// hash picks it, no crater has touched it, and no structure stands on it.
fn grass_grows(screen: &Screen, world_x: i32, hash: u64) -> bool {
    hash.is_multiple_of(37)
        && screen.field.scar[world_x as usize].abs() <= 0.5
        && !screen
            .structures
            .iter()
            .any(|s| (world_x as f64 - s.centre_x()).abs() < 10.0)
}

/// The world columns [`draw_ground_detail_around`] would grow a tuft on in
/// a buffer `h` tall, with no guns about: the only columns a gun's
/// clearing can change. `backdrop` keys the ground layer on which of them a
/// gun keeps clear, so a gun rolling over bare ground redraws nothing.
pub fn tuft_columns(screen: &Screen, h: i32) -> impl Iterator<Item = i32> + '_ {
    let view = View { cam_x: 0, w: 0, h };
    (0..screen.field.len() as i32).filter(move |&x| {
        let top = view.sy(screen.field.surface(x as usize));
        (4..h - 8).contains(&top) && grass_grows(screen, x, detail_hash(screen, x))
    })
}

/// Whether world column `world_x` is too near a gun at world x `gun` for
/// grass: strictly within 22 columns. The one definition, so that
/// `backdrop`'s key agrees with [`draw_ground_detail_around`] to the last
/// rounding of the float subtraction.
#[inline]
pub fn near_gun(world_x: i32, gun: f64) -> bool {
    (world_x as f64 - gun).abs() < 22.0
}

/// Material banding for Sapper's Eye: a single darker line at each layer
/// boundary, so the depths are legible rather than just tinted.
pub fn draw_material_boundaries(
    canvas: &mut Canvas,
    view: &View,
    field: &Heightfield,
    pal: &Palette,
) {
    for sx in 0..canvas.w {
        let world_x = sx + view.cam_x;
        if world_x < 0 || world_x as usize >= field.len() {
            continue;
        }
        let col = world_x as usize;
        let original = field.original(col);
        for depth in [SAND_DEPTH, ROCK_DEPTH] {
            let y = view.sy(original - depth);
            if y >= view.sy(field.surface(col)) {
                canvas.put(sx, y, pal.get(slot::SHADOW));
            }
        }
    }
}

/// The dotted trajectory of the shot in flight, the shell's head in the
/// alert colour.
pub fn draw_trajectory(
    canvas: &mut Canvas,
    view: &View,
    path: &[salt_line_sim::Vec2],
    upto: usize,
    pal: &Palette,
) {
    let head = Ink::plain(pal.get(slot::ALERT));
    draw_trajectory_inked(canvas, view, path, upto, pal, head);
}

/// [`draw_trajectory`] with the shell's head, two pixels square, in `head`.
pub fn draw_trajectory_inked(
    canvas: &mut Canvas,
    view: &View,
    path: &[salt_line_sim::Vec2],
    upto: usize,
    pal: &Palette,
    head: Ink,
) {
    let end = upto.min(path.len());
    for (i, p) in path[..end].iter().enumerate() {
        if i % 6 != 0 {
            continue;
        }
        canvas.put(view.sx(p.x), view.sy(p.y), pal.get(slot::UI_FG));
    }
    if let Some(p) = path.get(end.saturating_sub(1)) {
        let (x, y) = (view.sx(p.x), view.sy(p.y));
        canvas.put_inked(&[(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)], head);
    }
}

/// The last shot's arc, left behind as a faint dotted line until the next shot
/// (or the next screen) replaces it, over layers whose colour at a pixel is
/// `under(px, py)` in display pixels: see [`Canvas::put_blend_on`].
pub fn draw_last_arc_on(
    canvas: &mut Canvas,
    view: &View,
    path: &[salt_line_sim::Vec2],
    pal: &Palette,
    under: impl Fn(i32, i32) -> Rgba,
) {
    for p in path.iter().step_by(4) {
        canvas.put_blend_on(
            view.sx(p.x),
            view.sy(p.y),
            pal.get(slot::UI_FG),
            110,
            &under,
        );
    }
}

/// A challenge's solver hint: a sparser, fainter dotted arc than the last
/// shot's, so the two read apart when they overlap.
pub fn draw_hint_arc_on(
    canvas: &mut Canvas,
    view: &View,
    path: &[salt_line_sim::Vec2],
    pal: &Palette,
    under: impl Fn(i32, i32) -> Rgba,
) {
    for p in path.iter().step_by(7) {
        canvas.put_blend_on(view.sx(p.x), view.sy(p.y), pal.get(slot::ALERT), 90, &under);
    }
}

/// Chalk Marks: the previous shot's landing point stays marked on the terrain.
pub fn draw_chalk(
    canvas: &mut Canvas,
    view: &View,
    marks: &[salt_line_sim::Vec2],
    field: &Heightfield,
    pal: &Palette,
) {
    draw_chalk_inked(canvas, view, marks, field, Ink::plain(pal.get(slot::ALERT)));
}

/// [`draw_chalk`] in `ink`: versus marks a landing in the shooter's colour.
pub fn draw_chalk_inked(
    canvas: &mut Canvas,
    view: &View,
    marks: &[salt_line_sim::Vec2],
    field: &Heightfield,
    ink: Ink,
) {
    for m in marks {
        let col = m.x.round().clamp(0.0, (field.len() - 1) as f64) as usize;
        let surface = field.surface(col);
        let y = view.sy(surface) - 1;
        let x = view.sx(m.x);
        let mut points: Vec<(i32, i32)> = (-2..=2)
            .map(|dx| {
                let c = (col as i32 + dx).clamp(0, field.len() as i32 - 1) as usize;
                (x + dx, view.sy(field.surface(c)) - 1)
            })
            .collect();
        points.push((x, y - 3));
        canvas.put_inked(&points, ink);
    }
}

/// Plumb Line: a vertical guide at the apex of the last trajectory.
pub fn draw_plumb(canvas: &mut Canvas, view: &View, apex: salt_line_sim::Vec2, pal: &Palette) {
    let x = view.sx(apex.x);
    canvas.vline_dotted(x, view.sy(apex.y), canvas.h - 1, pal.get(slot::SKY_LO), 3);
}

/// Rubble mound for a collapsed structure that has no drawn sprite yet.
pub fn draw_rubble(
    canvas: &mut Canvas,
    view: &View,
    x0: f64,
    width: i32,
    base: f64,
    pal: &Palette,
) {
    let sx0 = view.sx(x0);
    let base_y = view.sy(base);
    for i in 0..width {
        let h = 2 + (i * 7 % 3);
        for j in 0..h {
            let c = if j == h - 1 {
                pal.get(slot::ST)
            } else {
                pal.get(slot::ST_DMG)
            };
            canvas.put(sx0 + i, base_y - j, c);
        }
    }
}

/// Debug read-out of the material under a point, used by the level inspector.
pub fn material_name(m: Material) -> &'static str {
    match m {
        Material::Sand => "SAND",
        Material::Rock => "ROCK",
        Material::Bedrock => "BEDROCK",
        Material::Steel => "STEEL",
    }
}

/// A rectangle of a sprite sheet, in whole pixels.
#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// A sprite as plain RGBA bytes, blitted straight into the buffer.
///
/// DESIGN §5.1: no scaling of any sprite, ever. There is no scale factor here
/// to set wrong — `blit` copies pixels one for one and skips transparent ones.
#[derive(Clone)]
pub struct Sprite {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u8>,
    /// Optional source-color artwork, exactly four times these logical bounds.
    pub detail: Option<Box<Sprite>>,
    /// A hash of each row of `px`, worked out when first asked for
    /// ([`Sprite::row_hash`]): a sprite's pixels must not change once it
    /// has been drawn.
    pub rows: std::sync::OnceLock<Vec<u64>>,
}

impl Sprite {
    /// A hash of row `y`'s bytes, all of them: what a probed frame folds
    /// for a row blitted whole, rather than the row's bytes again every
    /// frame (which cost more than blitting it).
    #[inline]
    fn row_hash(&self, y: i32) -> u64 {
        let stride = self.w as usize * 4;
        let rows = self.rows.get_or_init(|| {
            self.px
                .chunks_exact(stride.max(1))
                .map(|row| fold_bytes(PROBE_SEED, row))
                .collect()
        });
        debug_assert_eq!(
            rows[y as usize],
            fold_bytes(PROBE_SEED, &self.px[y as usize * stride..][..stride]),
            "a sprite's pixels changed after it was drawn"
        );
        rows[y as usize]
    }

    #[inline]
    pub fn pixel(&self, x: i32, y: i32) -> Option<Rgba> {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return None;
        }
        let i = ((y * self.w + x) * 4) as usize;
        if self.px[i + 3] == 0 {
            return None;
        }
        Some([self.px[i], self.px[i + 1], self.px[i + 2], 255])
    }
}

impl Canvas {
    /// Lay `colour` over the top `depth` pixels of every column of a sprite
    /// drawn at (x, y): snow on a roof, moss on a wall. Only pixels the
    /// sprite itself covers are touched.
    pub fn cap_sprite(&mut self, sprite: &Sprite, x: i32, y: i32, colour: Rgba, depth: i32) {
        for i in 0..sprite.w {
            let Some(top) = (0..sprite.h).find(|&j| sprite.pixel(i, j).is_some()) else {
                continue;
            };
            for j in top..(top + depth).min(sprite.h) {
                if sprite.pixel(i, j).is_some() {
                    self.put(x + i, y + j, colour);
                }
            }
        }
    }

    fn blit_detail(&mut self, sprite: &Sprite, x: i32, y: i32, src: Rect, flipped: bool) -> bool {
        let Some(detail) = sprite.detail.as_ref().filter(|_| self.scale == 4) else {
            return false;
        };
        // In display pixels: the region of the detail art, and where its
        // first column and row land. Every pixel of the region the art has
        // and the canvas has room for, opaque in the art, is written opaque,
        // a row at a time.
        let (w, h) = (src.w * 4, src.h * 4);
        let (sx0, sy0) = (src.x * 4, src.y * 4);
        let (dx0, dy0) = (x * 4, y * 4);
        // Region columns `i` whose source column is in the art and whose
        // destination column is on the canvas.
        let mut i0 = (-sx0).max(0);
        let mut i1 = w.min(detail.w - sx0);
        let (lo, hi) = if flipped {
            // Destination dx0 + w - 1 - i must be in 0..pixel_w.
            (dx0 + w - self.pixel_w(), dx0 + w)
        } else {
            (-dx0, self.pixel_w() - dx0)
        };
        i0 = i0.max(lo);
        i1 = i1.min(hi);
        let j0 = (-sy0).max(0).max(-dy0);
        let j1 = h.min(detail.h - sy0).min(self.pixel_h() - dy0);
        if i1 <= i0 || j1 <= j0 {
            return true;
        }
        // Columns written: `dx0 + i`, or mirrored `dx0 + w - 1 - i`, for i
        // in `i0..i1`.
        let (x0, x1) = if flipped {
            (dx0 + w - i1, dx0 + w - i0)
        } else {
            (dx0 + i0, dx0 + i1)
        };
        let pass = self.writing();
        if pass.folds() {
            // The art itself, not which sprite it is, so that no sprite
            // need be trusted to be the one it was last frame: a row drawn
            // whole by its hash, part of a row by its bytes.
            let art_stride = detail.w as usize * 4;
            let whole = sx0 + i0 == 0 && sx0 + i1 == detail.w;
            let kind = match (whole, flipped) {
                (true, false) => SPRITE_ROW,
                (true, true) => SPRITE_ROW_FLIPPED,
                (false, false) => SPRITE,
                (false, true) => SPRITE_FLIPPED,
            };
            for j in j0..j1 {
                let art = &detail.px[(sy0 + j) as usize * art_stride..][..art_stride];
                let bytes = &art[((sx0 + i0) * 4) as usize..((sx0 + i1) * 4) as usize];
                // Decided before `row_hash`: a row with nothing opaque is
                // not drawn (`blit_detail_rows` skips it), so it is not
                // folded. The landing shake moves those rows with the
                // sprite and must not redraw their strips.
                if !any_opaque(bytes) {
                    continue;
                }
                let row = dy0 + j;
                let i = self.strip_of(row);
                let h = fold(self.probe[i], head(kind, row, row + 1));
                let h = fold(h, pair(x0, x1));
                self.probe[i] = if whole {
                    fold(h, detail.row_hash(sy0 + j))
                } else {
                    fold_bytes(h, bytes)
                };
                if self.span_meets_border(x0, x1, row, row + 1) {
                    self.note_sprite_row(dx0, w, i0, row, bytes, flipped);
                }
            }
        }
        match pass {
            Pass::Draw | Pass::Both => self.blit_detail_rows(
                detail,
                (sx0, sy0),
                (dx0, dy0),
                w,
                (i0, i1),
                (j0, j1),
                (x0, x1),
                flipped,
            ),
            Pass::Probe => {}
            Pass::Clip(mask) => {
                let (spans, n) = self.clip_rows(mask, dy0 + j0, dy0 + j1);
                for &(a, b) in &spans[..n] {
                    self.blit_detail_rows(
                        detail,
                        (sx0, sy0),
                        (dx0, dy0),
                        w,
                        (i0, i1),
                        (a - dy0, b - dy0),
                        (x0, x1),
                        flipped,
                    );
                }
            }
        }
        true
    }

    /// [`blit_detail`](Self::blit_detail)'s region rows `j0..j1`, already
    /// clipped to the art and the canvas.
    #[allow(clippy::too_many_arguments)]
    fn blit_detail_rows(
        &mut self,
        detail: &Sprite,
        (sx0, sy0): (i32, i32),
        (dx0, dy0): (i32, i32),
        w: i32,
        (i0, i1): (i32, i32),
        (j0, j1): (i32, i32),
        (x0, x1): (i32, i32),
        flipped: bool,
    ) {
        let stride = self.pixel_w() as usize * 4;
        let art_stride = detail.w as usize * 4;
        for j in j0..j1 {
            let art = &detail.px[(sy0 + j) as usize * art_stride..][..art_stride];
            let samples = &art[((sx0 + i0) * 4) as usize..((sx0 + i1) * 4) as usize];
            // As the fold above: a clear row is not paint, and must not be
            // marked written.
            if !any_opaque(samples) {
                continue;
            }
            self.mark(x0, x1, dy0 + j, dy0 + j + 1);
            let row = &mut self.px[(dy0 + j) as usize * stride..][..stride];
            for i in i0..i1 {
                let a = ((sx0 + i) * 4) as usize;
                if art[a + 3] == 0 {
                    continue;
                }
                let dx = if flipped { dx0 + w - 1 - i } else { dx0 + i };
                let d = dx as usize * 4;
                row[d..d + 4].copy_from_slice(&[art[a], art[a + 1], art[a + 2], 255]);
            }
        }
    }

    /// Blit a whole sprite at a whole-pixel position.
    pub fn blit(&mut self, sprite: &Sprite, x: i32, y: i32) {
        self.blit_region(
            sprite,
            x,
            y,
            Rect {
                x: 0,
                y: 0,
                w: sprite.w,
                h: sprite.h,
            },
        );
    }

    /// Blit one region of a sprite sheet — the barrel strip, sliced at 28px.
    pub fn blit_region(&mut self, sprite: &Sprite, x: i32, y: i32, src: Rect) {
        if self.blit_detail(sprite, x, y, src, false) {
            return;
        }
        let Rect { x: sx, y: sy, w, h } = src;
        for j in 0..h {
            for i in 0..w {
                if let Some(c) = sprite.pixel(sx + i, sy + j) {
                    self.put(x + i, y + j, c);
                }
            }
        }
    }

    /// Blit a whole sprite mirrored left to right, its left edge at `x`.
    pub fn blit_flipped(&mut self, sprite: &Sprite, x: i32, y: i32) {
        self.blit_region_flipped(
            sprite,
            x,
            y,
            Rect {
                x: 0,
                y: 0,
                w: sprite.w,
                h: sprite.h,
            },
        );
    }

    /// [`Canvas::blit_region`] mirrored left to right: the region's last
    /// column lands at `x`. A reflection, not a rotation, so DESIGN §5.1's
    /// rule against rotating sprites still holds: every pixel is copied one
    /// for one. Versus draws the right-hand gun this way.
    pub fn blit_region_flipped(&mut self, sprite: &Sprite, x: i32, y: i32, src: Rect) {
        if self.blit_detail(sprite, x, y, src, true) {
            return;
        }
        let Rect { x: sx, y: sy, w, h } = src;
        for j in 0..h {
            for i in 0..w {
                if let Some(c) = sprite.pixel(sx + i, sy + j) {
                    self.put(x + (w - 1 - i), y + j, c);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use salt_line_sim::rng::screen_seed;
    use salt_line_sim::terrain::{self, ShapeParams, Template};

    mod written_tiles {
        use super::*;

        #[test]
        fn runs_join_adjacent_tiles_and_stop_at_the_row_end() {
            // 20 columns: tiles of 8, the last one short.
            let w = Written::span(20, 3, 9).union(Written::span(20, 17, 18));
            assert_eq!(
                w.runs(20).collect::<Vec<_>>(),
                [(0, 20)],
                "tiles 0-1 and 2 join"
            );
            let gap = Written::span(20, 0, 1).union(Written::span(20, 19, 20));
            assert_eq!(gap.runs(20).collect::<Vec<_>>(), [(0, 8), (16, 20)]);
            assert_eq!(Written::all(20).runs(20).collect::<Vec<_>>(), [(0, 20)]);
            assert_eq!(Written::NONE.runs(20).count(), 0);
        }

        #[test]
        fn a_span_off_the_row_or_empty_writes_nothing() {
            assert!(Written::span(20, 5, 5).is_empty());
            assert!(Written::span(20, 9, 4).is_empty());
            assert!(Written::span(20, -6, 0).is_empty());
            assert!(Written::span(20, 20, 30).is_empty());
            assert_eq!(Written::span(20, -6, 3), Written::span(20, 0, 3));
        }

        #[test]
        fn every_width_fits_in_64_tiles_and_the_last_column_is_covered() {
            for pw in [
                1, 7, 8, 9, 63, 64, 511, 512, 513, 1560, 1600, 4096, 6400, 9999,
            ] {
                let tw = Written::tile_w(pw);
                assert!((pw + tw - 1) / tw <= 64, "width {pw}");
                let all = Written::all(pw);
                assert!(all.contains(pw, pw - 1) && !all.contains(pw, pw));
                assert_eq!(all.runs(pw).collect::<Vec<_>>(), [(0, pw)], "width {pw}");
            }
        }
    }

    mod kept_strips {
        use super::*;
        use proptest::prelude::*;

        /// One drawing call of a frame.
        #[derive(Clone, Debug)]
        enum Op {
            Put(i32, i32, u8),
            Detail(i32, i32, u8),
            Rect(i32, i32, i32, i32, u8),
            /// A blend, and the colour beneath wherever it asks.
            Blend(i32, i32, u8, u8),
            /// One of two sprites, at a place, perhaps mirrored.
            Blit(i32, i32, bool, bool),
            Rgba(i32, i32, i32, i32, u8),
            /// What the probe cannot stand in for.
            Row(i32),
            Columns(i32, i32, i32),
            /// What makes the frame a flat one.
            Fill(u8),
            /// The outline flash: clear border inset bits
            /// ([`Canvas::punch_border`]).
            Punch(u8),
        }

        impl Op {
            /// A camera step of `d` pixels, as the landing shake moves the
            /// world and leaves a border punch where it is.
            fn shift_x(&mut self, d: i32) {
                match self {
                    Op::Put(x, _, _)
                    | Op::Detail(x, _, _)
                    | Op::Blend(x, _, _, _)
                    | Op::Rect(x, _, _, _, _)
                    | Op::Rgba(x, _, _, _, _)
                    | Op::Blit(x, _, _, _) => *x += d,
                    Op::Row(_) | Op::Columns(_, _, _) | Op::Fill(_) | Op::Punch(_) => {}
                }
            }
        }

        fn op() -> impl Strategy<Value = Op> {
            prop_oneof![
                4 => (-3i32..55, -3i32..40, 1u8..4).prop_map(|(x, y, c)| Op::Put(x, y, c)),
                2 => (-5i32..215, -5i32..160, 1u8..4).prop_map(|(x, y, c)| Op::Detail(x, y, c)),
                4 => (-5i32..55, -5i32..40, -2i32..30, -2i32..40, 1u8..4)
                    .prop_map(|(x, y, w, h, c)| Op::Rect(x, y, w, h, c)),
                2 => (-3i32..55, -3i32..40, 1u8..4, 0u8..3).prop_map(|(x, y, c, u)| Op::Blend(x, y, c, u)),
                4 => (-8i32..55, -8i32..40, any::<bool>(), any::<bool>())
                    .prop_map(|(x, y, which, flip)| Op::Blit(x, y, which, flip)),
                1 => (-6i32..200, -6i32..150, 1i32..9, 1i32..9, 1u8..4)
                    .prop_map(|(x, y, w, h, c)| Op::Rgba(x, y, w, h, c)),
                1 => (0i32..1000).prop_map(Op::Row),
                1 => (0i32..208, 0i32..208, 0i32..208).prop_map(|(a, b, w)| Op::Columns(a, b, w)),
                1 => (1u8..4).prop_map(Op::Fill),
                2 => (1u8..8).prop_map(Op::Punch),
            ]
        }

        /// A frame: whether it clears first, then its calls. Mostly a few
        /// calls changed from the frame before, as a frame of play is.
        fn frames() -> impl Strategy<Value = Vec<(bool, Vec<Op>)>> {
            let frame = (
                prop::bool::weighted(0.9),
                prop::collection::vec(op(), 0..12),
            );
            (
                frame,
                prop::collection::vec(
                    (
                        0usize..12,
                        prop::option::of(op()),
                        prop::bool::weighted(0.9),
                        // A landing shake: the world two pixels either way.
                        prop::sample::select(vec![-2i32, 0, 0, 0, 2]),
                    ),
                    1..10,
                ),
            )
                .prop_map(|(first, edits)| {
                    let mut out = vec![first];
                    for (at, op, clears, shift) in edits {
                        let (_, mut ops) = out.last().unwrap().clone();
                        match op {
                            Some(op) if at < ops.len() => ops[at] = op,
                            Some(op) => ops.push(op),
                            None if at < ops.len() => {
                                ops.remove(at);
                            }
                            // The same frame again.
                            None => {}
                        }
                        if shift != 0 {
                            for op in &mut ops {
                                op.shift_x(shift);
                            }
                        }
                        out.push((clears, ops));
                    }
                    out
                })
        }

        fn sprite(seed: u64) -> Sprite {
            let mut art = vec![0u8; 24 * 20 * 4];
            let mut r = seed | 1;
            for p in art.as_chunks_mut::<4>().0 {
                r ^= r << 13;
                r ^= r >> 7;
                r ^= r << 17;
                let a = if r & 3 == 0 { 0 } else { 255 };
                p.copy_from_slice(&[(r >> 8) as u8, (r >> 16) as u8, (r >> 24) as u8, a]);
            }
            Sprite {
                rows: Default::default(),
                w: 6,
                h: 5,
                px: vec![255; 6 * 5 * 4],
                detail: Some(Box::new(Sprite {
                    rows: Default::default(),
                    w: 24,
                    h: 20,
                    px: art,
                    detail: None,
                })),
            }
        }

        fn paint(c: &mut Canvas, (clears, ops): &(bool, Vec<Op>), sprites: &[Sprite; 2]) {
            let ink = |v: u8| [v * 60, 255 - v * 40, v, 255];
            if *clears {
                c.clear();
            }
            for op in ops {
                match *op {
                    Op::Put(x, y, v) => c.put(x, y, ink(v)),
                    Op::Detail(x, y, v) => c.put_detail(x, y, ink(v)),
                    Op::Rect(x, y, w, h, v) => c.rect(x, y, w, h, ink(v)),
                    Op::Blend(x, y, v, u) => c.put_blend_on(x, y, ink(v), 100, |px, py| {
                        [u * 80, (px % 7) as u8, (py % 5) as u8, 255]
                    }),
                    Op::Blit(x, y, which, flip) => {
                        let s = &sprites[usize::from(which)];
                        if flip {
                            c.blit_flipped(s, x, y);
                        } else {
                            c.blit(s, x, y);
                        }
                    }
                    Op::Rgba(x, y, w, h, v) => {
                        let mut px = vec![0u8; (w * h * 4) as usize];
                        for (i, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            *p = if i % 3 == 0 { [0; 4] } else { ink(v) };
                        }
                        c.blit_rgba(x, y, w, h, &px);
                    }
                    Op::Row(y) => {
                        let y = y % c.pixel_h();
                        for p in c.row_mut(y).as_chunks_mut::<4>().0.iter_mut().step_by(3) {
                            *p = ink(2);
                        }
                    }
                    Op::Columns(a, b, w) => {
                        let pw = c.pixel_w();
                        let (a, b) = (a % pw, b % pw);
                        let w = w.min(pw - a).min(pw - b);
                        let mut src = c.blank_like();
                        src.fill(ink(3));
                        c.copy_columns(&src, a, b, w);
                    }
                    Op::Fill(v) => c.fill(ink(v)),
                    Op::Punch(which) => c.punch_border(which),
                }
            }
        }

        proptest! {
            /// A canvas that keeps its strips from frame to frame
            /// (`probe`, `probed`, `kept`) holds exactly what one drawn
            /// afresh every frame does, marks the same columns written, and
            /// says which strips it wrote: whatever the frames draw, and
            /// whether or not the probe can follow them.
            #[test]
            fn a_kept_canvas_is_the_canvas_drawn_afresh(
                frames in frames(),
                detailed in any::<bool>(),
                h in prop::sample::select(vec![12, 13, 36, 37]),
            ) {
                let new = |h| if detailed { Canvas::detailed(52, h) } else { Canvas::new(52, h) };
                let (mut fresh, mut kept) = (new(h), new(h));
                let sprites = [sprite(7), sprite(99)];
                let mut probed_some = false;
                for frame in &frames {
                    paint(&mut fresh, frame, &sprites);
                    let before = kept.bytes().to_vec();
                    let _ = kept.take_redrawn();
                    kept.probe();
                    paint(&mut kept, frame, &sprites);
                    match kept.probed() {
                        Probed::Drawn => {}
                        Probed::Lost => {
                            prop_assert!(kept.bytes() == before, "a lost probe wrote");
                            paint(&mut kept, frame, &sprites);
                        }
                        Probed::Strips(0) | Probed::Redrawn(_) => probed_some = true,
                        Probed::Strips(_) => {
                            probed_some = true;
                            paint(&mut kept, frame, &sprites);
                            kept.kept();
                        }
                    }
                    prop_assert!(kept.bytes() == fresh.bytes(), "the kept canvas differs");
                    for y in 0..fresh.pixel_h() {
                        prop_assert_eq!(kept.written(y), fresh.written(y), "row {}", y);
                    }
                    // Only the strips it owns to changed.
                    let redrawn = kept.take_redrawn().unwrap_or(ALL_STRIPS);
                    let stride = kept.pixel_w() as usize * 4;
                    for i in 0..STRIPS {
                        let (y0, y1) = strips::rows(kept.pixel_h(), i);
                        let rows = y0 as usize * stride..y1 as usize * stride;
                        prop_assert!(
                            redrawn & (1 << i) != 0 || kept.bytes()[rows.clone()] == before[rows],
                            "strip {} changed unowned", i
                        );
                    }
                }
                // Not vacuous: frames that clear and only draw are probed.
                let plain = frames.iter().all(|(clears, ops)| {
                    *clears && !ops.iter().any(|op| matches!(op, Op::Row(_) | Op::Columns(..) | Op::Fill(_)))
                });
                prop_assert!(probed_some || !plain);
            }
        }

        #[test]
        fn the_same_frame_again_draws_nothing_and_a_change_draws_its_strips() {
            // 48 display rows: strips of 4.
            let mut c = Canvas::new(40, 48);
            let frame = |c: &mut Canvas, y: i32| {
                c.clear();
                c.rect(2, 1, 5, 2, [9, 9, 9, 255]);
                c.put(30, y, [1, 2, 3, 255]);
            };
            // Nothing is known of a new canvas: the frame is drawn whole,
            // hashed as it goes, and so is the one after it (the first
            // changed every strip, for all the canvas could tell).
            c.probe();
            frame(&mut c, 20);
            assert_eq!(c.probed(), Probed::Redrawn(ALL_STRIPS));
            assert_eq!(c.take_redrawn(), None, "a new canvas may hold anything");
            c.probe();
            frame(&mut c, 20);
            assert_eq!(c.probed(), Probed::Redrawn(0));
            assert_eq!(c.take_redrawn(), Some(0));

            // Now frames are probed. The same again: nothing to draw.
            c.probe();
            frame(&mut c, 20);
            assert_eq!(c.probed(), Probed::Strips(0));
            assert_eq!(c.take_redrawn(), Some(0));

            // The pixel moves from strip 5 to strip 7; the rectangle stays.
            c.probe();
            frame(&mut c, 30);
            assert_eq!(c.probed(), Probed::Strips(1 << 5 | 1 << 7));
            frame(&mut c, 30);
            c.kept();
            assert_eq!(c.take_redrawn(), Some(1 << 5 | 1 << 7));
            assert_eq!(c.get(30, 20), [0; 4]);
            assert_eq!(c.get(30, 30), [1, 2, 3, 255]);
            assert_eq!(c.get(3, 2), [9, 9, 9, 255]);

            // A write outside a probed frame ends what is known.
            c.put(0, 0, [5, 5, 5, 255]);
            assert_eq!(c.take_redrawn(), None);
            c.probe();
            frame(&mut c, 30);
            assert_eq!(c.probed(), Probed::Redrawn(ALL_STRIPS));
            assert_eq!(c.get(0, 0), [0; 4]);
            assert_eq!(c.get(30, 30), [1, 2, 3, 255]);
        }

        #[test]
        fn a_tall_call_that_changes_at_one_end_leaves_the_other_strips() {
            let mut c = Canvas::new(40, 48);
            let frame = |c: &mut Canvas, h: i32| {
                c.clear();
                c.rect(4, 0, 2, h, [9, 9, 9, 255]);
            };
            for _ in 0..2 {
                c.probe();
                frame(&mut c, 40);
                c.probed();
            }
            // Two rows taller: rows 40 and 41 are strip 10's alone.
            c.probe();
            frame(&mut c, 42);
            assert_eq!(c.probed(), Probed::Strips(1 << 10));
            frame(&mut c, 42);
            c.kept();
            assert_eq!(c.get(4, 41), [9, 9, 9, 255]);
        }

        /// Draw `frame` onto `kept` the way a play frame is drawn, and onto
        /// a fresh canvas. The kept one must match, and (past the first
        /// frame, when nothing is known yet) the strips it redrew are the
        /// strips whose pixels changed.
        fn kept_matches(
            kept: &mut Canvas,
            fresh: &mut Canvas,
            frame: &impl Fn(&mut Canvas),
        ) -> u16 {
            let before = kept.bytes().to_vec();
            frame(fresh);
            kept.probe();
            frame(kept);
            let mask = match kept.probed() {
                Probed::Strips(0) => 0,
                Probed::Redrawn(mask) => mask,
                Probed::Strips(mask) => {
                    frame(kept);
                    kept.kept();
                    mask
                }
                Probed::Drawn => ALL_STRIPS,
                Probed::Lost => {
                    frame(kept);
                    ALL_STRIPS
                }
            };
            assert_eq!(kept.bytes(), fresh.bytes(), "the kept canvas differs");
            for y in 0..fresh.pixel_h() {
                assert_eq!(kept.written(y), fresh.written(y), "row {y}");
            }
            if before.len() == kept.bytes().len() && !before.iter().all(|b| *b == 0) {
                let stride = kept.pixel_w() as usize * 4;
                let mut changed = 0u16;
                for i in 0..STRIPS {
                    let (y0, y1) = strips::rows(kept.pixel_h(), i);
                    let rows = y0 as usize * stride..y1 as usize * stride;
                    if kept.bytes()[rows.clone()] != before[rows] {
                        changed |= 1 << i;
                    }
                }
                assert_eq!(
                    mask, changed,
                    "redrawn {mask:#x}, pixels changed in {changed:#x}"
                );
            }
            mask
        }

        /// A sprite whose middle rows are opaque and whose top and bottom
        /// are clear: the clear rows fall in their own strips.
        fn padded(scale: i32) -> Sprite {
            let (w, h) = (4, 12);
            let mut px = vec![0u8; (w * h * 4) as usize];
            for y in 4..8 {
                for x in 0..w {
                    let i = ((y * w + x) * 4) as usize;
                    px[i..i + 4].copy_from_slice(&[9, 9, 9, 255]);
                }
            }
            let detail = (scale == 4).then(|| {
                let (w, h) = (w * 4, h * 4);
                let mut px = vec![0u8; (w * h * 4) as usize];
                for y in 16..32 {
                    for x in 0..w {
                        let i = ((y * w + x) * 4) as usize;
                        px[i..i + 4].copy_from_slice(&[9, 9, 9, 255]);
                    }
                }
                Box::new(Sprite {
                    rows: Default::default(),
                    w,
                    h,
                    px,
                    detail: None,
                })
            });
            Sprite {
                rows: Default::default(),
                w,
                h,
                px,
                detail,
            }
        }

        #[test]
        fn a_two_pixel_shift_redraws_only_the_strips_whose_pixels_move() {
            // 48 buffer rows: at either scale the sprite's clear rows are
            // strips 0 and 2, and its opaque rows are strip 1.
            for detailed in [false, true] {
                let new = || {
                    if detailed {
                        Canvas::detailed(40, 48)
                    } else {
                        Canvas::new(40, 48)
                    }
                };
                let sprite = padded(if detailed { 4 } else { 1 });
                let mut kept = new();
                let mut fresh = new();
                let frame = |c: &mut Canvas, x: i32, flash: bool| {
                    c.clear();
                    // Stays put: one in the sprite's clear top strip, off
                    // the border (insets 0, 1 and 2), and one lower down.
                    c.rect(10, 3, 2, 1, [1, 2, 3, 255]);
                    c.rect(10, 24, 2, 2, [4, 5, 6, 255]);
                    c.blit(&sprite, x, 0);
                    if flash {
                        // The collapse flash: inset 1, where nothing here was
                        // painted (the rects sit at column 10).
                        c.punch_border(0b010);
                    }
                };
                kept_matches(&mut kept, &mut fresh, &|c| frame(c, 8, false));
                assert_eq!(
                    kept_matches(&mut kept, &mut fresh, &|c| frame(c, 8, false)),
                    0,
                    "the same frame draws nothing"
                );
                let moved = kept_matches(&mut kept, &mut fresh, &|c| frame(c, 10, false));
                assert_eq!(
                    moved,
                    1 << 1,
                    "only the opaque rows move, detailed={detailed}"
                );
                assert_eq!(
                    kept_matches(&mut kept, &mut fresh, &|c| frame(c, 10, true)),
                    0,
                    "a flash over a clear border changes no strip"
                );
                // Paint the border, then flash: only that strip is cleared.
                let border = |c: &mut Canvas| {
                    frame(c, 10, false);
                    c.put(1, 1, [8, 0, 0, 255]);
                };
                kept_matches(&mut kept, &mut fresh, &border);
                let flashed = kept_matches(&mut kept, &mut fresh, &|c| {
                    frame(c, 10, false);
                    c.put(1, 1, [8, 0, 0, 255]);
                    c.punch_border(0b010);
                });
                assert_eq!(flashed, 1 << 0, "the flash clears only the painted border");
                assert_eq!(kept.get(1, 1), [0, 0, 0, 0]);
                assert_eq!(
                    kept.get(10, 24),
                    [4, 5, 6, 255],
                    "the rest of the frame stays"
                );
            }
        }

        /// A display pixel on the border is not a `fill_detail`. The punch
        /// has to hear about it, or a kept strip keeps the pixel the fresh
        /// canvas cleared.
        #[test]
        fn a_detail_pixel_on_the_border_is_cleared_by_the_punch() {
            let ink = [60u8, 215, 1, 255];
            let mut kept = Canvas::detailed(52, 12);
            let mut fresh = Canvas::detailed(52, 12);
            // Display (4, 12) is buffer column 1, the outline's inset, on a
            // 4x canvas. The put beside it is not on that inset.
            let frame = |c: &mut Canvas, punch: bool| {
                c.clear();
                c.put_detail(4, 12, ink);
                if punch {
                    c.punch_border(2);
                }
                c.put(2, 0, ink);
            };
            kept_matches(&mut kept, &mut fresh, &|c| frame(c, false));
            let mask = kept_matches(&mut kept, &mut fresh, &|c| frame(c, true));
            assert_eq!(mask, 1 << 3, "only the border pixel's strip is cleared");
            assert_eq!(kept.get_detail(4, 12), [0, 0, 0, 0]);
            assert_eq!(fresh.get_detail(4, 12), [0, 0, 0, 0]);
        }

        #[test]
        fn while_most_strips_change_frames_are_drawn_whole_in_one_pass() {
            let mut c = Canvas::new(40, 48);
            // A column the height of the canvas, at `x`: every strip.
            let frame = |c: &mut Canvas, x: i32| {
                c.clear();
                c.rect(x, 0, 1, 48, [9, 9, 9, 255]);
            };
            for _ in 0..2 {
                c.probe();
                frame(&mut c, 3);
                c.probed();
            }
            // Settled, so probed: the move is found dry, and drawn again.
            c.probe();
            frame(&mut c, 4);
            assert_eq!(c.probed(), Probed::Strips(ALL_STRIPS));
            frame(&mut c, 4);
            c.kept();
            // It changed most strips, so the next frames are not probed
            // first, for as long as they keep changing most.
            for x in 5..8 {
                c.probe();
                frame(&mut c, x);
                assert_eq!(c.probed(), Probed::Redrawn(ALL_STRIPS));
                assert_eq!(c.get(x, 47), [9, 9, 9, 255]);
                assert_eq!(c.get(x - 1, 47), [0; 4]);
            }
            // The first frame to change little is still drawn whole, and
            // says so; the one after it is probed again.
            c.probe();
            frame(&mut c, 7);
            assert_eq!(c.probed(), Probed::Redrawn(0));
            c.probe();
            frame(&mut c, 7);
            assert_eq!(c.probed(), Probed::Strips(0));
        }

        /// A panic between the two passes leaves the canvas clipped; the
        /// error screen, which starts with a fill, must still draw whole.
        #[test]
        fn a_fill_makes_a_canvas_left_clipped_whole_again() {
            let mut c = Canvas::new(40, 48);
            let frame = |c: &mut Canvas, y: i32| {
                c.clear();
                c.put(30, y, [1, 2, 3, 255]);
            };
            for _ in 0..2 {
                c.probe();
                frame(&mut c, 20);
                c.probed();
            }
            c.probe();
            frame(&mut c, 30);
            assert_eq!(c.probed(), Probed::Strips(1 << 5 | 1 << 7));
            // No second pass: something went wrong.
            c.fill([7, 7, 7, 255]);
            c.put(1, 1, [9, 9, 9, 255]);
            assert!(c.bytes().as_chunks::<4>().0.iter().all(|p| p[3] == 255));
            assert_eq!(c.get(1, 1), [9, 9, 9, 255]);
            assert_eq!(c.take_redrawn(), None);
        }

        #[test]
        fn a_frame_that_writes_before_clearing_is_drawn_once_for_real() {
            let mut c = Canvas::new(40, 48);
            c.probe();
            c.rect(0, 0, 40, 48, [7, 7, 7, 255]);
            assert_eq!(c.get(5, 5), [7, 7, 7, 255], "written at once");
            assert_eq!(c.probed(), Probed::Drawn);
            assert_eq!(c.take_redrawn(), None);
        }
    }

    mod dirty_bands {
        use super::*;
        use proptest::prelude::*;

        /// One drawing call, in buffer pixels unless it says detail.
        #[derive(Clone, Debug)]
        enum Op {
            Put(i32, i32),
            Detail(i32, i32),
            Rect(i32, i32, i32, i32),
            Blend(i32, i32),
            /// A whole display row, through `row_mut`.
            Row(i32),
            /// Display columns of a painted canvas, through `copy_columns`.
            Columns(i32, i32, i32),
            Clear,
        }

        /// Every painted pixel of `c` is within its row's `written`
        /// columns.
        fn written_bounds_the_paint(c: &Canvas) -> bool {
            let stride = c.pixel_w() as usize * 4;
            (0..c.pixel_h()).all(|y| {
                let written = c.written(y);
                let row = &c.bytes()[y as usize * stride..(y as usize + 1) * stride];
                row.as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .all(|(x, p)| *p == [0; 4] || written.contains(c.pixel_w(), x as i32))
            })
        }

        fn op() -> impl Strategy<Value = Op> {
            prop_oneof![
                (-3i32..60, -3i32..40).prop_map(|(x, y)| Op::Put(x, y)),
                (-5i32..240, -5i32..160).prop_map(|(x, y)| Op::Detail(x, y)),
                (-5i32..60, -5i32..40, -2i32..30, -2i32..30)
                    .prop_map(|(x, y, w, h)| Op::Rect(x, y, w, h)),
                (-3i32..60, -3i32..40).prop_map(|(x, y)| Op::Blend(x, y)),
                (0i32..1000).prop_map(Op::Row),
                (0i32..208, 0i32..208, 0i32..208).prop_map(|(a, b, w)| Op::Columns(a, b, w)),
                Just(Op::Clear),
            ]
        }

        proptest! {
            /// Whatever was drawn, a clear leaves every pixel transparent
            /// black, and a row range never written since is transparent
            /// black, as is every pixel of a row outside its `written`
            /// columns: what lets `clear` skip clean bands and columns and
            /// `strips` skip comparing them.
            #[test]
            fn clear_and_touched_agree_with_the_pixels(
                ops in prop::collection::vec(op(), 0..40),
                detailed in any::<bool>(),
                h in prop::sample::select(vec![1, 7, 36, 37]),
            ) {
                let mut c = if detailed { Canvas::detailed(52, h) } else { Canvas::new(52, h) };
                let ink = [9, 8, 7, 255];
                for op in &ops {
                    match *op {
                        Op::Put(x, y) => c.put(x, y, ink),
                        Op::Detail(x, y) => c.put_detail(x, y, ink),
                        Op::Rect(x, y, w, h) => c.rect(x, y, w, h, ink),
                        Op::Blend(x, y) => c.put_blend_on(x, y, ink, 100, |_, _| [1, 2, 3, 255]),
                        Op::Row(y) => {
                            let y = y % c.pixel_h();
                            for p in c.row_mut(y).as_chunks_mut::<4>().0.iter_mut().step_by(3) {
                                *p = ink;
                            }
                        }
                        Op::Columns(a, b, w) => {
                            let pw = c.pixel_w();
                            let (a, b) = (a % pw, b % pw);
                            let w = w.min(pw - a).min(pw - b);
                            let mut src = c.blank_like();
                            src.fill(ink);
                            c.copy_columns(&src, a, b, w);
                        }
                        Op::Clear => c.clear(),
                    }
                    prop_assert!(written_bounds_the_paint(&c));
                    let stride = c.pixel_w() as usize * 4;
                    for y in 0..c.pixel_h() {
                        let row = &c.bytes()[y as usize * stride..(y as usize + 1) * stride];
                        if !c.touched(y, y + 1) {
                            prop_assert!(row.iter().all(|&b| b == 0), "row {y} untouched but painted");
                            prop_assert_eq!(c.written(y), Written::NONE);
                        }
                    }
                }
                c.clear();
                prop_assert!(c.bytes().iter().all(|&b| b == 0));
                prop_assert!(!c.touched(0, c.pixel_h()));
            }

            /// `blit_detail` paints exactly what the pixel-at-a-time version
            /// it replaced did, wherever the sprite and its region land.
            #[test]
            fn blit_detail_is_the_pixel_at_a_time_blit(
                x in -12i32..60, y in -12i32..40,
                rx in -2i32..7, ry in -2i32..7, rw in 0i32..9, rh in 0i32..9,
                flipped in any::<bool>(),
                seed in any::<u64>(),
            ) {
                // A 6x5 sprite with 24x20 detail art, some of it transparent.
                let mut art = vec![0u8; 24 * 20 * 4];
                let mut r = seed | 1;
                for p in art.as_chunks_mut::<4>().0 {
                    r ^= r << 13; r ^= r >> 7; r ^= r << 17;
                    p.copy_from_slice(&[(r >> 8) as u8, (r >> 16) as u8, (r >> 24) as u8, if r & 3 == 0 { 0 } else { (r >> 32) as u8 | 1 }]);
                }
                let sprite = Sprite { rows: Default::default(),
                    w: 6,
                    h: 5,
                    px: vec![255; 6 * 5 * 4],
                    detail: Some(Box::new(Sprite { rows: Default::default(), w: 24, h: 20, px: art, detail: None })),
                };
                let src = Rect { x: rx, y: ry, w: rw, h: rh };
                let mut fast = Canvas::detailed(52, 36);
                let mut slow = Canvas::detailed(52, 36);
                fast.blit_detail(&sprite, x, y, src, flipped);
                let detail = sprite.detail.as_ref().unwrap();
                for j in 0..src.h * 4 {
                    for i in 0..src.w * 4 {
                        if let Some(c) = detail.pixel(src.x * 4 + i, src.y * 4 + j) {
                            let dx = if flipped { src.w * 4 - 1 - i } else { i };
                            slow.put_detail(x * 4 + dx, y * 4 + j, c);
                        }
                    }
                }
                prop_assert!(fast.bytes() == slow.bytes());
                // And it marks what it wrote, so a clear wipes it.
                prop_assert!(written_bounds_the_paint(&fast));
                fast.clear();
                prop_assert!(fast.bytes().iter().all(|&b| b == 0));
            }

            /// `put_detail_row` paints, marks and redraws exactly what a
            /// `put_detail` of each pixel would, on the buffer or off it.
            #[test]
            fn put_detail_row_is_put_detail_along_the_row(
                x in -24i32..220, y in -3i32..148, n in 0usize..24, shade in any::<u8>(),
            ) {
                let rgba: Vec<u8> = (0..n * 4).map(|i| shade.wrapping_add(i as u8) | 1).collect();
                let mut fast = Canvas::detailed(52, 36);
                let mut slow = Canvas::detailed(52, 36);
                fast.put_detail_row(x, y, &rgba);
                for (k, c) in rgba.as_chunks::<4>().0.iter().enumerate() {
                    slow.put_detail(x + k as i32, y, *c);
                }
                prop_assert!(fast.bytes() == slow.bytes());
                for py in 0..fast.pixel_h() {
                    prop_assert_eq!(fast.written(py), slow.written(py));
                }
                prop_assert_eq!(fast.take_redrawn(), slow.take_redrawn());
            }

            /// `rect` paints exactly the pixels `put` would, one by one.
            #[test]
            fn rect_is_put_over_the_rectangle(
                x in -5i32..60, y in -5i32..40, w in -2i32..30, h in -2i32..30,
                detailed in any::<bool>(),
            ) {
                let new = |detailed: bool| if detailed { Canvas::detailed(52, 36) } else { Canvas::new(52, 36) };
                let (mut a, mut b) = (new(detailed), new(detailed));
                a.rect(x, y, w, h, [4, 5, 6, 255]);
                for j in y..y + h {
                    for i in x..x + w {
                        b.put(i, j, [4, 5, 6, 255]);
                    }
                }
                prop_assert!(a.bytes() == b.bytes());
            }
        }
    }

    #[test]
    fn detail_retains_logical_coordinates_and_resizes_physical_storage() {
        let mut c = Canvas::detailed(3, 2);
        c.put(1, 0, [1, 2, 3, 255]);
        assert_eq!((c.w, c.h, c.pixel_w(), c.pixel_h()), (3, 2, 12, 8));
        for y in 0..8 {
            for x in 0..12 {
                let i = ((y * 12 + x) * 4) as usize;
                let expected = if y < 4 && (4..8).contains(&x) {
                    [1, 2, 3, 255]
                } else {
                    [0; 4]
                };
                assert_eq!(&c.bytes()[i..i + 4], &expected);
            }
        }
        c.resize(4, 3);
        assert_eq!(c.bytes().len(), 16 * 12 * 4);
        assert!(c.bytes().iter().all(|&v| v == 0));
        assert_eq!(c.scale(), 4);
    }

    #[test]
    fn source_pixels_survive_sheet_slicing_mirroring_and_later_occlusion() {
        let detail = Sprite {
            rows: Default::default(),
            w: 8,
            h: 4,
            px: (0..32)
                .flat_map(|i| [i, 0, 0, if i % 8 == 7 { 0 } else { 255 }])
                .collect(),
            detail: None,
        };
        let sprite = Sprite {
            rows: Default::default(),
            w: 2,
            h: 1,
            px: vec![99; 8],
            detail: Some(Box::new(detail)),
        };
        let mut c = Canvas::detailed(2, 1);
        c.fill([80, 80, 80, 255]);
        c.blit_region_flipped(
            &sprite,
            0,
            0,
            Rect {
                x: 1,
                y: 0,
                w: 1,
                h: 1,
            },
        );
        assert_eq!(
            &c.bytes()[0..4],
            &[80, 80, 80, 255],
            "transparent source leaves the backing"
        );
        assert_eq!(&c.bytes()[4..8], &[6, 0, 0, 255]);
        assert_eq!(&c.bytes()[12..16], &[4, 0, 0, 255]);
        c.put(0, 0, [42, 0, 0, 255]);
        assert_eq!(
            c.get(0, 0),
            [42, 0, 0, 255],
            "later terrain/UI covers every source pixel"
        );
        c.blit_region(
            &sprite,
            -1,
            0,
            Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 1,
            },
        );
        assert_eq!(
            &c.bytes()[0..4],
            &[4, 0, 0, 255],
            "clipping keeps the correct sheet pixel"
        );
    }

    #[test]
    fn translucent_arc_blends_each_source_pixel_without_erasing_detail() {
        let mut c = Canvas::detailed(1, 1);
        for x in 0..4 {
            c.put_detail(x, 0, [x as u8 * 40, 0, 0, 255]);
        }
        c.put_blend_on(0, 0, [200, 0, 0, 255], 128, |_, _| [80, 0, 0, 255]);
        assert_eq!(c.bytes()[0], 100);
        assert_eq!(c.bytes()[12], 160);
        assert_eq!(
            c.bytes()[16],
            140,
            "transparent pixels blend against the supplied backing"
        );
        assert!(c.bytes().as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn detail_terrain_uses_the_identical_heightfield_mask() {
        let mut field = field(320);
        field.crater(110.0, 28.0);
        field.crater(200.0, 16.0);
        let view = View {
            cam_x: 0,
            w: 320,
            h: 180,
        };
        let pal = Palette::default();
        let mut native = Canvas::new(320, 180);
        let mut detail = Canvas::detailed(320, 180);
        draw_terrain(&mut native, &view, &field, &pal);
        draw_terrain(&mut detail, &view, &field, &pal);
        for y in 0..180 {
            for x in 0..320 {
                let alpha = native.get(x, y)[3];
                for dy in 0..4 {
                    for dx in 0..4 {
                        let i = (((y * 4 + dy) * 1280 + x * 4 + dx) * 4) as usize;
                        assert_eq!(detail.bytes()[i + 3], alpha);
                    }
                }
            }
        }
    }

    #[test]
    fn a_cap_covers_only_the_top_of_the_sprite() {
        // A 3x3 sprite with a hole in its top-left corner.
        let mut px = vec![0u8; 3 * 3 * 4];
        for j in 0..3 {
            for i in 0..3 {
                if (i, j) != (0, 0) {
                    let at = (j * 3 + i) * 4;
                    px[at..at + 4].copy_from_slice(&[10, 20, 30, 255]);
                }
            }
        }
        let sprite = Sprite {
            rows: Default::default(),
            w: 3,
            h: 3,
            px,
            detail: None,
        };
        let mut canvas = Canvas::new(5, 5);
        canvas.blit(&sprite, 1, 1);
        let white = [255, 255, 255, 255];
        canvas.cap_sprite(&sprite, 1, 1, white, 1);
        let at = |c: &Canvas, x: i32, y: i32| {
            let i = ((y * c.w + x) * 4) as usize;
            [
                c.bytes()[i],
                c.bytes()[i + 1],
                c.bytes()[i + 2],
                c.bytes()[i + 3],
            ]
        };
        assert_eq!(at(&canvas, 1, 1), [0, 0, 0, 0], "the hole stays open");
        assert_eq!(
            at(&canvas, 1, 2),
            white,
            "the column's first pixel is capped"
        );
        assert_eq!(at(&canvas, 2, 1), white);
        assert_eq!(
            at(&canvas, 2, 2),
            [10, 20, 30, 255],
            "below the cap is untouched"
        );
    }

    fn field(width: usize) -> Heightfield {
        let p = ShapeParams {
            width,
            amp: 1.2,
            muzzle_x: 30.0,
            target_x: 200.0,
            elev_delta: 6.0,
            spire_count: 2,
        };
        terrain::generate(screen_seed(0xA11CE, 3), Template::Flat, &p)
    }

    fn view(cam_x: i32, w: i32) -> View {
        View {
            cam_x,
            w,
            h: SCREEN_H as i32,
        }
    }

    fn column(canvas: &Canvas, x: i32) -> Vec<Rgba> {
        (0..canvas.h)
            .map(|y| {
                let i = ((y * canvas.w + x) * 4) as usize;
                let mut c = [0u8; 4];
                for (k, b) in c.iter_mut().enumerate() {
                    *b = canvas.px_at(i + k);
                }
                c
            })
            .collect()
    }

    #[test]
    fn no_grass_grows_under_either_versus_gun() {
        use crate::versus::{self, Side};
        let pal = Palette::default();
        let grass = pal.get(slot::HULL_HI);
        // A tuft is three pixels wide, so one just outside the 22-column
        // clearing reaches a column in: look within 20.
        let has_grass_near = |canvas: &Canvas, gx: f64| {
            let lo = (gx - 20.0).ceil() as i32;
            let hi = (gx + 20.0).floor() as i32;
            (lo..=hi).any(|x| column(canvas, x).contains(&grass))
        };
        let lo = salt_line_sim::modifiers::Loadout::new();
        let mut seen_grass_there = false;
        for seed in 0..40u64 {
            let s = versus::generate_duel(seed, 0, 320, &lo, &versus::Rules::DEFAULT);
            let right = versus::muzzle_of(&s, Side::Right).x;
            let guns = Side::BOTH.map(|g| versus::muzzle_of(&s, g).x);
            let mut single = Canvas::new(320, SCREEN_H as i32);
            draw_ground_detail(&mut single, &view(0, 320), &s, &pal);
            seen_grass_there |= has_grass_near(&single, right);
            let mut duel = Canvas::new(320, SCREEN_H as i32);
            draw_ground_detail_around(&mut duel, &view(0, 320), &s, &guns, &pal);
            for g in guns {
                assert!(!has_grass_near(&duel, g), "seed {seed}: grass at {g}");
            }
        }
        assert!(
            seen_grass_there,
            "no seed grew grass by the right gun at all"
        );
    }

    #[test]
    fn panning_the_camera_translates_terrain_exactly() {
        // DESIGN §5.1: a camera at x=41.3 makes the entire terrain shimmer as
        // it pans, and that is the most common way low-res games look cheap.
        // Camera x is an integer here, so a one-pixel pan must move every
        // terrain column by exactly one pixel and change nothing else.
        let f = field(400);
        let pal = Palette::default();
        let mut a = Canvas::new(320, SCREEN_H as i32);
        let mut b = Canvas::new(320, SCREEN_H as i32);
        draw_terrain(&mut a, &view(20, 320), &f, &pal);
        draw_terrain(&mut b, &view(21, 320), &f, &pal);
        for x in 0..319 {
            assert_eq!(
                column(&a, x + 1),
                column(&b, x),
                "column {x} is not a pure translation"
            );
        }
    }

    #[test]
    fn a_crater_lowers_only_the_columns_it_touches() {
        let mut f = field(320);
        let pal = Palette::default();
        let v = view(0, 320);
        let mut before = Canvas::new(320, SCREEN_H as i32);
        draw_terrain(&mut before, &v, &f, &pal);
        f.crater(160.0, 7.0);
        let mut after = Canvas::new(320, SCREEN_H as i32);
        draw_terrain(&mut after, &v, &f, &pal);
        for x in 0..320 {
            let d = (x as f64 - 160.0).abs();
            let changed = column(&before, x) != column(&after, x);
            // Outside the radius nothing may move.
            assert!(
                d < 8.0 || !changed,
                "column {x} is outside the crater but changed"
            );
            // Inside the core the drop is more than a pixel, so every one of
            // those columns must move. The rim is left out: there the drop is
            // a fraction of a pixel and can legitimately round to no change.
            // Asserting only the first half of that pair is what let this test
            // pass while drawing nothing at all.
            assert!(
                d > 4.0 || changed,
                "column {x} is inside the crater but did not change"
            );
        }
    }

    #[test]
    fn exposed_layers_match_what_the_sim_charges_for() {
        // The bands are drawn from the original surface, so the colour at the
        // bottom of a crater is the material the next shell will crater
        // against.
        let mut f = Heightfield::from_base(vec![100.0; 64]);
        let pal = Palette::default();
        let v = view(0, 64);
        f.crater(32.0, 14.0); // deep enough to be into rock
        let mut c = Canvas::new(64, SCREEN_H as i32);
        draw_terrain(&mut c, &v, &f, &pal);
        let top = v.sy(f.surface(32));
        let i = ((top * c.w + 32) * 4) as usize;
        let drawn = [c.px_at(i), c.px_at(i + 1), c.px_at(i + 2), c.px_at(i + 3)];
        // The rim shadow can claim the very top pixel; check the row below it.
        let i2 = (((top + 2) * c.w + 32) * 4) as usize;
        let below = [
            c.px_at(i2),
            c.px_at(i2 + 1),
            c.px_at(i2 + 2),
            c.px_at(i2 + 3),
        ];
        let material = f.material_at(32.0);
        assert_eq!(material, Material::Rock);
        assert!(
            below == pal.get(slot::ROCK) || drawn == pal.get(slot::ROCK),
            "crater floor drawn as {below:?}, expected rock {:?}",
            pal.get(slot::ROCK)
        );
    }

    #[test]
    fn the_buffer_clips_instead_of_panicking() {
        let mut c = Canvas::new(8, 8);
        let white = [255, 255, 255, 255];
        c.put(-1, 4, white);
        c.put(4, -1, white);
        c.put(8, 8, white);
        c.rect(-4, -4, 100, 100, white);
        c.text_small(-3, 6, "SALT LINE", white);
        c.text_big(6, 6, "1234", white);
    }

    #[test]
    fn view_maps_world_to_screen_without_fractions() {
        let v = view(30, 320);
        assert_eq!(v.sx(30.0), 0);
        assert_eq!(v.sx(30.4), 0);
        assert_eq!(v.sx(31.0), 1);
        // World y is up, screen y is down.
        assert_eq!(v.sy(0.0), SCREEN_H as i32 - 1);
        assert_eq!(v.sy((SCREEN_H - 1) as f64), 0);
        // Extra buffer height becomes sky above the world.
        let tall = View {
            cam_x: 0,
            w: 320,
            h: 216,
        };
        assert_eq!(tall.sy(0.0), 215);
        assert_eq!(tall.world_row(215), 0);
    }

    /// A whole frame of a real screen, sky, terrain and a shot's arc, pinned
    /// pixel for pixel. Stands in for the byte-identical smoke frame check.
    #[test]
    #[cfg_attr(miri, ignore = "insta opens a socket, which Miri cannot emulate")]
    fn a_frame_of_a_real_screen_is_pinned() {
        use salt_line_sim::ballistics::{fire, FireOptions, Shot};
        use salt_line_sim::modifiers::Loadout;
        use salt_line_sim::run::generate_screen;

        let lo = Loadout::default();
        let screen = generate_screen(20260907, 12, 320, &lo);
        let pal = Palette::default();
        let v = view(0, 320);
        let mut c = Canvas::new(320, SCREEN_H as i32);
        draw_sky(&mut c, &v, &pal);
        draw_terrain(&mut c, &v, &screen.field, &pal);
        let boxes = screen.target_boxes();
        let opts = FireOptions {
            record_path: true,
            ..FireOptions::default()
        };
        let traces = fire(
            &screen.world(&boxes),
            screen.muzzle(),
            Shot::new(900, 600),
            &lo,
            &opts,
        );
        let path = &traces[0].path;
        draw_trajectory(&mut c, &v, path, path.len(), &pal);
        insta::assert_snapshot!(c.palette_text(&pal));
    }

    #[test]
    fn scaled_text_is_the_small_face_in_whole_blocks() {
        let c = [1, 2, 3, 255];
        let mut small = Canvas::new(40, 8);
        let end = small.text_small(1, 1, "HIT!", c);
        let mut one = Canvas::new(40, 8);
        assert_eq!(one.text_small_scaled(1, 1, "HIT!", c, 1), end);
        assert_eq!(one.bytes(), small.bytes(), "scale 1 is the small face");

        let mut big = Canvas::new(160, 32);
        let end = big.text_small_scaled(0, 0, "HIT!", c, 4);
        assert_eq!(end, 4 * crate::font::SMALL_ADVANCE as i32 * 4);
        let lit = |canvas: &Canvas, x: i32, y: i32| {
            canvas.bytes()[((y * canvas.w + x) * 4) as usize] != 0
        };
        for y in 0..big.h {
            for x in 0..big.w {
                let want =
                    x / 4 + 1 < small.w && y / 4 + 1 < small.h && lit(&small, x / 4 + 1, y / 4 + 1);
                assert_eq!(lit(&big, x, y), want, "({x}, {y})");
            }
        }
    }
}
