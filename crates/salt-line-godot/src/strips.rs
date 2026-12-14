//! Engine-free bookkeeping for uploading only the parts of the frame that
//! changed.
//!
//! The frame is cut into [`STRIPS`] horizontal strips, each its own texture,
//! drawn over one texture of the whole frame. A [`Shadow`] keeps a copy of
//! what is on screen, so after the raster pass each strip is compared with it
//! and only a strip that differs is uploaded again. When more than
//! [`WHOLE_ABOVE`] strips differ (a camera pan), the whole-frame texture is
//! updated instead and the strips are hidden: see [`Layers`].
//!
//! Why: on a phone the upload itself is the expensive part of a frame, not
//! the raster. On a Pixel 10, `ImageTexture::update` of the whole 375x180
//! buffer cost ~1.4 ms against ~0.6 ms for drawing it. That is CPU time inside
//! the call (Godot's and the driver's; a ring of textures did not shorten it,
//! so it is not a wait on the GPU), and most of it scales with the bytes
//! sent. In play most
//! frames change only a few strips (a shell in flight, the HUD), and about a
//! third change nothing at all.
//!
//! Each upload also has a fixed cost (~0.18 ms on the Pixel), so twelve strip
//! uploads cost more than one whole-frame upload. Hence the whole-frame
//! texture underneath: the worst frame costs one whole upload, as before, plus
//! the comparison with the shadow (tens of microseconds).
//!
//! The strips sit at whole-pixel offsets in the internal-resolution buffer,
//! and the viewport stretch scales the finished viewport, so they meet with
//! no seam.
//!
//! A strip that changes in only a few columns (a shell in flight) sends an
//! *inset* instead, a texture a few columns wide drawn over it: see
//! [`Layers`]. [`copy_window`] packs those columns, a whole strip, or the
//! whole frame into the bytes that get uploaded.
//!
//! Every row is drawn from exactly one base texture: a shown strip's rows from the
//! strip, the rest from the whole-frame texture ([`Layers::whole_rows`]). The
//! frame can be transparent in places (the layered frame, `backdrop`), and a
//! transparent pixel of a strip drawn over the whole-frame texture would let
//! that texture's older pixel show through.

use crate::raster::Written;

/// How many strips the frame is cut into. 12 strips of a 180-row buffer are
/// 15 rows each: small enough that a shell in flight dirties one or two. A
/// change across most of the frame (a camera pan) takes the whole-frame path
/// instead, see [`WHOLE_ABOVE`]. A buffer must be at least `STRIPS` rows
/// tall, so no strip is empty.
///
/// More strips send fewer bytes but draw more quads: on a Galaxy A16, 24 and
/// 32 shortened the timed process time yet left the GL thread's whole work
/// per frame no lower (NOTES §11), so 12 stays.
pub const STRIPS: usize = 12;

/// Above this many changed strips, one whole-frame upload is cheaper than the
/// strip uploads. On the Pixel a strip upload is ~0.18 ms of fixed cost plus
/// ~0.1 ms of copying, and a whole upload ~1.4 ms: they break even at about
/// five strips.
///
/// Measured, not just estimated: a 2026-10 sweep on the Pixel 10 (profiling
/// build, three interleaved rounds per value) gave a mean process time of
/// 1.94 ms at 0 (always whole), 1.53 at 3, 1.48 at 4, 1.51 at 5, 1.52 at 6
/// and 1.72 at 12 (never whole, with p95 rising from ~3.4 to 4.3 ms). 3 to 6
/// are within noise of each other. Re-measure on a phone before changing it;
/// a weaker GPU or driver may move the break-even.
///
/// A weaker one did, and it did not matter: on a Lenovo TB336FU (MT8755,
/// Mali-G57 MC2) a strip upload costs ~0.3 ms and a whole one ~2.3 ms, so
/// they break even near eight strips; yet a sweep there (2026-10, the
/// layered 4x frame, three interleaved rounds) gave a mean process time of
/// 2.84 ms at 4, 2.74 at 6, 2.83 at 8 and 2.80 at 12, within its ~0.2 ms
/// run-to-run spread. The layered overlay rarely changes more than four
/// strips at once, so the threshold seldom comes into play.
///
/// Power did not separate them: a Perfetto power-rail capture of 0, 4 and 12
/// (three interleaved rounds) showed CPU, GPU and memory rails within a few mW
/// of each other (~100 mW per rail) and no consistent direction, while
/// whole-device totals swung by hundreds of mW between runs of the same value.
/// So this threshold is a frame-time choice, not a battery one.
pub const WHOLE_ABOVE: usize = 4;

/// The rows `[start, end)` of strip `i` in a buffer `h` rows tall. Strips
/// cover every row exactly once, in order; when `h` does not divide evenly
/// some are a row taller.
pub fn rows(h: i32, i: usize) -> (i32, i32) {
    let n = STRIPS as i32;
    let i = i as i32;
    (i * h / n, (i + 1) * h / n)
}

/// A copy of the frame as last uploaded, to tell which strips changed.
///
/// Comparing every byte of a detailed frame (1560x720 on a phone) reads
/// 4.5 MB twice a frame, which on a Galaxy A16 was most of the strip pass.
/// Only strips the canvas says changed since the last comparison are
/// compared at all (`Canvas::take_redrawn`): in play most keep last
/// frame's pixels (`render::frame_kept`), and cannot differ from what the
/// shadow holds.
/// The frame says which column tiles of each row it may have drawn in
/// (`Canvas::written`), and the shadow remembers the same of what it holds:
/// outside both, both are transparent black, so only their union is
/// compared and copied.
#[derive(Default)]
pub struct Shadow {
    bytes: Vec<u8>,
    w: i32,
    h: i32,
    /// Each strip's [`tiles`](Self::tiles) as last uploaded.
    tiles: [u32; STRIPS],
    /// Per row, the columns outside which the row as held is transparent
    /// black (empty when it is all transparent).
    cols: Vec<Written>,
}

/// How many column tiles [`Shadow::tiles`] cuts a strip into.
pub const TILES: usize = 32;

/// The columns `x0..x1` of tile `t` in a frame `w` pixels wide. Tiles cover
/// every column exactly once, in order.
pub fn tile_columns(w: i32, t: usize) -> (i32, i32) {
    let (n, t) = (TILES as i32, t as i32);
    (t * w / n, (t + 1) * w / n)
}

/// The tile column `x` (within the frame) of a frame `w` pixels wide is in.
fn tile_of(w: i32, x: i32) -> usize {
    let mut t = (x as i64 * TILES as i64 / w as i64) as usize;
    while x >= tile_columns(w, t).1 {
        t += 1;
    }
    t
}

/// Which column tiles of `rows` (RGBA8, `w` pixels a row) hold a pixel that
/// is not transparent, bit `t` for tile `t`. `written(r)` must bound row
/// `r` of them (as for [`Shadow::take_if_changed`]): only the columns it
/// names are read, the rest being transparent. On a Galaxy A16 reading all
/// of each changed strip was 5% of the GL thread.
fn opaque_tiles(rows: &[u8], w: i32, written: impl Fn(usize) -> Written) -> u32 {
    let mut mask = 0u32;
    for (r, row) in rows.chunks_exact(w as usize * 4).enumerate() {
        let px = row.as_chunks::<4>().0;
        for (x0, x1) in written(r).runs(w) {
            for t in tile_of(w, x0)..=tile_of(w, x1 - 1) {
                if mask & (1 << t) != 0 {
                    continue;
                }
                let (a, b) = tile_columns(w, t);
                let (a, b) = (a.max(x0), b.min(x1));
                if a < b && px[a as usize..b as usize].iter().any(|p| p[3] != 0) {
                    mask |= 1 << t;
                }
            }
        }
        if mask == u32::MAX {
            break;
        }
    }
    mask
}

/// The runs of set bits in `mask`, as tile ranges `t0..t1`.
pub fn tile_runs(mask: u32) -> impl Iterator<Item = (usize, usize)> {
    let mut t = 0;
    std::iter::from_fn(move || {
        while t < TILES && mask & (1 << t) == 0 {
            t += 1;
        }
        let start = t;
        while t < TILES && mask & (1 << t) != 0 {
            t += 1;
        }
        (start < TILES).then_some((start, t))
    })
}

impl Shadow {
    /// Whether the shadow holds a frame of this size.
    pub fn fits(&self, w: i32, h: i32) -> bool {
        self.w == w && self.h == h && !self.bytes.is_empty()
    }

    /// Start over from `bytes`, a whole frame of `w` by `h` RGBA8 pixels,
    /// all of it now on the GPU.
    pub fn reset(&mut self, bytes: &[u8], w: i32, h: i32) {
        self.bytes.clear();
        self.bytes.extend_from_slice(bytes);
        self.w = w;
        self.h = h;
        self.cols.clear();
        self.cols.resize(h.max(0) as usize, Written::all(w));
        let stride = w as usize * 4;
        self.tiles = std::array::from_fn(|i| {
            let (y0, y1) = rows(h, i);
            opaque_tiles(
                &bytes[y0 as usize * stride..y1 as usize * stride],
                w,
                |_| Written::all(w),
            )
        });
    }

    /// Which column tiles of strip `i` ([`tile_columns`]), as last
    /// uploaded, hold any pixel not transparent, bit `t` for tile `t`. Over
    /// the layered frame's backdrop (`backdrop`) only these need drawing: a
    /// transparent pixel drawn changes nothing beneath it.
    pub fn tiles(&self, i: usize) -> u32 {
        self.tiles[i]
    }

    /// Whether strip `i`, as last uploaded, is wholly transparent.
    pub fn empty(&self, i: usize) -> bool {
        self.tiles[i] == 0
    }

    /// [`tiles`](Self::tiles) for every strip.
    pub fn all_tiles(&self) -> [u32; STRIPS] {
        self.tiles
    }

    /// Whether strip `i` of `frame` differs from what was last uploaded:
    /// [`take_changed`](Self::take_changed), without the columns.
    pub fn take_if_changed(
        &mut self,
        frame: &[u8],
        i: usize,
        written: impl Fn(i32) -> Written,
    ) -> bool {
        self.take_changed(frame, i, written).is_some()
    }

    /// The columns `x0..x1` within which strip `i` of `frame` differs from
    /// what was last uploaded: every pixel of the strip outside them is as
    /// it was. `None` if none differs. If any does, the shadow takes the new
    /// rows, as the caller is about to upload them. `frame` must be the size
    /// the shadow [`fits`](Self::fits), and `written(y)` must bound row `y`
    /// of it: every pixel outside those columns transparent black
    /// (`Canvas::written`, made for rows `w` wide; `Written::all(w)` always
    /// does).
    pub fn take_changed(
        &mut self,
        frame: &[u8],
        i: usize,
        written: impl Fn(i32) -> Written,
    ) -> Option<(i32, i32)> {
        let (w, stride) = (self.w, self.w as usize * 4);
        let (y0, y1) = rows(self.h, i);
        let (mut c0, mut c1) = (w, 0);
        for y in y0..y1 {
            let now = written(y);
            let row = y as usize * stride;
            // Outside the union both rows are transparent black.
            for (x0, x1) in now.union(self.cols[y as usize]).runs(w) {
                let r = row + x0 as usize * 4..row + x1 as usize * 4;
                let (new, old) = (&frame[r.clone()], &mut self.bytes[r]);
                if new == old {
                    continue;
                }
                let (new_px, old_px) = (new.as_chunks::<4>().0, old.as_chunks::<4>().0);
                let differs = |(a, b): (&[u8; 4], &[u8; 4])| a != b;
                let first = new_px.iter().zip(old_px).position(differs).unwrap_or(0);
                let last = new_px.iter().zip(old_px).rposition(differs).unwrap_or(0);
                c0 = c0.min(x0 + first as i32);
                c1 = c1.max(x0 + last as i32 + 1);
                old.copy_from_slice(new);
            }
            // Equal or now copied, the row held is the frame's, which
            // `written` bounds.
            self.cols[y as usize] = now;
        }
        if c1 <= c0 {
            return None;
        }
        let range = y0 as usize * stride..y1 as usize * stride;
        let tiles = opaque_tiles(&frame[range], w, |r| self.cols[y0 as usize + r]);
        self.tiles[i] = tiles;
        Some((c0, c1))
    }
}

/// How wide a strip's inset is in a frame `w` pixels wide: an eighth of
/// it, but no narrower than 64 pixels (nor wider than the frame).
///
/// On a phone a shell in flight changes about 16 columns of a 1560-wide
/// strip a frame, and the whole strip (375 KB) was sent for it; an inset
/// there is 47 KB.
pub fn inset_w(w: i32) -> i32 {
    (w / 8).max(64).min(w)
}

/// Fill `rows` (whole rows of `w` pixels) from columns `x..x + w` of
/// `frame`, a frame `frame_w` pixels wide, starting at its row `y`.
///
/// `frame` and `rows` are RGBA8. This is the copy a strip, an inset or the
/// whole frame makes into its upload buffer (`game`'s `Layer` calls it).
/// When `w == frame_w` the rows are contiguous and the copy is one slice;
/// otherwise each row is copied on its own.
///
/// `frame_w`, `x`, `w` and `y` are pixel counts and must not be negative.
/// A cast to `usize` would wrap a negative count into a huge index and read
/// some other column, so each goes through [`usize::try_from`] and a
/// negative one panics.
pub fn copy_window(rows: &mut [u8], frame: &[u8], frame_w: i32, x: i32, w: i32, y: i32) {
    let frame_w = pixels(frame_w);
    let x = pixels(x);
    let w = pixels(w);
    let y = pixels(y);
    let stride = frame_w * 4;
    let from = y * stride;
    if w == frame_w {
        rows.copy_from_slice(&frame[from..from + rows.len()]);
        return;
    }
    let n = w * 4;
    for (r, row) in rows.chunks_exact_mut(n).enumerate() {
        let at = from + r * stride + x * 4;
        row.copy_from_slice(&frame[at..at + n]);
    }
}

/// `n` as a `usize`. Panics if `n` is negative: see [`copy_window`].
fn pixels(n: i32) -> usize {
    usize::try_from(n).expect("a pixel count is non-negative")
}

/// Which textures hold what is on screen: the whole-frame texture, with
/// some strips drawn over it, and over either a strip's inset.
///
/// The rules that keep the screen right. A strip's *base* is its own
/// texture if it is shown, and its rows of the whole-frame texture if not;
/// a strip is shown exactly when it was uploaded after the last whole-frame
/// upload. A strip may also have an *inset*: a texture a few columns wide
/// ([`inset_w`]), drawn over the base at the columns it was last uploaded
/// from. Every pixel of a strip that changed after its base was uploaded
/// lies within its inset's columns, so the base outside them and the inset
/// within them are together the strip's latest rows. A change that does
/// not fit sends the strip (or the whole frame) and drops the inset.
#[derive(Default)]
pub struct Layers {
    shown: [bool; STRIPS],
    /// The first column of each strip's inset, if it has one.
    inset: [Option<i32>; STRIPS],
}

/// What to send of one strip, from [`Layers::plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Up {
    /// Nothing: it did not change.
    No,
    /// The strip's own texture; it is now shown, without an inset.
    Strip,
    /// The strip's inset, from these columns on.
    Inset(i32),
}

/// What to upload this frame, from [`Layers::plan`].
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing changed.
    Nothing,
    /// Update the whole-frame texture; every strip is now hidden.
    Whole,
    /// Update these strips or their insets.
    Strips([Up; STRIPS]),
}

impl Layers {
    /// Whether strip `i`'s own texture is drawn over the whole-frame one.
    pub fn shown(&self, i: usize) -> bool {
        self.shown[i]
    }

    /// The first column of strip `i`'s inset, if one is drawn over it.
    pub fn inset(&self, i: usize) -> Option<i32> {
        self.inset[i]
    }

    /// The rows `[start, end)` to draw from the whole-frame texture, in runs:
    /// those of every strip not shown. With [`shown`](Self::shown) strips
    /// drawn from their own textures, every row of a frame `h` tall is drawn
    /// once.
    pub fn whole_rows(&self, h: i32) -> Vec<(i32, i32)> {
        let mut runs: Vec<(i32, i32)> = Vec::new();
        for i in (0..STRIPS).filter(|&i| !self.shown[i]) {
            let (y0, y1) = rows(h, i);
            match runs.last_mut() {
                Some(last) if last.1 == y0 => last.1 = y1,
                _ => runs.push((y0, y1)),
            }
        }
        runs
    }

    /// Start over: the whole-frame texture holds the frame, no strip shown.
    pub fn reset(&mut self) {
        *self = Layers::default();
    }

    /// Decide this frame's uploads from the columns each strip changed in
    /// ([`Shadow::take_changed`]) in a frame `w` pixels wide, and note what
    /// will then be shown. The second value is whether what is drawn from
    /// where changed, so the node must draw again.
    pub fn plan(&mut self, changed: [Option<(i32, i32)>; STRIPS], w: i32) -> (Plan, bool) {
        let n = changed.iter().flatten().count();
        let before = (self.shown, self.inset);
        let plan = if n == 0 {
            Plan::Nothing
        } else if n > WHOLE_ABOVE {
            self.reset();
            Plan::Whole
        } else {
            let iw = inset_w(w);
            let mut ups = [Up::No; STRIPS];
            for (i, columns) in changed.iter().enumerate() {
                let Some((x0, x1)) = *columns else {
                    continue;
                };
                ups[i] = match self.inset[i] {
                    // Within the inset it has: the base is still right
                    // everywhere else.
                    Some(x) if x <= x0 && x1 <= x + iw => Up::Inset(x),
                    // No inset: the base is right everywhere but here, so
                    // one about the change makes the strip whole. (An inset
                    // as wide as the frame would be the strip, uploaded
                    // without hiding the base.)
                    None if x1 - x0 <= iw && iw < w => {
                        let x = (x0 - (iw - (x1 - x0)) / 2).clamp(0, w - iw);
                        self.inset[i] = Some(x);
                        Up::Inset(x)
                    }
                    // Too wide, or outside the inset: the base itself.
                    _ => {
                        self.shown[i] = true;
                        self.inset[i] = None;
                        Up::Strip
                    }
                };
            }
            Plan::Strips(ups)
        };
        (plan, (self.shown, self.inset) != before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_cover_every_row_once_in_order() {
        for h in [1, 7, 12, 179, 180, 181, 360] {
            let mut next = 0;
            for i in 0..STRIPS {
                let (a, b) = rows(h, i);
                assert_eq!(a, next, "h={h} strip {i} starts where the last ended");
                assert!(b >= a);
                next = b;
            }
            assert_eq!(next, h, "h={h}: the last strip ends at the bottom");
        }
    }

    #[test]
    fn a_180_row_frame_is_cut_into_15_row_strips() {
        assert!((0..STRIPS).all(|i| {
            let (a, b) = rows(180, i);
            b - a == 15
        }));
    }

    /// Model the screen with a version number per column of each strip and
    /// check, over many random frames, that what is drawn always matches the
    /// frame: from the whole-frame texture, a strip's own, or its inset.
    #[test]
    fn the_screen_always_shows_the_latest_frame() {
        const W: usize = 640;
        let iw = inset_w(W as i32) as usize;
        assert!(iw < W, "the test must exercise insets");
        let mut layers = Layers::default();
        let mut frame = vec![[0u32; W]; STRIPS]; // the version of each column
        let mut whole = frame.clone(); // what the whole-frame texture holds
        let mut strip = frame.clone(); // what each strip texture holds
        let mut inset = vec![vec![0u32; iw]; STRIPS]; // and each inset
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut wholes, mut strips_up, mut insets_up) = (0, 0, 0);
        for step in 0..20000 {
            let r = next();
            // Mostly a few strips, sometimes all of them (a pan).
            let pan = r.is_multiple_of(25);
            let mut changed = [None; STRIPS];
            for (i, c) in changed.iter_mut().enumerate() {
                if !(pan || (r >> (i + 8)).is_multiple_of(9)) {
                    continue;
                }
                // Mostly a few columns near where the last change was (a
                // shell in flight), sometimes anywhere, sometimes wide.
                let q = next();
                let width = match q % 10 {
                    0 => 1 + (q >> 8) as usize % W,
                    _ => 1 + (q >> 8) as usize % 24,
                };
                let x0 = match (q >> 4) % 4 {
                    0 => (q >> 32) as usize % (W - width + 1),
                    _ => ((step * 5 + i * 40) % W).min(W - width),
                };
                for v in &mut frame[i][x0..x0 + width] {
                    *v += 1;
                }
                *c = Some((x0 as i32, (x0 + width) as i32));
            }
            match layers.plan(changed, W as i32).0 {
                Plan::Nothing => {}
                Plan::Whole => {
                    whole.clone_from(&frame);
                    wholes += 1;
                }
                Plan::Strips(ups) => {
                    for (i, up) in ups.into_iter().enumerate() {
                        match up {
                            Up::No => assert!(changed[i].is_none(), "step {step}"),
                            Up::Strip => {
                                strip[i] = frame[i];
                                strips_up += 1;
                            }
                            Up::Inset(x) => {
                                let x = x as usize;
                                inset[i].copy_from_slice(&frame[i][x..x + iw]);
                                insets_up += 1;
                            }
                        }
                    }
                }
            }
            for i in 0..STRIPS {
                let base = if layers.shown(i) {
                    &strip[i]
                } else {
                    &whole[i]
                };
                for x in 0..W {
                    let drawn = match layers.inset(i) {
                        Some(x0) if (x0 as usize..x0 as usize + iw).contains(&x) => {
                            inset[i][x - x0 as usize]
                        }
                        _ => base[x],
                    };
                    assert_eq!(
                        drawn, frame[i][x],
                        "step {step}: strip {i} column {x} is stale"
                    );
                }
            }
            // And each row comes from one base only: the whole frame's
            // under a hidden strip, the strip's own under a shown one.
            let h = 180;
            let mut from = vec![0; h as usize];
            for (y0, y1) in layers.whole_rows(h) {
                (y0..y1).for_each(|y| from[y as usize] += 1);
            }
            for i in (0..STRIPS).filter(|&i| layers.shown(i)) {
                let (y0, y1) = rows(h, i);
                (y0..y1).for_each(|y| from[y as usize] += 1);
            }
            assert!(from.iter().all(|&n| n == 1), "step {step}: {from:?}");
        }
        assert!(wholes > 0, "the test must exercise whole-frame uploads");
        assert!(strips_up > 0, "and strip uploads");
        assert!(
            insets_up > strips_up,
            "and mostly insets: {insets_up} to {strips_up}"
        );
    }

    #[test]
    fn the_whole_frame_is_drawn_in_runs_around_shown_strips() {
        let mut layers = Layers::default();
        assert_eq!(layers.whole_rows(180), [(0, 180)]);
        // Changed right across, so the strips themselves go up.
        let mut some = [None; STRIPS];
        some[0] = Some((0, 640));
        some[5] = Some((0, 640));
        layers.plan(some, 640);
        assert_eq!(layers.whole_rows(180), [(15, 75), (90, 180)]);
        layers.plan([Some((0, 640)); STRIPS], 640);
        assert_eq!(
            layers.whole_rows(180),
            [(0, 180)],
            "a whole upload hides them"
        );
    }

    #[test]
    fn the_shadow_knows_which_strips_are_wholly_transparent() {
        let (w, h) = (4, 24);
        let mut frame = vec![0u8; (w * h * 4) as usize];
        let mut shadow = Shadow::default();
        shadow.reset(&frame, w, h);
        assert_eq!(shadow.all_tiles(), [0; STRIPS]);
        // One opaque pixel in strip 5's last row.
        let (_, y1) = rows(h, 5);
        let at = (((y1 - 1) * w + 3) * 4) as usize;
        frame[at..at + 4].copy_from_slice(&[9, 9, 9, 255]);
        assert!(shadow.take_if_changed(&frame, 5, |_| Written::all(w)));
        assert!(!shadow.empty(5));
        // Four columns over 32 tiles: column 3 is the last tile's.
        assert_eq!(shadow.tiles(5), 1 << 31);
        assert!((0..STRIPS).filter(|&i| i != 5).all(|i| shadow.empty(i)));
        // Unchanged strips keep their answer; cleared again, empty again.
        frame[at + 3] = 0;
        assert!(shadow.take_if_changed(&frame, 5, |_| Written::all(w)));
        assert!(shadow.empty(5));
        frame[at + 3] = 255;
        shadow.reset(&frame, w, h);
        assert!(!shadow.empty(5) && shadow.empty(4));
    }

    #[test]
    fn tiles_cover_every_column_once_and_mark_where_pixels_are() {
        for w in [32, 100, 1280, 1500] {
            let mut next = 0;
            for t in 0..TILES {
                let (a, b) = tile_columns(w, t);
                assert_eq!(a, next, "w={w} tile {t}");
                assert!(b > a, "w={w}: no tile is empty");
                next = b;
            }
            assert_eq!(next, w);
        }
        let (w, h) = (64, 12);
        let mut frame = vec![0u8; (w * h * 4) as usize];
        // Strip 2 is row 2: pixels in tiles 0, 1 and 31 (2 columns a tile).
        for x in [0, 3, 63] {
            frame[((2 * w + x) * 4 + 3) as usize] = 255;
        }
        let mut shadow = Shadow::default();
        shadow.reset(&frame, w, h);
        assert_eq!(shadow.tiles(2), 0b11 | 1 << 31);
        assert_eq!(
            tile_runs(shadow.tiles(2)).collect::<Vec<_>>(),
            [(0, 2), (31, 32)]
        );
        assert_eq!(tile_runs(0).count(), 0);
        assert_eq!(tile_runs(u32::MAX).collect::<Vec<_>>(), [(0, TILES)]);
    }

    #[test]
    fn a_pan_uploads_once_and_hides_the_strips() {
        let (w, all) = (640, Some((0, 640)));
        let mut layers = Layers::default();
        let mut one = [None; STRIPS];
        one[3] = all;
        let mut up = [Up::No; STRIPS];
        up[3] = Up::Strip;
        assert_eq!(layers.plan(one, w), (Plan::Strips(up), true));
        assert_eq!(
            layers.plan(one, w),
            (Plan::Strips(up), false),
            "already shown"
        );
        assert_eq!(layers.plan([None; STRIPS], w), (Plan::Nothing, false));
        assert_eq!(layers.plan([all; STRIPS], w), (Plan::Whole, true));
        assert!(!layers.shown(3));
        assert_eq!(layers.plan([all; STRIPS], w), (Plan::Whole, false));
    }

    #[test]
    fn a_small_change_goes_up_as_an_inset_until_it_leaves_it() {
        let w = 640; // insets of 80 columns
        assert_eq!(inset_w(w), 80);
        let mut layers = Layers::default();
        let plan = |layers: &mut Layers, columns| {
            let mut changed = [None; STRIPS];
            changed[2] = Some(columns);
            let (plan, redraw) = layers.plan(changed, w);
            let Plan::Strips(ups) = plan else {
                panic!("{plan:?}")
            };
            (ups[2], redraw)
        };
        // 16 columns change: an inset about them, the base left alone.
        assert_eq!(plan(&mut layers, (300, 316)), (Up::Inset(268), true));
        assert!(
            !layers.shown(2),
            "the whole-frame texture is still its base"
        );
        // Within the inset: the same columns again, nothing drawn anew.
        assert_eq!(plan(&mut layers, (310, 340)), (Up::Inset(268), false));
        // Past its edge: the strip itself, and the inset is dropped.
        assert_eq!(plan(&mut layers, (340, 356)), (Up::Strip, true));
        assert!(layers.shown(2) && layers.inset(2).is_none());
        // Then an inset again, over the strip.
        assert_eq!(plan(&mut layers, (345, 361)), (Up::Inset(313), true));
        assert!(layers.shown(2));
        // A change too wide for one sends the strip.
        assert_eq!(plan(&mut layers, (100, 400)), (Up::Strip, true));
        // At the frame's edges the inset stays inside it.
        assert_eq!(plan(&mut layers, (0, 4)), (Up::Inset(0), true));
        assert_eq!(plan(&mut layers, (630, 640)), (Up::Strip, true));
        assert_eq!(plan(&mut layers, (630, 640)), (Up::Inset(560), true));
    }

    #[test]
    fn take_changed_names_the_columns_that_differ() {
        let (w, h) = (40, 24);
        let mut shadow = Shadow::default();
        let mut f = frame(w, h, 0);
        shadow.reset(&f, w, h);
        let all = |_| Written::all(w);
        assert_eq!(shadow.take_changed(&f, 4, all), None);
        // Rows 8 and 9 are strip 4: pixels at columns 7 and 30.
        f[(8 * w as usize + 7) * 4 + 1] = 9;
        f[(9 * w as usize + 30) * 4 + 3] = 255;
        assert_eq!(shadow.take_changed(&f, 4, all), Some((7, 31)));
        assert_eq!(shadow.take_changed(&f, 4, all), None, "taken");
        f[(9 * w as usize + 30) * 4 + 3] = 0;
        assert_eq!(shadow.take_changed(&f, 4, all), Some((30, 31)));
    }

    proptest::proptest! {
        /// Comparing and copying only within the frame's and the shadow's
        /// written columns finds exactly the strips a whole comparison
        /// does, names exactly the columns from the first that differs to
        /// the last, and leaves the shadow holding the frame.
        #[test]
        fn comparing_written_columns_is_comparing_everything(
            frames in proptest::collection::vec(
                proptest::collection::vec((0i32..20, 0i32..24, 0u8..3), 0..12), 1..8),
        ) {
            let (w, h) = (20, 24);
            let mut shadow = Shadow::default();
            let mut whole = Shadow::default();
            shadow.reset(&vec![0; (w * h * 4) as usize], w, h);
            whole.reset(&vec![0; (w * h * 4) as usize], w, h);
            for pixels in frames {
                // A frame of a few pixels, and per row the columns it was
                // drawn in, a little wider than what it holds.
                let mut f = vec![0u8; (w * h * 4) as usize];
                let mut cols = vec![Written::NONE; h as usize];
                for (x, y, v) in pixels {
                    let at = ((y * w + x) * 4) as usize;
                    f[at..at + 4].copy_from_slice(&[v, v, v, if v == 0 { 0 } else { 255 }]);
                    let c = &mut cols[y as usize];
                    *c = c.union(Written::span(w, x - 1, x + 2));
                }
                for i in 0..STRIPS {
                    // The columns that differ from the frame before, by
                    // looking at every pixel of the strip.
                    let (y0, y1) = rows(h, i);
                    let differs = |x: i32| {
                        (y0..y1).any(|y| {
                            let at = ((y * w + x) * 4) as usize;
                            f[at..at + 4] != whole.bytes[at..at + 4]
                        })
                    };
                    let first = (0..w).find(|&x| differs(x));
                    let last = (0..w).rev().find(|&x| differs(x));
                    let want = first.zip(last).map(|(a, b)| (a, b + 1));
                    let a = shadow.take_changed(&f, i, |y| cols[y as usize]);
                    let b = whole.take_changed(&f, i, |_| Written::all(w));
                    proptest::prop_assert_eq!(a, want, "strip {} by its written columns", i);
                    proptest::prop_assert_eq!(b, want, "strip {} whole", i);
                    proptest::prop_assert_eq!(shadow.tiles(i), whole.tiles(i));
                }
                proptest::prop_assert!(shadow.bytes == f);
            }
        }
    }

    fn frame(w: i32, h: i32, fill: u8) -> Vec<u8> {
        vec![fill; (w * h * 4) as usize]
    }

    #[test]
    fn only_the_strip_with_a_changed_pixel_is_dirty_and_only_once() {
        let (w, h) = (8, 24);
        let mut shadow = Shadow::default();
        assert!(!shadow.fits(w, h));
        let mut f = frame(w, h, 0);
        shadow.reset(&f, w, h);
        assert!(shadow.fits(w, h));
        assert!(!shadow.fits(w + 1, h), "a resize no longer fits");

        // One pixel on row 9: 24 rows / 12 strips = 2 rows each, so strip 4.
        f[(9 * w as usize + 3) * 4] = 255;
        let dirty: Vec<usize> = (0..STRIPS)
            .filter(|&i| shadow.take_if_changed(&f, i, |_| Written::all(w)))
            .collect();
        assert_eq!(dirty, [4]);
        // Taken: the same frame again changes nothing.
        assert!((0..STRIPS).all(|i| !shadow.take_if_changed(&f, i, |_| Written::all(w))));
    }

    /// The bytes `Layer::copy` used to write. A known frame, so a shifted
    /// window fails by inspection, and the full width, which is the one-slice
    /// path.
    #[test]
    fn copy_window_copies_those_columns_and_the_whole_width_in_one_slice() {
        let fw = 5;
        let mut frame = vec![0u8; 5 * 3 * 4];
        for y in 0..3 {
            for x in 0..5 {
                let i = (y * 5 + x) * 4;
                frame[i..i + 4].copy_from_slice(&[x as u8, y as u8, 7, 9]);
            }
        }
        let mut rows = vec![0u8; 3 * 2 * 4];
        copy_window(&mut rows, &frame, fw, 1, 3, 1);
        assert_eq!(
            rows,
            [
                1, 1, 7, 9, 2, 1, 7, 9, 3, 1, 7, 9, //
                1, 2, 7, 9, 2, 2, 7, 9, 3, 2, 7, 9,
            ]
        );
        let mut rows = vec![0u8; 5 * 4];
        copy_window(&mut rows, &frame, fw, 0, fw, 1);
        assert_eq!(rows, frame[5 * 4..10 * 4]);
    }

    /// A negative count used to wrap through `as usize`. It panics instead,
    /// including on the full-width path, which does not otherwise read `x`.
    #[test]
    fn a_negative_pixel_count_panics_instead_of_wrapping() {
        let frame = vec![0u8; 8 * 4];
        let run = |fw, x, w, y| {
            let mut rows = vec![0u8; 8 * 4];
            copy_window(&mut rows, &frame, fw, x, w, y);
        };
        for args in [
            (-1, 0, 2, 0),
            (8, -1, 2, 0),
            (8, 0, -2, 0),
            (8, 0, 2, -1),
            // Full width, so `x` is not used as an index. It still must not wrap.
            (8, -1, 8, 0),
        ] {
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(args.0, args.1, args.2, args.3);
            }));
            assert!(caught.is_err(), "{args:?}");
        }
    }

    proptest::proptest! {
        /// Any in-range window is exactly those pixels, full width and inset
        /// alike. This is the contract `Layer::copy` had.
        #[test]
        fn copy_window_is_the_pixels_of_that_window(
            fw in 1i32..40,
            h in 1i32..20,
            full in proptest::bool::ANY,
            x_num in 0u32..64,
            w_num in 0u32..64,
            y_num in 0u32..64,
            rh_num in 0u32..64,
        ) {
            // Inside the frame, so every case is a window the game can ask
            // for. `full` takes the one-slice path; the rest is narrower
            // (a frame one pixel wide has no narrower window).
            let (x, w) = if full {
                (0, fw)
            } else {
                let x = (x_num as i32) % fw;
                let room = fw - x;
                let w = if room == 1 {
                    1
                } else {
                    1 + (w_num as i32) % (room - 1)
                };
                (x, w)
            };
            let y = (y_num as i32) % h;
            let rows_h = 1 + (rh_num as i32) % (h - y);
            let mut frame = vec![0u8; (fw * h * 4) as usize];
            for (i, b) in frame.iter_mut().enumerate() {
                *b = (i % 251) as u8;
            }
            let mut rows = vec![0u8; (w * rows_h * 4) as usize];
            copy_window(&mut rows, &frame, fw, x, w, y);
            let n = (w * 4) as usize;
            for r in 0..rows_h {
                let at = ((y + r) as usize * fw as usize + x as usize) * 4;
                proptest::prop_assert_eq!(&rows[(r as usize) * n..][..n], &frame[at..at + n]);
            }
        }
    }
}
