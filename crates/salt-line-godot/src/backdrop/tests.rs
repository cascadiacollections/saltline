//! The layered frame must equal the flat frame, pixel for pixel. See the
//! module docs for why it should; these check that it does.

use super::*;
use crate::app::{Game, Mode};
use crate::cli::{DevArgs, PHONE_WINDOW};
use crate::input::Intents;
use crate::render::{frame, Art, Cache};
use crate::save_format::Save;
use crate::touch::Button;
use salt_line_sim::modifiers::Modifier;
use salt_line_sim::Vec2;

const DESKTOP: (i32, i32) = (1280, 720);

/// One game drawn both ways every frame, at both canvas scales (the
/// native 1x and the detailed 4x the game draws), with a canvas and a
/// cache for each kept across frames as the node keeps them, so stale
/// pixels and stale layers would show.
struct Both {
    art: Art,
    /// Per scale: the flat frame and the layered one.
    pairs: Vec<[(Canvas, Cache, Vec<Button>); 2]>,
    /// Per scale: a layered canvas that keeps its last frame
    /// (`render::frame_kept`), to hold against the one drawn afresh.
    kept: Vec<(Canvas, Cache, Vec<Button>)>,
    /// Of the layered frames, the strips `frame_kept` drew again (at the
    /// first scale), and how many frames drew none.
    strips_redrawn: usize,
    frames_kept_whole: usize,
    /// Frames checked (at the first scale), and how many of them were
    /// layered.
    frames: usize,
    shown: usize,
    outlined: usize,
    /// Layered frames whose camera was off `play.cam_x`: the landing shake.
    shaken: usize,
}

impl Both {
    fn new() -> Self {
        let pair = |canvas: fn(i32, i32) -> Canvas| {
            let mut layered = Cache::default();
            layered.backdrop.layered = true;
            [
                (canvas(1, 1), Cache::default(), Vec::new()),
                (canvas(1, 1), layered, Vec::new()),
            ]
        };
        let kept = |canvas: fn(i32, i32) -> Canvas| {
            let mut layered = Cache::default();
            layered.backdrop.layered = true;
            (canvas(1, 1), layered, Vec::new())
        };
        Both {
            art: Art::default(),
            pairs: vec![pair(Canvas::new), pair(Canvas::detailed)],
            kept: vec![kept(Canvas::new), kept(Canvas::detailed)],
            strips_redrawn: 0,
            frames_kept_whole: 0,
            frames: 0,
            shown: 0,
            outlined: 0,
            shaken: 0,
        }
    }

    /// The layered cache at the first scale.
    fn layered(&self) -> &Backdrop {
        &self.pairs[0][1].1.backdrop
    }

    /// Draw `g` both ways at each scale and insist they agree.
    fn check(&mut self, g: &Game, what: &str) {
        let (w, h) = (g.display.buffer_w, g.display.buffer_h);
        for (n, ([(fc, fcache, fb), (lc, lcache, lb)], (kc, kcache, kb))) in
            self.pairs.iter_mut().zip(&mut self.kept).enumerate()
        {
            let scale = fc.scale();
            fc.resize(w, h);
            frame(g, &self.art, fc, fb, fcache);
            lc.resize(w, h);
            frame(g, &self.art, lc, lb, lcache);

            let backdrop = &lcache.backdrop;
            assert!(
                lc.bytes()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[3] == 0 || p[3] == 255),
                "{what} at scale {scale}: the overlay has a pixel neither transparent nor opaque"
            );
            let got = backdrop.composite(lc);
            if got != fc.bytes() {
                let pw = fc.pixel_w();
                let i = got
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(fc.bytes().as_chunks::<4>().0)
                    .position(|(a, b)| a != b)
                    .unwrap_or(0) as i32;
                panic!(
                    "{what} at scale {scale}, frame {}: layered differs from flat first at \
                     display pixel ({}, {}) in a {w}x{h} buffer (shown {:?})",
                    self.frames,
                    i % pw,
                    i / pw,
                    backdrop.shown(),
                );
            }
            assert_eq!(fb.len(), lb.len(), "{what}: the same buttons");

            // The canvas that keeps its strips holds exactly the frame
            // drawn afresh, with the same rows marked and the same buttons.
            kc.resize(w, h);
            let redrawn = crate::render::frame_kept(g, &self.art, kc, kb, kcache);
            if kc.bytes() != lc.bytes() {
                let pw = lc.pixel_w();
                let i = kc
                    .bytes()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(lc.bytes().as_chunks::<4>().0)
                    .position(|(a, b)| a != b)
                    .unwrap_or(0) as i32;
                panic!(
                    "{what} at scale {scale}, frame {}: the kept canvas differs from the frame \
                     drawn afresh first at display pixel ({}, {}) in a {w}x{h} buffer \
                     (redrawn {redrawn:?})",
                    self.frames,
                    i % pw,
                    i / pw,
                );
            }
            assert!(
                (0..lc.pixel_h()).all(|y| kc.written(y) == lc.written(y)),
                "{what} at scale {scale}: the kept canvas marks other columns written"
            );
            assert_eq!(kb.len(), lb.len(), "{what}: the same buttons, kept");
            // A layered frame keeps its strips; a flat one is drawn whole,
            // and once: the dry pass never has to be thrown away. (A frame
            // that draws nothing at all keeps every strip.)
            use crate::raster::Probed;
            let layered = lcache.backdrop.shown().is_some();
            assert!(
                match redrawn {
                    Probed::Strips(0) => true,
                    Probed::Strips(_) | Probed::Redrawn(_) => layered,
                    _ => !layered,
                },
                "{what} at scale {scale}: {redrawn:?} of a frame layered {layered}"
            );
            assert_ne!(redrawn, Probed::Lost, "{what} at scale {scale}");
            if n == 0 && g.view().cam_x != g.play.cam_x {
                self.shaken += 1;
            }
            match (n, redrawn) {
                (0, Probed::Strips(mask)) => {
                    self.strips_redrawn += mask.count_ones() as usize;
                    self.frames_kept_whole += usize::from(mask == 0);
                }
                // Drawn whole, hashing as it went.
                (0, Probed::Redrawn(_)) => self.strips_redrawn += crate::strips::STRIPS,
                _ => {}
            }
        }
        let shown = self.layered().shown();
        self.frames += 1;
        self.shown += usize::from(shown.is_some());
        self.outlined += usize::from(shown.is_some_and(|s| s.outline));
    }
}

fn intents(window: (i32, i32)) -> Intents {
    Intents {
        window,
        today: 20_000,
        ..Intents::default()
    }
}

/// Play `g` for `seconds` at `fps`, checking every frame.
fn play(both: &mut Both, g: &mut Game, window: (i32, i32), seconds: f64, fps: f64, what: &str) {
    for _ in 0..(seconds * fps) as usize {
        g.tick(1.0 / fps, &intents(window));
        both.check(g, what);
    }
}

fn game(window: (i32, i32), touch: bool) -> Game {
    let mut g = Game::new(touch, Save::default());
    g.fit_display(window, (0, 0));
    g.input.touch_active = touch;
    g
}

/// The autopilot's run, as the profiling build plays it, at a phone's
/// width with touch controls and at a desktop's without: shots, craters,
/// collapses, the landing shake (to both sides of the world's left edge),
/// screen clears and drafts.
#[test]
fn an_autopiloted_run_is_the_same_layered() {
    for (window, touch, seed, miss) in [
        (PHONE_WINDOW, true, 20261004, false),
        (DESKTOP, false, 7, true),
    ] {
        let mut both = Both::new();
        let mut g = game(window, touch);
        let mut args = DevArgs::parse(&[]);
        args.seed = Some(seed);
        args.auto = true;
        args.miss = miss;
        g.start_dev(&args, 20_000);
        play(&mut both, &mut g, window, 40.0, 30.0, "run");
        assert!(both.shown > both.frames / 2, "most frames were layered");
        assert!(both.outlined > 0, "a collapse flashed the outline");
        assert!(both.shaken > 0, "a landing shook the camera");
        // What keeping the strips is for: a frame of play draws few again
        // (under half, even at this run's 30 frames a second).
        assert!(
            both.strips_redrawn < both.shown * crate::strips::STRIPS / 2,
            "{} strips redrawn over {} layered frames",
            both.strips_redrawn,
            both.shown
        );
        assert!(both.frames_kept_whole > 0, "no frame was kept whole");
    }
}

/// Dusk, night (stars, the shooting star) and dawn, with the modifiers
/// that draw over the ground (Sapper's Eye, Chalk Marks, Plumb Line) and
/// Long Lens's taller buffer.
#[test]
fn later_screens_and_modifiers_are_the_same_layered() {
    for (screen, lens) in [(3, false), (6, true), (9, false)] {
        let mut both = Both::new();
        let mut g = game(PHONE_WINDOW, true);
        let mut args = DevArgs::parse(&[]);
        args.seed = Some(42);
        args.screen = Some(screen);
        args.auto = true;
        args.miss = true;
        g.start_dev(&args, 20_000);
        let run = g.play.run.as_mut().expect("a run");
        for m in [
            Modifier::SappersEye,
            Modifier::ChalkMarks,
            Modifier::PlumbLine,
        ] {
            run.loadout.take(m);
        }
        if lens {
            run.loadout.take(Modifier::LongLens);
        }
        g.fit_display(PHONE_WINDOW, (0, 0));
        if lens {
            assert!(
                g.display.buffer_h > 180,
                "Long Lens makes the buffer taller"
            );
        }
        // Long enough for the night's shooting star (one per ~23 s).
        play(&mut both, &mut g, PHONE_WINDOW, 30.0, 30.0, "later screens");
        assert!(both.shown > 0);
    }
}

/// A versus match played by the autopilot: both guns, aim help's last
/// arcs (the one translucent mark, over the ground), hits and their shake
/// (the camera to the left of the world), and the handoff plates.
#[test]
fn an_autopiloted_match_is_the_same_layered() {
    let mut both = Both::new();
    let mut g = game(PHONE_WINDOW, true);
    let mut args = DevArgs::parse(&[]);
    args.versus = true;
    args.auto = true;
    g.start_dev(&args, 20_000);
    play(&mut both, &mut g, PHONE_WINDOW, 40.0, 30.0, "versus");
    assert!(both.shown > 0);
}

/// The attract demo: a run leg and a duel leg, with the card and banner.
#[test]
fn the_demo_is_the_same_layered() {
    let mut both = Both::new();
    let mut g = game(DESKTOP, false);
    g.start_demo(crate::app::DemoStarted::Menu);
    play(&mut both, &mut g, DESKTOP, 60.0, 15.0, "demo");
    assert!(both.shown > 0);
}

/// WATCH (DESIGN §9.4): a finished run and a won match played again from
/// the REPLAYS list on a phone, through the bar's speed and skips to the
/// end, where the watch idles (a run's end card, a match's plate).
#[test]
fn a_watch_is_the_same_layered() {
    use crate::history::tests::{finished_match, finished_run};
    use crate::history::{Ground, Record};
    use crate::input::{Event, Key};
    let run = finished_run(9, 400, 5);
    let (saved, duel) = finished_match(31, Some(crate::opponent::Level::Easy));
    for (i, what) in ["watch run", "watch match"].into_iter().enumerate() {
        let mut both = Both::new();
        let mut g = game(PHONE_WINDOW, true);
        let record = if i == 0 {
            Record::run(20_000, &run, false)
        } else {
            Record::duel(20_000, &saved, &duel, Ground::Generated).unwrap()
        };
        g.history.file.push(record);
        g.open_replays();
        let key = |k| Intents {
            events: vec![Event::key(k)],
            ..intents(PHONE_WINDOW)
        };
        g.tick(1.0 / 30.0, &key(Key::Enter));
        assert!(g.watching(), "{what}");
        play(&mut both, &mut g, PHONE_WINDOW, 6.0, 30.0, what);
        g.tick(1.0 / 30.0, &key(Key::Up));
        play(&mut both, &mut g, PHONE_WINDOW, 4.0, 30.0, what);
        for _ in 0..60 {
            g.tick(1.0 / 30.0, &key(Key::Right));
            both.check(&g, what);
            if g.watch.as_ref().is_some_and(|w| w.ended) {
                break;
            }
            g.tick(1.0 / 30.0, &intents(PHONE_WINDOW));
            both.check(&g, what);
        }
        play(&mut both, &mut g, PHONE_WINDOW, 8.0, 30.0, what);
        assert!(g.watch.as_ref().is_some_and(|w| w.ended), "{what}");
        assert!(both.shown > 0, "{what} has a backdrop");
    }
}

/// A duel round's layout (`just layouts fork-duel 42:0`), for the editor.
const LAYOUT: &str = "SL06G08004W91X4408Y0FT94J88244WS442BBPXEYZXZQVEJCZ7777SYFSW49225Z7WZ7SWSS0VFQFVZEGC2244C01H08G10R24G814CC0M2880186673G604050Q340SCM1332RG4928S0600100HG0R663VZQXZQFEMKKSWZKYFZ74928RSWZWZSYF77SYE8VVYZXZXZEVQDPTP0S77644C469400QKQ";

/// The map editor's editing screen and its test fire.
#[test]
fn the_editor_is_the_same_layered() {
    for page in [None, Some("test")] {
        let mut both = Both::new();
        let mut g = game(PHONE_WINDOW, true);
        let mut args = DevArgs::parse(&[]);
        args.editor = true;
        args.layout = Some(LAYOUT.into());
        args.editor_page = page.map(String::from);
        g.start_dev(&args, 20_000);
        assert_eq!(g.mode, Mode::Editor);
        play(&mut both, &mut g, PHONE_WINDOW, 3.0, 30.0, "editor");
        assert!(both.shown > 0, "{page:?} has a backdrop");
    }
}

/// Every mode, from a game with a run under way: the menus have no backdrop
/// (the overlay is the whole frame), and every mode is the same layered.
#[test]
fn every_mode_is_the_same_layered_and_menus_are_drawn_whole() {
    let modes = [
        Mode::Title,
        Mode::Controls,
        Mode::SeedEntry,
        Mode::Playing,
        Mode::Paused,
        Mode::GameOver,
        Mode::VersusSetup,
        Mode::Versus,
        Mode::Editor,
        Mode::Replays,
    ];
    for mode in modes {
        let mut both = Both::new();
        let mut g = game(DESKTOP, false);
        let mut args = DevArgs::parse(&[]);
        args.seed = Some(3);
        g.start_dev(&args, 20_000);
        g.mode = mode;
        both.check(&g, &format!("{mode:?}"));
        let shown = both.layered().shown();
        match mode {
            Mode::Playing | Mode::Paused => assert!(shown.is_some(), "{mode:?}"),
            // No match or draft to show: these draw nothing of a playfield.
            Mode::Versus | Mode::Editor => {}
            _ => assert_eq!(shown, None, "{mode:?} is a menu"),
        }
    }
}

/// A versus gun rolling along eases by a fraction of a column a frame. The
/// ground only changes when a tuft enters or leaves the gun's clearing, so
/// it is drawn again (and uploaded) only then, and the frame is the same as
/// the flat one every step of the way.
#[test]
fn a_rolling_gun_redraws_the_ground_only_when_a_tuft_changes() {
    let pal = Palette::default();
    let mut redraws = 0;
    let mut clearing_changes = 0;
    let mut steps = 0;
    for (name, run) in Game::gallery(320) {
        let Some(run) = run else { continue };
        let screen = &run.screen;
        let tufts: Vec<i32> = raster::tuft_columns(screen, 180).collect();
        let other = screen.field.len() as f64 - 40.0;
        let mut b = Backdrop {
            layered: true,
            ..Backdrop::default()
        };
        let view = View {
            cam_x: 0,
            w: 320,
            h: 180,
        };
        let mut last: Option<(Vec<bool>, u64)> = None;
        // An eased roll of 80 columns, in uneven steps.
        let (from, to) = (30.0, 110.0);
        for i in 0..=60 {
            let t = i as f64 / 60.0;
            let eased = t * t * (3.0 - 2.0 * t);
            let gun = from + (to - from) * eased;
            let guns = [gun, other];
            let mut flat = Canvas::new(320, 180);
            Backdrop::default().draw(
                &mut flat,
                &view,
                &pal,
                sky::Phase::Day,
                crate::biome::Biome::Salt,
                1,
                0.0,
                screen,
                &guns,
            );
            let mut overlay = Canvas::new(320, 180);
            b.begin_frame();
            b.draw(
                &mut overlay,
                &view,
                &pal,
                sky::Phase::Day,
                crate::biome::Biome::Salt,
                1,
                0.0,
                screen,
                &guns,
            );
            assert!(b.composite(&overlay) == flat.bytes(), "{name} step {i}");
            let now = (
                tufts.iter().map(|&x| cleared(x, &guns)).collect::<Vec<_>>(),
                b.ground().1,
            );
            if let Some((was, version)) = last {
                let changed = now.0 != was;
                assert_eq!(
                    now.1 != version,
                    changed,
                    "{name} step {i}: redraw iff a tuft changed"
                );
                redraws += usize::from(now.1 != version);
                clearing_changes += usize::from(changed);
            }
            last = Some(now);
            steps += 1;
        }
    }
    assert!(clearing_changes > 0, "the roll uncovered or covered a tuft");
    assert!(redraws < steps / 4, "{redraws} redraws in {steps} steps");
}

/// Every ground of the gallery (each shape template, clean and damaged),
/// seen from every camera position from three columns before the world to
/// three past it, with a last arc blended across it: every edge column
/// against every kind of ground. Some of these need an edge patch, which is
/// the point.
#[test]
fn every_camera_over_every_ground_is_the_same_layered() {
    let pal = Palette::default();
    let mut patched = 0;
    for (w, canvas) in [
        (320, Canvas::new as fn(i32, i32) -> Canvas),
        (400, Canvas::new),
        (320, Canvas::detailed),
    ] {
        for (name, run) in Game::gallery(w as usize) {
            let Some(run) = run else { continue };
            let screen = &run.screen;
            let len = screen.field.len() as i32;
            let guns = [screen.muzzle_x];
            let mut backdrop = Backdrop {
                layered: true,
                ..Backdrop::default()
            };
            let arc: Vec<Vec2> = (0..len)
                .map(|x| Vec2::new(x as f64, 60.0 + (x as f64 / 9.0).sin() * 50.0))
                .collect();
            for cam_x in -3..=(len - w + 3) {
                let view = View { cam_x, w, h: 180 };
                let phase = sky::Phase::for_screen(cam_x.unsigned_abs() % 12);
                let mut flat = canvas(w, 180);
                Backdrop::default().draw(
                    &mut flat,
                    &view,
                    &pal,
                    phase,
                    crate::biome::Biome::Salt,
                    5,
                    1.0,
                    screen,
                    &guns,
                );
                raster::draw_last_arc_on(&mut flat, &view, &arc, &pal, |_, _| [0; 4]);

                let mut overlay = canvas(w, 180);
                backdrop.begin_frame();
                backdrop.draw(
                    &mut overlay,
                    &view,
                    &pal,
                    phase,
                    crate::biome::Biome::Salt,
                    5,
                    1.0,
                    screen,
                    &guns,
                );
                patched += backdrop.patches.len();
                raster::draw_last_arc_on(&mut overlay, &view, &arc, &pal, |x, y| {
                    backdrop.under(x, y)
                });
                assert!(
                    backdrop.composite(&overlay) == flat.bytes(),
                    "{name} at width {w}, scale {}, cam_x {cam_x}",
                    overlay.scale()
                );
            }
        }
    }
    assert!(patched > 0, "the sweep exercised the edge patches");
}

/// The flat frame keeps its still sky from frame to frame: one backdrop and
/// one canvas, reused as the node reuses them, must paint what `sky::draw`
/// and the ground paint from scratch, through phase, biome, size and scale
/// changes and a moving shooting-star clock.
#[test]
fn the_flat_sky_kept_across_frames_is_the_sky_drawn_afresh() {
    use crate::biome::Biome;
    let pal = Palette::default();
    let run = Game::gallery(320).into_iter().find_map(|(_, r)| r).unwrap();
    let screen = &run.screen;
    let guns = [screen.muzzle_x];
    // One backdrop per canvas: sharing one would change the key every call
    // and never use what it kept.
    let mut detailed = (Backdrop::default(), Canvas::detailed(1, 1));
    let mut native = (Backdrop::default(), Canvas::new(1, 1));
    let mut copied = 0;
    let steps = [
        (sky::Phase::Day, Biome::Salt, 320, 180),
        (sky::Phase::Day, Biome::Salt, 320, 180),
        (sky::Phase::Night, Biome::Salt, 320, 180),
        (sky::Phase::Night, Biome::Desert, 320, 180),
        (sky::Phase::Dusk, Biome::Desert, 400, 216),
        (sky::Phase::Dawn, Biome::Salt, 400, 180),
        (sky::Phase::Dawn, Biome::Salt, 400, 180),
    ];
    for (i, &(phase, biome, w, h)) in steps.iter().enumerate() {
        let view = View { cam_x: 0, w, h };
        let time = i as f64 * 7.5;
        for (kept, canvas) in [&mut detailed, &mut native] {
            canvas.resize(w, h);
            let before = kept.flat_sky.key.is_some();
            kept.draw(canvas, &view, &pal, phase, biome, 9, time, screen, &guns);
            copied += usize::from(before && i > 0 && steps[i - 1] == steps[i]);
            let mut fresh = canvas.blank_like();
            sky::draw(&mut fresh, &view, &pal, phase, biome, 9, time);
            raster::draw_terrain(&mut fresh, &view, &screen.field, &pal);
            raster::draw_ground_detail_around(&mut fresh, &view, screen, &guns, &pal);
            assert!(
                canvas.bytes() == fresh.bytes(),
                "step {i} ({phase:?}, {biome:?}, {w}x{h}) at scale {}",
                canvas.scale()
            );
        }
    }
    assert_eq!(copied, 4, "repeated steps drew from the kept sky");
}

/// A layer is drawn again only when what it shows changes.
#[test]
fn layers_are_redrawn_only_when_their_inputs_change() {
    let pal = Palette::default();
    let run = Game::gallery(320).into_iter().find_map(|(_, r)| r).unwrap();
    let mut screen = run.screen.clone();
    let guns = [screen.muzzle_x];
    let mut b = Backdrop {
        layered: true,
        ..Backdrop::default()
    };
    let mut c = Canvas::new(320, 180);
    let mut draw = |b: &mut Backdrop, screen: &Screen, cam_x: i32, phase: sky::Phase| {
        let view = View {
            cam_x,
            w: 320,
            h: 180,
        };
        b.begin_frame();
        b.draw(
            &mut c,
            &view,
            &pal,
            phase,
            crate::biome::Biome::Salt,
            1,
            0.0,
            screen,
            &guns,
        );
        (b.sky().1, b.ground().1)
    };
    let first = draw(&mut b, &screen, 0, sky::Phase::Day);
    assert_eq!(
        draw(&mut b, &screen, 2, sky::Phase::Day),
        first,
        "a shake uploads nothing"
    );
    let night = draw(&mut b, &screen, 0, sky::Phase::Night);
    assert_eq!(night, (first.0 + 1, first.1), "a new phase: the sky only");
    screen.field.scar[100] += 3.0;
    assert_eq!(
        draw(&mut b, &screen, 0, sky::Phase::Night),
        (night.0, night.1 + 1),
        "a crater: the ground only"
    );
}

#[test]
fn the_ground_window_never_reads_outside_the_layer() {
    assert_eq!(
        window(0, 320, 322),
        Some(Window {
            src_x: 0,
            dst_x: 0,
            w: 320
        })
    );
    // Shaken left of the world: the first buffer columns show no ground.
    assert_eq!(
        window(-2, 320, 322),
        Some(Window {
            src_x: 0,
            dst_x: 2,
            w: 318
        })
    );
    // Past the world's end.
    assert_eq!(
        window(5, 320, 322),
        Some(Window {
            src_x: 5,
            dst_x: 0,
            w: 317
        })
    );
    assert_eq!(window(400, 320, 322), None);
    assert_eq!(window(-320, 320, 322), None);
}

/// A landing redraws only the ground columns about it
/// (`redraw_ground_columns`); the layer must come out exactly as drawn
/// whole, as must each column's first painted row, at both scales: craters
/// at the world's edges and middle, one after another, and a gun moving
/// far enough to clear or grow tufts.
#[test]
fn the_ground_redrawn_about_a_landing_is_the_ground_drawn_whole() {
    let pal = Palette::default();
    let mut partial_redraws = 0;
    for canvas in [Canvas::new as fn(i32, i32) -> Canvas, Canvas::detailed] {
        for (name, run) in Game::gallery(320) {
            let Some(run) = run else { continue };
            let mut screen = run.screen.clone();
            let len = screen.field.len();
            let mut guns = [screen.muzzle_x];
            let view = View {
                cam_x: 0,
                w: 320,
                h: 180,
            };
            let mut kept = Backdrop {
                layered: true,
                ..Backdrop::default()
            };
            let mut c = canvas(320, 180);
            let draw = |b: &mut Backdrop, c: &mut Canvas, screen: &Screen, guns: &[f64]| {
                b.begin_frame();
                b.draw(
                    c,
                    &view,
                    &pal,
                    sky::Phase::Day,
                    crate::biome::Biome::Salt,
                    1,
                    0.0,
                    screen,
                    guns,
                );
            };
            draw(&mut kept, &mut c, &screen, &guns);
            let steps: [(usize, f64, f64); 5] = [
                (0, 4.0, 0.0),
                (len / 2, 3.0, 0.0),
                (len - 1, 5.0, 0.0),
                (len / 3, 0.0, 30.0),
                (12, 2.0, -45.0),
            ];
            for (step, &(at, depth, gun_shift)) in steps.iter().enumerate() {
                for s in &mut screen.field.scar[at.saturating_sub(3)..(at + 4).min(len)] {
                    *s += depth;
                }
                guns[0] += gun_shift;
                let before = kept.ground.version;
                draw(&mut kept, &mut c, &screen, &guns);
                partial_redraws += usize::from(kept.ground.version != before);
                let mut fresh = Backdrop {
                    layered: true,
                    ..Backdrop::default()
                };
                let mut fc = canvas(320, 180);
                draw(&mut fresh, &mut fc, &screen, &guns);
                assert!(
                    kept.ground.canvas.bytes() == fresh.ground.canvas.bytes(),
                    "{name}, step {step}, scale {}: the ground layer",
                    c.scale()
                );
                assert_eq!(
                    kept.ground_tops, fresh.ground_tops,
                    "{name}, step {step}: tops"
                );
            }
        }
    }
    assert!(
        partial_redraws > 20,
        "the partial path ran: {partial_redraws}"
    );
}

/// A new screen's biome brings its own palette. The detailed sky never
/// reads it (`sky::still_reads_palette`), so it is kept, and must still be
/// the sky drawn afresh; the native sky is palette-indexed and is drawn
/// again.
#[test]
fn a_new_palette_redraws_only_a_sky_that_reads_it() {
    let run = Game::gallery(320).into_iter().find_map(|(_, r)| r).unwrap();
    let screen = &run.screen;
    let a = Palette::default();
    let mut b = Palette::default();
    for c in &mut b.colours {
        *c = [c[2], c[0], c[1], c[3]];
    }
    let view = View {
        cam_x: 0,
        w: 320,
        h: 180,
    };
    for (canvas, redraws) in [
        (Canvas::new as fn(i32, i32) -> Canvas, true),
        (Canvas::detailed, false),
    ] {
        let mut kept = Backdrop {
            layered: true,
            ..Backdrop::default()
        };
        let mut c = canvas(320, 180);
        let guns = [screen.muzzle_x];
        let mut draw = |b: &mut Backdrop, pal: &Palette| {
            b.begin_frame();
            b.draw(
                &mut c,
                &view,
                pal,
                sky::Phase::Dusk,
                crate::biome::Biome::Salt,
                1,
                0.0,
                screen,
                &guns,
            );
            b.sky().1
        };
        let first = draw(&mut kept, &a);
        let second = draw(&mut kept, &b);
        assert_eq!(second != first, redraws, "scale {}", canvas(1, 1).scale());
        let mut fresh = Backdrop {
            layered: true,
            ..Backdrop::default()
        };
        draw(&mut fresh, &b);
        assert!(
            kept.sky().0.bytes() == fresh.sky().0.bytes(),
            "scale {}",
            canvas(1, 1).scale()
        );
    }
}

/// A landing bumps the version of only the ground chunks it redrew, so
/// the node sends up only those (`Backdrop::ground_chunks`).
#[test]
fn a_landing_marks_only_its_ground_chunks() {
    let pal = Palette::default();
    let run = Game::gallery(320).into_iter().find_map(|(_, r)| r).unwrap();
    let mut screen = run.screen.clone();
    let guns = [-1000.0];
    let view = View {
        cam_x: 0,
        w: 320,
        h: 180,
    };
    let mut b = Backdrop {
        layered: true,
        ..Backdrop::default()
    };
    let mut c = Canvas::detailed(320, 180);
    let mut draw = |b: &mut Backdrop, screen: &Screen| {
        b.begin_frame();
        b.draw(
            &mut c,
            &view,
            &pal,
            sky::Phase::Day,
            crate::biome::Biome::Salt,
            1,
            0.0,
            screen,
            &guns,
        );
    };
    draw(&mut b, &screen);
    let first = b.ground().1;
    assert!(
        b.ground_chunks().iter().all(|&v| v == first),
        "a whole layer marks every chunk"
    );
    // A crater at world column 200: layer column 201, chunk 6 of 32.
    for s in &mut screen.field.scar[198..203] {
        *s += 4.0;
    }
    draw(&mut b, &screen);
    let now = b.ground().1;
    let marked: Vec<usize> = (0..b.ground_chunks().len())
        .filter(|&i| b.ground_chunks()[i] == now)
        .collect();
    assert_eq!(marked, [6], "only the crater's chunk");
}

/// Structures keep grass off the ground within 10 columns of them
/// (`raster::grass_grows`): one that goes, comes back elsewhere, or moves
/// redraws only the columns about it, and the layer must still be the
/// layer drawn whole, at both scales.
#[test]
fn the_ground_redrawn_about_a_structure_is_the_ground_drawn_whole() {
    let pal = Palette::default();
    let mut checked = 0;
    for canvas in [Canvas::new as fn(i32, i32) -> Canvas, Canvas::detailed] {
        for (name, run) in Game::gallery(320) {
            let Some(run) = run else { continue };
            let mut screen = run.screen.clone();
            if screen.structures.is_empty() {
                continue;
            }
            let guns = [-1000.0];
            let view = View {
                cam_x: 0,
                w: 320,
                h: 180,
            };
            let mut kept = Backdrop {
                layered: true,
                ..Backdrop::default()
            };
            let mut c = canvas(320, 180);
            let draw = |b: &mut Backdrop, c: &mut Canvas, screen: &Screen| {
                b.begin_frame();
                b.draw(
                    c,
                    &view,
                    &pal,
                    sky::Phase::Day,
                    crate::biome::Biome::Salt,
                    1,
                    0.0,
                    screen,
                    &guns,
                );
            };
            draw(&mut kept, &mut c, &screen);
            let len = screen.field.len();
            let moved = screen.structures[0].clone();
            let steps: [&dyn Fn(&mut Screen); 3] = [
                // It goes.
                &|s: &mut Screen| {
                    s.structures.remove(0);
                },
                // Another stands far along the field.
                &|s: &mut Screen| {
                    let mut far = moved.clone();
                    far.x0 = (len * 3 / 4).min(len - 12);
                    s.structures.push(far);
                },
                // And moves.
                &|s: &mut Screen| {
                    let last = s.structures.len() - 1;
                    s.structures[last].x0 = s.structures[last].x0.saturating_sub(17);
                },
            ];
            for (step, change) in steps.iter().enumerate() {
                change(&mut screen);
                draw(&mut kept, &mut c, &screen);
                let mut fresh = Backdrop {
                    layered: true,
                    ..Backdrop::default()
                };
                let mut fc = canvas(320, 180);
                draw(&mut fresh, &mut fc, &screen);
                assert!(
                    kept.ground.canvas.bytes() == fresh.ground.canvas.bytes(),
                    "{name}, step {step}, scale {}: the ground layer",
                    c.scale()
                );
                assert_eq!(
                    kept.ground_tops, fresh.ground_tops,
                    "{name}, step {step}: tops"
                );
                checked += 1;
            }
        }
    }
    assert!(checked >= 6, "structures were exercised: {checked}");
}
