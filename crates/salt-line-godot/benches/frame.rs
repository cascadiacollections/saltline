//! Benchmarks (divan): `cargo bench -p salt-line-godot --bench frame`.
//!
//! The per-frame work in this crate, which the sim bench does not cover:
//! telling which columns of a strip changed (`Shadow::take_changed`),
//! painting (`Canvas::fill`, `Canvas::blit`) and copying the bytes a strip,
//! an inset or the whole frame uploads (`strips::copy_window`). The texture
//! upload itself is the engine's, measured on a phone; see `strips`.
//!
//! Two sizes, the ones a phone pays. `320` is the narrow internal buffer
//! (320×180). `1560` is a detailed frame, 390×180 logical at 4×, the
//! 1560×720 buffer `strips` measures uploads against.
//!
//! Benchmarks assert nothing; compare runs by hand before and after a change
//! to the raster or the upload copy. Inputs go through `black_box` so the
//! optimiser cannot fold a constant frame into nothing. The buffers are
//! mutated in place, so each benchmark runs on the current thread
//! (`Bencher::bench_local`), the way a frame does.

use divan::{black_box, Bencher};
use salt_line_godot::palette::{slot, Palette};
use salt_line_godot::raster::{Canvas, Sprite, Written};
use salt_line_godot::sprites::BARREL_FRAME;
use salt_line_godot::strips::{self, Shadow};
use salt_line_sim::{SCREEN_H, SCREEN_W_MIN};

fn main() {
    divan::main();
}

/// `SCREEN_W_MIN` by `SCREEN_H`, in pixels.
const NARROW_W: i32 = SCREEN_W_MIN as i32;
/// 390×`SCREEN_H` logical at 4×: the detailed phone frame.
const DETAILED_W: i32 = 390 * 4;
/// Columns a shell in flight dirties in one strip. See `strips`.
const SHELL_COLS: i32 = 16;
/// Strip index 6 of the 12.
const STRIP: usize = 6;

fn dims(pixel_w: i32) -> (i32, i32) {
    let rows = SCREEN_H as i32;
    match pixel_w {
        NARROW_W => (pixel_w, rows),
        DETAILED_W => (pixel_w, rows * 4),
        _ => panic!("benchmark frame width {pixel_w}"),
    }
}

fn canvas(pixel_w: i32) -> Canvas {
    let (w, h) = dims(pixel_w);
    if w == DETAILED_W {
        Canvas::detailed(w / 4, h / 4)
    } else {
        Canvas::new(w, h)
    }
}

/// Every byte written, so the buffer is not a shared zero page.
fn painted(pixel_w: i32) -> Vec<u8> {
    let (w, h) = dims(pixel_w);
    let mut bytes = vec![0u8; (w as usize) * (h as usize) * 4];
    for (i, px) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *px = [(i % 251) as u8, (i / 251 % 251) as u8, 40, 255];
    }
    bytes
}

/// `frame` with [`SHELL_COLS`] columns of strip [`STRIP`] changed.
fn with_shell(frame: &[u8], pixel_w: i32) -> Vec<u8> {
    let mut other = frame.to_vec();
    let h = dims(pixel_w).1;
    let (y0, y1) = strips::rows(h, STRIP);
    let x0 = pixel_w / 3;
    for y in y0..y1 {
        for x in x0..x0 + SHELL_COLS {
            let i = ((y * pixel_w + x) * 4) as usize;
            other[i] ^= 0xff;
        }
    }
    other
}

/// The columns `take_changed` is told were drawn. A shell is one tile span;
/// an unchanged strip that was filled is the whole row.
fn mask(pixel_w: i32, changed: bool) -> Written {
    if changed {
        let x0 = pixel_w / 3;
        Written::span(pixel_w, x0, x0 + SHELL_COLS)
    } else {
        Written::all(pixel_w)
    }
}

fn bench_take_changed(bencher: Bencher, pixel_w: i32, changed: bool) {
    let frame = painted(pixel_w);
    let shell = with_shell(&frame, pixel_w);
    let mut shadow = Shadow::default();
    shadow.reset(&frame, pixel_w, dims(pixel_w).1);
    // `reset` marks every column. The first comparison stores the mask the
    // caller passes, and that is the steady state the samples should see.
    let _ = shadow.take_changed(&frame, STRIP, |_| mask(pixel_w, changed));
    let mut use_shell = changed;
    bencher.bench_local(|| {
        let src = if use_shell {
            shell.as_slice()
        } else {
            frame.as_slice()
        };
        use_shell = changed && !use_shell;
        black_box(shadow.take_changed(black_box(src), STRIP, |_| mask(pixel_w, changed)))
    });
}

/// A strip the shadow already holds. Most strips in a frame are this: the
/// compare finds nothing and copies nothing.
#[divan::bench(args = [NARROW_W, DETAILED_W])]
fn take_an_unchanged_strip(bencher: Bencher, pixel_w: i32) {
    bench_take_changed(bencher, pixel_w, false);
}

/// Sixteen columns of one strip differ, and only that tile span is compared.
/// A shell in flight.
#[divan::bench(args = [NARROW_W, DETAILED_W])]
fn take_a_shell_strip(bencher: Bencher, pixel_w: i32) {
    bench_take_changed(bencher, pixel_w, true);
}

/// The whole buffer to the sky colour, as a sky fill and a menu fill do.
#[divan::bench(args = [NARROW_W, DETAILED_W])]
fn fill_a_frame(bencher: Bencher, pixel_w: i32) {
    let mut canvas = canvas(pixel_w);
    let sky = Palette::default().get(slot::SKY_HI);
    bencher.bench_local(|| {
        canvas.fill(black_box(sky));
        black_box(canvas.bytes()[0])
    });
}

/// One barrel frame at a fixed aim, the sprite drawn every frame the gun is
/// up. On the detailed frame the blit is the 4× source art.
#[divan::bench(args = [NARROW_W, DETAILED_W])]
fn blit_a_barrel(bencher: Bencher, pixel_w: i32) {
    let mut canvas = canvas(pixel_w);
    let sprite = barrel();
    bencher.bench_local(|| {
        canvas.blit(black_box(&sprite), black_box(40), black_box(120));
        black_box(canvas.bytes()[0])
    });
}

#[derive(Clone, Copy)]
enum Window {
    Whole,
    Strip,
    Inset,
}

fn bench_copy(bencher: Bencher, pixel_w: i32, window: Window) {
    let frame = painted(pixel_w);
    let h = dims(pixel_w).1;
    let (y0, y1) = strips::rows(h, STRIP);
    let (x, w, y, rows_h) = match window {
        Window::Whole => (0, pixel_w, 0, h),
        Window::Strip => (0, pixel_w, y0, y1 - y0),
        Window::Inset => {
            let iw = strips::inset_w(pixel_w);
            ((pixel_w / 3).min(pixel_w - iw), iw, y0, y1 - y0)
        }
    };
    let mut rows = vec![0u8; (w as usize) * (rows_h as usize) * 4];
    bencher.bench_local(|| {
        strips::copy_window(
            &mut rows,
            black_box(frame.as_slice()),
            black_box(pixel_w),
            black_box(x),
            black_box(w),
            black_box(y),
        );
        black_box(rows[0])
    });
}

/// `Plan::Whole`: one slice of every row.
#[divan::bench(args = [NARROW_W, DETAILED_W])]
fn copy_a_whole_frame(bencher: Bencher, pixel_w: i32) {
    bench_copy(bencher, pixel_w, Window::Whole);
}

/// `Up::Strip`: one slice of one strip's rows. The full-width path, shorter.
#[divan::bench(args = [NARROW_W, DETAILED_W])]
fn copy_a_strip(bencher: Bencher, pixel_w: i32) {
    bench_copy(bencher, pixel_w, Window::Strip);
}

/// `Up::Inset`: each row of the inset copied out of the wide frame.
#[divan::bench(args = [NARROW_W, DETAILED_W])]
fn copy_an_inset(bencher: Bencher, pixel_w: i32) {
    bench_copy(bencher, pixel_w, Window::Inset);
}

/// A 28×28 barrel frame, sparse the way the authored frames are, plus the
/// 4× art a detailed canvas blits.
fn barrel() -> Sprite {
    let side = BARREL_FRAME;
    let hull = Palette::default().get(slot::HULL);
    let mut px = vec![0u8; (side * side * 4) as usize];
    for y in 0..side {
        for x in 0..side {
            if (6..26).contains(&x) && (y - 4 - x / 4).unsigned_abs() <= 1 {
                let i = ((y * side + x) * 4) as usize;
                px[i..i + 4].copy_from_slice(&hull);
            }
        }
    }
    let detail_side = side * 4;
    let mut detail = vec![0u8; (detail_side * detail_side * 4) as usize];
    for y in 0..detail_side {
        for x in 0..detail_side {
            let s = (((y / 4) * side + x / 4) * 4) as usize;
            if px[s + 3] != 0 {
                let d = ((y * detail_side + x) * 4) as usize;
                detail[d..d + 4].copy_from_slice(&hull);
            }
        }
    }
    Sprite {
        w: side,
        h: side,
        px,
        detail: Some(Box::new(Sprite {
            w: detail_side,
            h: detail_side,
            px: detail,
            detail: None,
            rows: Default::default(),
        })),
        rows: Default::default(),
    }
}
