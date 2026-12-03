//! Bug hunt, 2026-12-03: failing tests for bugs found on `main`, and the
//! random driver that found some of them. Each `#[test]` that is not
//! `#[ignore]`d fails on `main` as of the hunt and should pass once its bug
//! is fixed. Every loop here is bounded.

use super::*;

use crate::input::{Event, Intents, Key, Pad};
use crate::raster::Canvas;
use crate::render::{self, Art, Cache};
use salt_line_sim::run::Phase;

const FRAME: f64 = 1.0 / 60.0;
const TODAY: u64 = 20_000;

/// A small deterministic generator, so a failing seed replays exactly.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

/// The adapter, as far as the core can tell: effects carried out against
/// nothing, with `stored` and `pasted` fed back.
struct Monkey {
    g: Game,
    rng: Rng,
    window: (i32, i32),
    cutout: (i32, i32),
    clipboard: String,
    canvas: Canvas,
    cache: Cache,
    art: Art,
    buttons: Vec<crate::touch::Button>,
    /// Fingers down, to lift later.
    down: Vec<i32>,
    held: Vec<Key>,
    log: Vec<String>,
    /// The files as the adapter would have left them.
    disk: Disk,
    /// Frames spent in each state, to see what the search reaches.
    seen: std::collections::BTreeMap<String, usize>,
}

#[derive(Default, Clone)]
struct Disk {
    save: Option<String>,
    run: String,
    mat: String,
    draft: String,
    history: Option<String>,
    layouts: Option<String>,
}

impl Monkey {
    fn new(seed: u64) -> Monkey {
        let mut rng = Rng(seed);
        let mobile = rng.chance(50);
        let window = if mobile { (2424, 1080) } else { (1280, 720) };
        let cutout = if mobile && rng.chance(50) {
            (90, 0)
        } else {
            (0, 0)
        };
        let mut g = Game::new(mobile, Save::default());
        if rng.chance(15) {
            g.tier = crate::tier::Tier::Shareware;
        }
        g.fit_display(window, cutout);
        let clipboard = salt_line_sim::challenge::get(0)
            .and_then(|c| salt_line_sim::challenge::layout(c).to_code().ok())
            .unwrap_or_default();
        Monkey {
            canvas: Canvas::new(g.display.buffer_w, g.display.buffer_h),
            g,
            rng,
            window,
            cutout,
            clipboard,
            cache: Cache::default(),
            art: Art::default(),
            buttons: Vec::new(),
            down: Vec::new(),
            held: Vec::new(),
            log: Vec::new(),
            disk: Disk::default(),
            seen: Default::default(),
        }
    }

    /// Close the game and start it again on what is on disk.
    fn relaunch(&mut self) {
        let fx = self.g.closing(&[]);
        self.apply(fx, 0);
        self.check_disk();
        let save = self.disk.save.as_deref().map(Save::parse).unwrap_or_default();
        let mut g = Game::new(self.g.display.mobile, save);
        g.tier = self.g.tier;
        g.fit_display(self.window, self.cutout);
        g.set_history(self.disk.history.as_deref());
        g.set_layouts(self.disk.layouts.as_deref());
        let old = std::mem::replace(&mut self.g, g);
        let (run, mat, draft) = (
            self.disk.run.clone(),
            self.disk.mat.clone(),
            self.disk.draft.clone(),
        );
        let had_run = old.run_file.resumable.is_some()
            || (old.run_file.run_persist
                && !old.spectating()
                && old.play.run.as_ref().is_some_and(|r| !r.is_over()));
        if !run.is_empty() {
            let fx = self.g.saved_run(SavedRun::Found(run));
            self.apply(fx, 0);
        }
        if !mat.is_empty() {
            let fx = self.g.saved_match(SavedRun::Found(mat));
            self.apply(fx, 0);
        }
        if !draft.is_empty() {
            let fx = self.g.saved_draft(SavedRun::Found(draft));
            self.apply(fx, 0);
        }
        // What the game wrote, it reads back without complaint.
        let status = self.g.status.clone();
        assert!(
            status.is_empty() || status.starts_with("LAST RUN SCORED"),
            "a launch on the game's own files said: {status}"
        );
        if old.tier == crate::tier::Tier::Full {
            assert_eq!(
                self.g.run_file.resumable.is_some(),
                had_run,
                "CONTINUE after a relaunch"
            );
        }
        self.down.clear();
        self.buttons.clear();
    }

    /// Memory and disk agree whenever the player is the one playing.
    fn check_disk(&mut self) {
        let g = &self.g;
        if g.spectating() {
            return;
        }
        assert_eq!(self.disk.run, g.run_file_text(), "the run file");
        let live = g.versus.live.as_ref().filter(|vs| vs.kept);
        let expected = match live {
            Some(vs) => super::versus::saved_line(vs, g.versus.help).map(|s| s.to_line()),
            None => Some(
                g.saved_match
                    .as_ref()
                    .map(|s| s.to_line())
                    .unwrap_or_default(),
            ),
        };
        if let Some(expected) = expected {
            assert_eq!(self.disk.mat, expected, "the match file");
        }
        let e = &g.editor;
        if !e.newer_draft {
            match e.ed.as_ref() {
                // Bug 2 is the `pending_discard` case off the editor.
                None if !e.pending_discard => {
                    assert_eq!(self.disk.draft, "", "a draft file with no draft")
                }
                Some(ed) if e.unsaved() && !ed.stroking() => {
                    assert!(!self.disk.draft.is_empty(), "an unsaved draft not on disk")
                }
                _ => {}
            }
        }
        if !g.history.unsaved && !g.history.file.records.is_empty() {
            let text = g.history.file.clone().written();
            if text.is_some() {
                assert_eq!(self.disk.history, text, "the history file");
            }
        }
    }

    fn apply(&mut self, fx: Vec<Effect>, depth: usize) {
        assert!(depth < 8, "effects fed back without end");
        for e in fx {
            match e {
                Effect::Store(Store::Layouts { text, why }) => {
                    let ok = !self.rng.chance(3);
                    if ok {
                        self.disk.layouts = Some(text.clone());
                    }
                    let more = self.g.stored(Store::Layouts { text, why }, ok);
                    self.apply(more, depth + 1);
                }
                Effect::Store(why) => {
                    if let Some(clear) = why.clear() {
                        self.disk.run = clear.to_string();
                    }
                    let ok = !self.rng.chance(3);
                    if ok {
                        self.disk.save = Some(self.g.save_to_store(&why).serialize());
                    }
                    let more = self.g.stored(why, ok);
                    self.apply(more, depth + 1);
                }
                Effect::RunFile(RunFile::Write(t)) => self.disk.run = t,
                Effect::RunFile(RunFile::Discard | RunFile::Abandon(_)) => {
                    self.disk.run.clear()
                }
                Effect::MatchFile(MatchFile::Write(t)) => self.disk.mat = t,
                Effect::MatchFile(MatchFile::Discard | MatchFile::Abandon(_)) => {
                    self.disk.mat.clear()
                }
                Effect::DraftFile(DraftFile::Write(t)) => self.disk.draft = t,
                Effect::DraftFile(DraftFile::Discard | DraftFile::Abandon(_)) => {
                    self.disk.draft.clear()
                }
                Effect::History(t) => self.disk.history = Some(t),
                Effect::ReadClipboard => {
                    let text = self.clipboard.clone();
                    let more = self.g.pasted(&text);
                    self.apply(more, depth + 1);
                }
                Effect::Clipboard(text) => self.clipboard = text,
                _ => {}
            }
        }
    }

    fn draw(&mut self) {
        let (w, h) = (self.g.display.buffer_w, self.g.display.buffer_h);
        if self.canvas.w != w || self.canvas.h != h {
            self.canvas = Canvas::new(w, h);
            self.cache = Cache::default();
        }
        render::frame(
            &self.g,
            &self.art,
            &mut self.canvas,
            &mut self.buttons,
            &mut self.cache,
        );
        let buttons = self.buttons.clone();
        self.g.set_buttons(&buttons);
    }

    fn intents(&self) -> Intents {
        Intents {
            window: self.window,
            cutout: self.cutout,
            today: TODAY,
            keys_held: self.held.clone(),
            ..Intents::default()
        }
    }

    /// A key that moves the screen on screen along, as a player who knows
    /// the game would: an aimed shot, a draft pick, READY, a wait for a
    /// shell in the air. `None` for nothing in particular.
    fn sensible(&mut self) -> Option<Key> {
        let pick = |rng: &mut Rng, keys: &[Key]| keys[rng.below(keys.len())];
        if self.g.spectating() {
            return self.rng.chance(4).then_some(Key::Escape);
        }
        match self.g.mode {
            Mode::Playing => {
                let phase = self.g.play.run.as_ref().map(|r| r.phase)?;
                if self.g.play.anim.is_some() || self.g.play.clear_hold > 0.0 {
                    return None;
                }
                match phase {
                    Phase::Drafting => {
                        Some(pick(&mut self.rng, &[Key::Num1, Key::Num2, Key::Num3]))
                    }
                    Phase::Firing => {
                        if self.rng.chance(50) {
                            if let Some((shot, _)) = self.g.solver_shot() {
                                self.g.play.angle_ticks = shot.angle_ticks;
                                self.g.play.power_ticks = shot.power_ticks;
                            }
                        }
                        Some(Key::Space)
                    }
                    _ => None,
                }
            }
            Mode::Versus => {
                let vs = self.g.versus.live.as_ref()?;
                if vs.paused {
                    return Some(pick(&mut self.rng, &[Key::Enter, Key::Enter, Key::R]));
                }
                match vs.stage {
                    VersusStage::Handoff => Some(Key::Enter),
                    VersusStage::Aiming if !vs.ai_turn() => {
                        if self.rng.chance(85) {
                            let duel = &vs.duel;
                            let side = duel.to_move;
                            let frame = crate::versus::frame_for(&duel.screen, side);
                            let target = crate::versus::target_in_frame(&duel.screen, side);
                            let shot = crate::versus::shots_at(
                                &frame,
                                target,
                                &duel.loadout,
                                duel.rules.hit_reach,
                                1,
                            )
                            .first()
                            .copied();
                            if let Some(shot) = shot {
                                self.g.play.angle_ticks = shot.angle_ticks;
                                self.g.play.power_ticks = shot.power_ticks;
                            }
                        }
                        Some(Key::Space)
                    }
                    VersusStage::Result => {
                        Some(pick(&mut self.rng, &[Key::Enter, Key::Enter, Key::W, Key::R]))
                    }
                    _ => None,
                }
            }
            Mode::GameOver => Some(pick(
                &mut self.rng,
                &[Key::W, Key::Enter, Key::R, Key::C, Key::Escape],
            )),
            Mode::Title => Some(pick(
                &mut self.rng,
                &[
                    Key::Enter,
                    Key::Enter,
                    Key::N,
                    Key::Num2,
                    Key::H,
                    Key::T,
                    Key::W,
                    Key::S,
                    Key::D,
                ],
            )),
            Mode::VersusSetup => Some(pick(
                &mut self.rng,
                &[Key::Enter, Key::Enter, Key::R, Key::Down, Key::E],
            )),
            Mode::Replays => Some(pick(
                &mut self.rng,
                &[Key::Enter, Key::Down, Key::S, Key::C, Key::P, Key::Escape],
            )),
            _ => None,
        }
    }

    fn step(&mut self) {
        if self.rng.chance(45) {
            let key = self.sensible();
            let mut i = self.intents();
            if let Some(key) = key {
                self.log.push(format!("KEY {key:?}"));
                i.events.push(Event::key(key));
                i.keys_held.push(key);
            }
            let delta = if key.is_none() { 0.1 } else { FRAME };
            let fx = self.g.tick(delta, &i);
            self.apply(fx, 0);
            self.check();
            self.check_disk();
            self.draw();
            return;
        }
        let mut i = self.intents();
        let mut delta = FRAME;
        let roll = self.rng.below(100);
        // Lift most fingers the frame after they went down.
        if !self.down.is_empty() && self.rng.chance(80) {
            let index = self.down.remove(0);
            i.events.push(Event::FingerUp { index });
        }
        self.held.clear();
        match roll {
            0..=39 => {
                if self.rng.chance(20) {
                    delta = 0.1;
                }
            }
            40..=59 => {
                const COMMON: [Key; 9] = [
                    Key::Enter,
                    Key::Space,
                    Key::Escape,
                    Key::Left,
                    Key::Right,
                    Key::Up,
                    Key::Down,
                    Key::R,
                    Key::W,
                ];
                let key = if self.rng.chance(60) {
                    COMMON[self.rng.below(COMMON.len())]
                } else {
                    Key::ALL[self.rng.below(Key::ALL.len())]
                };
                self.log.push(format!("key {key:?}"));
                i.events.push(Event::key(key));
                i.keys_held.push(key);
                self.held.push(key);
            }
            60..=69 => {
                let pad = Pad::ALL[self.rng.below(Pad::ALL.len())];
                self.log.push(format!("pad {pad:?}"));
                i.pads.push(pad);
                i.pads_held.push(pad);
            }
            70..=91 => {
                let index = self.rng.below(3) as i32;
                if !self.down.contains(&index) {
                    let (x, y) = if !self.buttons.is_empty() && self.rng.chance(85) {
                        let b = self.buttons[self.rng.below(self.buttons.len())];
                        self.log.push(format!("tap {:?}", b.action));
                        (b.rect.x + b.rect.w / 2, b.rect.y + b.rect.h / 2)
                    } else {
                        let p = (
                            self.rng.below(self.g.display.buffer_w.max(1) as usize) as i32,
                            self.rng.below(self.g.display.buffer_h.max(1) as usize) as i32,
                        );
                        self.log.push(format!("touch {p:?}"));
                        p
                    };
                    i.events.push(Event::FingerDown {
                        index,
                        x: x as f32,
                        y: y as f32,
                    });
                    if self.rng.chance(25) {
                        i.events.push(Event::FingerMoved {
                            index,
                            x: (x - 40) as f32,
                            y: (y + 30) as f32,
                        });
                    }
                    if self.rng.chance(15) {
                        i.events.push(Event::FingerUp { index });
                    } else {
                        self.down.push(index);
                    }
                }
            }
            92..=93 => {
                self.log.push("back".into());
                i.events.push(Event::Back);
            }
            94 => {
                self.log.push("focus lost".into());
                let fx = self.g.focus_lost(&[]);
                self.apply(fx, 0);
                self.down.clear();
                self.g.focus_gained();
            }
            95 => {
                self.log.push("app paused".into());
                let fx = self.g.app_paused(&[]);
                self.apply(fx, 0);
                self.g.focus_gained();
            }
            96 if self.rng.chance(30) => {
                self.log.push("relaunch".into());
                self.relaunch();
            }
            96..=97 => {
                let c = b"SL0A9Z"[self.rng.below(6)] as char;
                self.log.push(format!("type {c}"));
                i.events.push(Event::Key {
                    key: None,
                    typed: Some(crate::input::Typed::Char(c)),
                });
            }
            _ => {
                // Let things play out: a shot lands, a plate times out.
                self.log.push("wait".into());
                for _ in 0..40 {
                    let idle = self.intents();
                    let fx = self.g.tick(0.1, &idle);
                    self.apply(fx, 0);
                    self.check();
                }
            }
        }
        let fx = self.g.tick(delta, &i);
        self.apply(fx, 0);
        self.check();
        self.check_disk();
        self.draw();
    }

    /// What must hold after any frame.
    fn check(&mut self) {
        let g = &self.g;
        let mut what = format!("{:?}", g.mode);
        if g.in_demo() {
            what = format!("demo {what}");
        } else if g.watching() {
            what = format!("watch {what}");
        } else if g.mode == Mode::Editor {
            what = format!("{what} {:?}", g.editor.page);
        } else if let (Mode::Versus, Some(vs)) = (g.mode, g.versus.live.as_ref()) {
            what = format!(
                "{what} {:?}{}{}",
                vs.stage,
                if vs.paused { " paused" } else { "" },
                if vs.layout.is_some() { " map" } else { "" }
            );
        } else if let (Mode::Playing | Mode::GameOver, Some(r)) = (g.mode, g.play.run.as_ref()) {
            what = format!(
                "{what} {:?}{}",
                r.phase,
                if g.play.challenge.is_some() || g.play.custom_challenge.is_some() {
                    " challenge"
                } else {
                    ""
                }
            );
        }
        *self.seen.entry(what).or_default() += 1;
        *self
            .seen
            .entry(format!("~records {}", g.history.file.records.len().min(3)))
            .or_default() += 1;
        match g.mode {
            Mode::Playing | Mode::Paused => assert!(g.play.run.is_some(), "play with no run"),
            Mode::Versus => assert!(g.versus.live.is_some(), "versus with no match"),
            Mode::Trial => assert!(g.trial.is_some(), "trial with no trial"),
            _ => {}
        }
        assert!((0..=dmath::MAX_ANGLE_TICKS).contains(&g.play.angle_ticks));
        assert!((0..=POWER_TICKS_MAX).contains(&g.play.power_ticks));
        if !g.spectating() && g.mode != Mode::Title {
            assert!(g.quit_armed.is_none(), "quit armed off the title");
        }
    }
}

/// The random driver. Ignored: it is a search tool, not a regression test.
/// `HUNT_SEEDS=from..to HUNT_FRAMES=n cargo test monkey -- --ignored`.
#[test]
#[ignore]
fn monkey() {
    let range = std::env::var("HUNT_SEEDS").unwrap_or_else(|_| "0..20".into());
    let (from, to) = range.split_once("..").unwrap();
    let (from, to): (u64, u64) = (from.parse().unwrap(), to.parse().unwrap());
    let frames: usize = std::env::var("HUNT_FRAMES")
        .ok()
        .and_then(|f| f.parse().ok())
        .unwrap_or(3000);
    assert!(to - from <= 10_000 && frames <= 200_000);
    let mut failed = Vec::new();
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    for seed in from..to {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut m = Monkey::new(seed);
            let mut at = 0;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for f in 0..frames {
                    at = f;
                    m.step();
                }
            }));
            if outcome.is_err() {
                let tail = m.log.len().saturating_sub(60);
                eprintln!(
                    "SEED {seed} frame {at} mode {:?} tier {:?} mobile {}\n  last inputs: {:?}",
                    m.g.mode,
                    m.g.tier,
                    m.g.display.mobile,
                    &m.log[tail..]
                );
            }
            for (k, v) in &m.seen {
                *seen.entry(k.clone()).or_default() += v;
            }
            outcome.is_ok()
        }));
        if !matches!(result, Ok(true)) {
            failed.push(seed);
        }
    }
    eprintln!("reached: {seen:#?}");
    assert!(failed.is_empty(), "seeds that failed: {failed:?}");
}

// ------------------------------------------------------------ the bugs

const WINDOW: (i32, i32) = (1280, 720);

fn idle() -> Intents {
    Intents {
        window: WINDOW,
        today: TODAY,
        ..Intents::default()
    }
}

fn game() -> Game {
    let mut g = Game::new(false, Save::default());
    g.fit_display(WINDOW, (0, 0));
    g
}

/// One frame with `key` going down, then one idle frame.
fn press(g: &mut Game, key: Key) -> Vec<Effect> {
    let mut fx = g.tick(
        FRAME,
        &Intents {
            events: vec![Event::key(key)],
            keys_held: vec![key],
            ..idle()
        },
    );
    fx.extend(g.tick(FRAME, &idle()));
    fx
}

/// Idle frames of `delta` until `done`; fails the test after `limit`.
fn run_until(g: &mut Game, delta: f64, limit: usize, done: impl Fn(&Game) -> bool) {
    for _ in 0..limit {
        if done(g) {
            return;
        }
        g.tick(delta, &idle());
    }
    panic!("not reached within {limit} frames (mode {:?})", g.mode);
}

/// BUG 1. The shareware cap is only checked when a clear is resolved on
/// screen (`step`). A run paused during the clear hold of its last allowed
/// screen and quit to the title (or an app closed then) comes back through
/// CONTINUE with the clear already resolved by the rebuild, so the cap is
/// never checked: the run plays on past `SHAREWARE_SCREENS`, and can do so
/// again on every later clear.
#[test]
fn a_shareware_run_continued_from_its_last_clear_still_ends_at_the_cap() {
    let cap = crate::tier::SHAREWARE_SCREENS;
    let mut g = game();
    g.tier = crate::tier::Tier::Shareware;
    g.start_run(777, false);
    g.dev.auto = true;
    // The autopilot plays to the clear hold of the cap's last screen.
    run_until(&mut g, 0.05, 60_000, |g| {
        let run = g.play.run.as_ref().unwrap();
        g.mode != Mode::Playing
            || (run.screens_cleared == cap - 1
                && run.phase == Phase::Cleared
                && g.play.clear_hold > 0.0)
    });
    assert_eq!(g.mode, Mode::Playing, "the autopilot ran out of shells");
    g.dev.auto = false;
    // Pause, quit to the title, CONTINUE.
    press(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::Paused);
    press(&mut g, Key::R);
    assert_eq!(g.mode, Mode::Title);
    assert!(g.run_file.resumable.is_some(), "the run is kept");
    press(&mut g, Key::Enter);
    // Whatever CONTINUE shows, the run must end at the cap.
    g.dev.auto = true;
    run_until(&mut g, 0.05, 60_000, |g| g.mode == Mode::GameOver);
    let run = g.play.run.as_ref().unwrap();
    assert_eq!(
        run.screens_cleared, cap,
        "a shareware run ends after {cap} cleared screens"
    );
}

/// BUG 3. A shareware run that reaches the cap ends with shells in hand
/// (`finish_run` from `step`, the run's phase still `Drafting`), and is
/// recorded for REPLAYS like any other. `Record::check` and the watch's
/// own end (`watch_run_drive`, `watch_end`) both insist a watched run ends
/// `Phase::Over`, so WATCH on the END OF SHAREWARE screen, its row on the
/// REPLAYS list and its COPY CODE are all refused as a replay that "does
/// not match": the free edition cannot watch its own best runs.
#[test]
fn a_shareware_run_that_ends_at_the_cap_can_be_watched() {
    let cap = crate::tier::SHAREWARE_SCREENS;
    let mut g = game();
    g.tier = crate::tier::Tier::Shareware;
    g.start_run(777, false);
    g.dev.auto = true;
    run_until(&mut g, 0.05, 60_000, |g| g.mode == Mode::GameOver);
    g.dev.auto = false;
    let run = g.play.run.as_ref().unwrap();
    assert_eq!(run.screens_cleared, cap, "the run ended at the cap");
    assert!(!run.is_over(), "with shells in hand");
    let record = g.history.last_run.clone().expect("it is kept to watch");
    assert_eq!(g.history.file.records.len(), 1, "and listed in REPLAYS");
    // WATCH, on the result screen.
    press(&mut g, Key::W);
    assert!(
        g.watching(),
        "WATCH refused the run just played: {:?} (check: {:?})",
        g.status,
        record.check().err()
    );
}
