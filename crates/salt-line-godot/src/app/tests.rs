//! The core stepped as the node steps it, with no engine: intents in,
//! effects out.

use super::*;
use pretty_assertions::assert_eq;
use salt_line_sim::run::Phase;

use crate::input::{Event, Intents, Key, Pad};
use crate::resume::Saved;

/// A 60 Hz frame.
const FRAME: f64 = 1.0 / 60.0;
/// A 16:9 window, which makes a 320-wide buffer.
const WINDOW: (i32, i32) = (1280, 720);
const TODAY: u64 = 20_000;

fn idle() -> Intents {
    Intents {
        window: WINDOW,
        today: TODAY,
        ..Intents::default()
    }
}

#[test]
fn a_running_trial_uses_the_gameplay_frame_rate_and_a_paused_trial_idles() {
    let mut g = game();
    g.start_trial(1);

    assert!(!g.idle());

    g.trial.as_mut().unwrap().paused = true;
    assert!(g.idle());
}

#[test]
fn a_scoreless_trial_does_not_invent_a_best() {
    let mut g = game();
    g.start_trial(1);
    for _ in 0..20 {
        g.step_trial(2.0);
        if g.trial.as_ref().unwrap().simulation.finished() {
            break;
        }
    }
    let trial = g.trial.as_ref().unwrap();
    assert!(trial.simulation.finished());
    assert_eq!(trial.simulation.score(), 0);
    assert!(trial.result_line.is_empty());
    assert_eq!(g.save.trial_best, 0);
    assert!(!g.take_effects().iter().any(is_settings));
}

#[test]
fn a_trial_names_the_best_it_already_has_and_a_better_score_replaces_it() {
    let mut g = game();
    g.save.trial_best = 75;
    g.start_trial(1);
    for _ in 0..20 {
        g.step_trial(2.0);
        if g.trial.as_ref().unwrap().simulation.finished() {
            break;
        }
    }
    assert_eq!(g.trial.as_ref().unwrap().result_line, "BEST 75");
    assert_eq!(g.save.trial_best, 75);

    assert_eq!(g.trial_result_line(50), "BEST 75");
    let fx = g.take_effects();
    assert!(!fx.iter().any(is_settings));
    assert_eq!(g.trial_result_line(100), "NEW BEST");
    assert_eq!(g.save.trial_best, 100);
    assert!(g.take_effects().iter().any(is_settings));
    assert_eq!(g.trial_result_line(0), "BEST 100");
}

#[test]
fn a_controller_fires_a_live_trial_and_a_resumes_it_from_pause() {
    let mut g = game();
    g.start_trial(1);
    let before = g.trial.as_ref().unwrap().simulation.ammo();
    tick(&mut g, pads(&[Pad::A]));
    let trial = g.trial.as_ref().unwrap();
    assert!(!trial.paused);
    assert_eq!(
        trial.simulation.ammo(),
        before - 1,
        "A is fire while the round is live"
    );
    tick(&mut g, pads(&[Pad::B]));
    assert!(g.trial.as_ref().unwrap().paused);
    let paused_ammo = g.trial.as_ref().unwrap().simulation.ammo();
    tick(&mut g, pads(&[Pad::A]));
    let trial = g.trial.as_ref().unwrap();
    assert!(!trial.paused);
    assert_eq!(trial.simulation.ammo(), paused_ammo, "A resumes from pause");
}

#[test]
fn keypad_enter_resumes_and_restarts_the_trial_without_firing() {
    let mut g = game();
    g.start_trial(7);
    tick(&mut g, keys(&[Key::Escape]));
    assert!(g.trial.as_ref().unwrap().paused);

    tick(&mut g, keys(&[Key::KpEnter]));
    let trial = g.trial.as_ref().unwrap();
    assert!(!trial.paused, "keypad Enter resumes the paused trial");
    assert!(trial.commands.is_empty(), "resuming does not fire");

    for _ in 0..20 {
        g.step_trial(2.0);
    }
    assert!(g.trial.as_ref().unwrap().simulation.finished());
    tick(&mut g, keys(&[Key::KpEnter]));
    let trial = g.trial.as_ref().unwrap();
    assert!(
        !trial.simulation.finished(),
        "keypad Enter restarts the trial"
    );
    assert_eq!(trial.seed, 7);
    assert!(trial.commands.is_empty(), "restarting does not fire");
}

#[test]
fn rejected_trial_shots_are_not_recorded_in_replay_commands() {
    let mut g = game();
    g.start_trial(7);

    // First shot fires cleanly.
    tick(&mut g, keys(&[Key::Space]));
    assert_eq!(g.trial.as_ref().unwrap().commands.len(), 1);

    // Pressing fire while reloading must not append a no-op command.
    tick(&mut g, keys(&[Key::Space]));
    assert_eq!(g.status, "RELOADING");
    assert_eq!(
        g.trial.as_ref().unwrap().commands.len(),
        1,
        "reloading shot must not be recorded in replay"
    );

    // Drain remaining ammo across reload intervals, then fire while empty.
    for _ in 1..salt_line_sim::trial::START_AMMO {
        g.step_trial(salt_line_sim::trial::RELOAD_TICKS as f64 * DT + DT);
        tick(&mut g, keys(&[Key::Space]));
    }
    assert_eq!(g.trial.as_ref().unwrap().simulation.ammo(), 0);
    assert_eq!(
        g.trial.as_ref().unwrap().commands.len(),
        salt_line_sim::trial::START_AMMO as usize
    );

    g.step_trial(salt_line_sim::trial::RELOAD_TICKS as f64 * DT + DT);
    tick(&mut g, keys(&[Key::Space]));
    assert_eq!(g.status, "OUT OF SHELLS");
    assert_eq!(
        g.trial.as_ref().unwrap().commands.len(),
        salt_line_sim::trial::START_AMMO as usize,
        "empty shot must not be recorded in replay"
    );
}

/// One second of frames at `hz`, in one of three paces: `Even`, every
/// frame `1/hz`; `Uneven`, frames 30% long and short by turns; `Micros`,
/// whole microseconds as the engine's clock counts them (6944 and 6945 at
/// 144 Hz), spread so the second is exact. Each pace sums to one second.
fn second_of_frames(hz: u32, pace: Pace) -> Vec<f64> {
    let n = hz as usize;
    match pace {
        Pace::Even => vec![1.0 / f64::from(hz); n],
        Pace::Uneven => (0..n)
            .map(|f| {
                // An odd count leaves the last frame even.
                let j = if f + 1 == n && n % 2 == 1 {
                    1.0
                } else if f % 2 == 0 {
                    1.3
                } else {
                    0.7
                };
                j / f64::from(hz)
            })
            .collect(),
        Pace::Micros => (0..n as u64)
            .map(|f| ((f + 1) * 1_000_000 / n as u64 - f * 1_000_000 / n as u64) as f64 / 1e6)
            .collect(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pace {
    Even,
    Uneven,
    Micros,
}

/// The Drone Trial is the one real-time sim (frame time stepped as whole
/// `DT` ticks, `frame::TickClock`), so it is the one the frame rate could
/// move. Three seconds at each refresh rate phones and monitors run, with
/// even, uneven and whole-microsecond frames: an aim tap on the first
/// frame, and shots on the first frame of the second and third seconds.
/// Each reaches tick 360 with the shots on ticks 120 and 240, and the same
/// state as 60 Hz even. Runs and matches resolve a whole shot when it is
/// fired, so their frame rate only paces the animation.
///
/// A tick due on a frame's last instant runs in that frame, so a shot on
/// the next frame is taken after it. An `f64` sum of frame times fell a
/// hair short at 48, 144 and 165 Hz, and the shot went a tick early.
#[test]
fn the_trial_is_the_same_at_every_refresh_rate() {
    let play = |hz: u32, pace: Pace| {
        let mut g = game();
        g.start_trial(7);
        for first in [keys(&[Key::Up]), keys(&[Key::Space]), keys(&[Key::Space])] {
            for (f, delta) in second_of_frames(hz, pace).into_iter().enumerate() {
                let i = if f == 0 { first.clone() } else { idle() };
                g.tick(delta, &i);
            }
        }
        let t = g.trial.as_ref().unwrap();
        (
            t.simulation.tick(),
            t.simulation.state_hash(),
            t.commands.clone(),
            t.simulation.ammo(),
        )
    };
    let at_60 = play(60, Pace::Even);
    assert_eq!(at_60.0, 360);
    let fired: Vec<_> = at_60.2.iter().map(|c| c.tick).collect();
    assert_eq!(fired, [120, 240], "both shots fired on the second");
    let mut odd = Vec::new();
    for hz in [30, 48, 50, 60, 75, 90, 120, 144, 165, 240] {
        for pace in [Pace::Even, Pace::Uneven, Pace::Micros] {
            let got = play(hz, pace);
            if got != at_60 {
                let fired: Vec<_> = got.2.iter().map(|c| c.tick).collect();
                odd.push((hz, pace, got.0, fired));
            }
        }
    }
    assert!(odd.is_empty(), "differ from 60 Hz even: {odd:?}");
}

/// Keys that went down this frame and are still held.
fn keys(keys: &[Key]) -> Intents {
    Intents {
        events: keys.iter().map(|k| Event::key(*k)).collect(),
        keys_held: keys.to_vec(),
        ..idle()
    }
}

/// A key typed in seed entry, on a key the game does not otherwise read.
fn typing(typed: Typed) -> Intents {
    Intents {
        events: vec![Event::Key {
            key: None,
            typed: Some(typed),
        }],
        ..idle()
    }
}

/// Keys held from an earlier frame, with no new press.
fn held(keys: &[Key]) -> Intents {
    Intents {
        keys_held: keys.to_vec(),
        ..idle()
    }
}

fn pads(buttons: &[Pad]) -> Intents {
    Intents {
        pads: buttons.to_vec(),
        pads_held: buttons.to_vec(),
        ..idle()
    }
}

/// A game at the title, sized for `WINDOW`, with its launch effects taken.
fn game() -> Game {
    let mut g = Game::new(false, Save::default());
    g.fit_display(WINDOW, (0, 0));
    g
}

/// A game in a fresh run on `seed`, a frame in, so the run file is written.
fn playing(seed: u64) -> Game {
    let mut g = game();
    g.start_run(seed, false);
    g.take_effects();
    g.tick(FRAME, &idle());
    g
}

#[test]
fn night_sky_redraws_sparingly_and_freezes_when_paused() {
    let mut g = playing(42);
    g.jump_to(6);
    g.status_time = 0.0;
    g.play.sky_time = 0.0;
    g.take_effects();

    assert!(!g.tick(0.1, &idle()).contains(&Effect::Redraw));
    assert!(g.tick(0.1, &idle()).contains(&Effect::Redraw));
    assert!(!g.tick(0.1, &idle()).contains(&Effect::Redraw));

    g.mode = Mode::Paused;
    let held_time = g.play.sky_time;
    g.tick(0.1, &idle());
    assert_eq!(g.play.sky_time, held_time);
}

fn tick(g: &mut Game, i: Intents) -> Vec<Effect> {
    g.tick(FRAME, &i)
}

/// Idle frames until `done`, or panic after `limit`. Returns every effect.
fn run_until(g: &mut Game, limit: usize, done: impl Fn(&Game) -> bool) -> Vec<Effect> {
    let mut all = Vec::new();
    for _ in 0..limit {
        if done(g) {
            return all;
        }
        all.extend(tick(g, idle()));
    }
    assert!(done(g), "not done after {limit} frames");
    all
}

/// `n` idle frames. Returns every effect.
fn frames(g: &mut Game, n: usize) -> Vec<Effect> {
    (0..n).flat_map(|_| tick(g, idle())).collect()
}

fn count(fx: &[Effect], want: impl Fn(&Effect) -> bool) -> usize {
    fx.iter().filter(|e| want(e)).count()
}

fn is_score(e: &Effect) -> bool {
    matches!(e, Effect::Store(Store::Score { .. }))
}

fn is_settings(e: &Effect) -> bool {
    matches!(e, Effect::Store(Store::Settings))
}

fn is_run_write(e: &Effect) -> bool {
    matches!(e, Effect::RunFile(RunFile::Write(_)))
}

fn entry(seed: u64) -> Entry {
    Entry {
        seed,
        screens: 1,
        shells: 0,
        shots: 40,
        daily: false,
    }
}

/// A run with every shell thrown away: over, and ready to be scored.
fn spent_run(seed: u64) -> RunState {
    let mut run = RunState::new(seed, 320);
    while !run.is_over() {
        if run.fire(Shot::new(1400, 0), false).is_none() {
            // A lucky lob cleared the screen.
            run.resolve_clear();
            run.take_offer(0);
        }
    }
    run
}

/// A run held at its first draft by the autopilot.
fn at_draft() -> Game {
    let mut g = playing(777);
    g.dev.auto = true;
    g.dev.auto_hold_draft = true;
    run_until(&mut g, 5000, |g| {
        g.play.run.as_ref().map(|r| r.phase) == Some(Phase::Drafting)
    });
    g.dev.auto = false;
    g.take_effects();
    g
}

// ------------------------------------------------------------------ modes

#[test]
fn the_game_starts_at_the_title_sized_for_the_window() {
    let mut g = Game::new(false, Save::default());
    let fx = g.fit_display(WINDOW, (0, 0));
    assert_eq!(g.mode, Mode::Title);
    assert_eq!((g.display.buffer_w, g.display.buffer_h), (320, 180));
    assert_eq!(
        fx,
        vec![
            Effect::Buffer {
                w: 320,
                h: 180,
                letterbox: crate::input::Insets::default()
            },
            Effect::Redraw
        ]
    );
}

#[test]
fn a_wider_window_makes_a_wider_buffer() {
    let mut g = Game::new(false, Save::default());
    g.fit_display((1600, 720), (0, 0));
    assert_eq!(g.display.buffer_w, 400);
}

#[test]
fn confirm_on_the_title_starts_todays_daily() {
    let mut g = game();
    let fx = tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.play.daily);
    assert_eq!(g.play.last_seed, daily_seed(TODAY));
    assert_eq!(g.play.run.as_ref().unwrap().width, 320);
    assert!(fx.contains(&Effect::Play(Sound::Ui)));
    assert!(fx.contains(&Effect::Aspect(Aspect::Keep)));
    let bias = salt_line_sim::run::daily_wind_bias(TODAY);
    let sign = if bias > 0 {
        format!("+{bias}")
    } else {
        bias.to_string()
    };
    assert_eq!(g.play.run.as_ref().unwrap().wind_bias, bias);
    assert_eq!(
        g.play.run.as_ref().unwrap().screen.wind,
        f64::from(bias),
        "the first screen's own wind is calm, so the gust is all of it"
    );
    assert_eq!(
        g.status,
        format!("WIND {sign}   SEED {}", format_seed(daily_seed(TODAY)))
    );
    // A new run goes to disk at once, log and all.
    assert_eq!(count(&fx, is_run_write), 1);
}

#[test]
fn a_pad_can_start_a_run_and_the_prompts_follow_it() {
    let mut g = game();
    tick(&mut g, pads(&[Pad::A]));
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.input.controller_active);
    assert_eq!(g.input_label(Action::Fire), "A");
    tick(&mut g, keys(&[Key::Left]));
    assert!(!g.input.controller_active);
    assert_eq!(g.input_label(Action::Fire), "SPACE");
}

#[test]
fn a_challenge_carries_a_hint_arc_and_a_normal_run_leaves_none_behind() {
    let mut g = game();
    g.start_challenge(0);
    assert_eq!(g.play.challenge, Some(0));
    assert!(!g.play.hint_arc.is_empty());
    g.start_run(7, false);
    assert_eq!(g.play.challenge, None);
    assert!(g.play.hint_arc.is_empty());
}

#[test]
fn pasted_and_saved_one_gun_layouts_start_custom_challenges() {
    let challenge = salt_line_sim::challenge::get(0).unwrap();
    let layout = salt_line_sim::challenge::layout(challenge);
    let code = layout.to_code().unwrap();
    let budget = crate::custom::challenge_shots(&layout);

    let mut pasted = game();
    pasted.mode = Mode::Editor;
    pasted.pasted(&code);
    assert_eq!(pasted.mode, Mode::Playing);
    assert_eq!(pasted.play.custom_challenge.as_ref(), Some(&layout));
    assert_eq!(pasted.play.challenge, None);
    assert_eq!(pasted.play.run.as_ref().unwrap().run_seed, layout.digest());
    assert_eq!(pasted.play.run.as_ref().unwrap().shells, budget);
    assert!(!pasted.play.hint_arc.is_empty());
    assert!(!pasted.run_file.run_persist);
    assert!(pasted.play.run.as_ref().unwrap().log.is_empty());

    let mut saved = game();
    saved.start_custom_challenge(layout.clone());
    saved.mode = Mode::GameOver;
    saved.save_custom_challenge_layout();
    let (text, why) = saved
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Store(Store::Layouts { text, why }) => Some((text, why)),
            _ => None,
        })
        .expect("saving a custom challenge writes its layout slot");
    assert_eq!(
        crate::layouts_file::Slots::parse(&text)
            .get(1)
            .unwrap()
            .layout()
            .unwrap(),
        layout
    );
    saved.stored(Store::Layouts { text, why }, true);
    saved.open_row(crate::app::editor::SlotRow::Slot(1));
    assert_eq!(saved.mode, Mode::Playing);
    assert_eq!(saved.play.custom_challenge.as_ref(), Some(&layout));
}

#[test]
fn challenges_begin_at_the_first_uncleared_and_keep_the_best() {
    let mut g = game();
    assert_eq!(g.next_challenge(), 0);
    g.start_challenge(0);
    g.play.run.as_mut().unwrap().shells = 2;
    g.record_challenge_clear();
    assert_eq!(g.save.challenge_best(0), Some(2));
    assert_eq!(g.next_challenge(), 1);
    g.play.run.as_mut().unwrap().shells = 1;
    g.record_challenge_clear();
    assert_eq!(
        g.save.challenge_best(0),
        Some(2),
        "a worse clear keeps the best"
    );
    for i in 1..salt_line_sim::challenge::ALL.len() {
        g.save.record_challenge(i as u8, 1);
    }
    assert_eq!(g.next_challenge(), 0, "all cleared starts over");
}

#[test]
fn custom_challenge_best_is_recorded_by_layout_digest() {
    let challenge = salt_line_sim::challenge::get(0).unwrap();
    let layout = salt_line_sim::challenge::layout(challenge);
    let digest = layout.digest();
    let mut g = game();
    g.start_custom_challenge(layout);
    g.play.run.as_mut().unwrap().shells = 2;
    g.record_challenge_clear();
    assert_eq!(g.save.custom_challenge_best(digest), Some(2));
    assert_eq!(
        Save::parse(&g.save.serialize()).custom_challenge_best(digest),
        Some(2)
    );
}

#[test]
fn custom_challenge_finishes_without_a_run_score_or_replay() {
    let layout = salt_line_sim::challenge::layout(salt_line_sim::challenge::get(0).unwrap());
    let mut g = game();
    g.start_custom_challenge(layout);
    g.play.run.as_mut().unwrap().phase = Phase::Over(salt_line_sim::run::RunOver::OutOfShells);
    g.finish_run();
    assert_eq!(g.mode, Mode::GameOver);
    assert_eq!(g.status, "CHALLENGE FAILED");
    assert!(!g.run_file.run_persist);
    assert!(g.history.last_run.is_none());
    assert!(!g
        .take_effects()
        .iter()
        .any(|effect| matches!(effect, Effect::Store(Store::Score { .. }))));
}

#[test]
fn every_title_row_is_reachable_from_a_pad() {
    let mut g = game();
    tick(&mut g, pads(&[Pad::DpadUp]));
    assert_eq!(g.mode, Mode::Replays, "d-pad up is REPLAYS");
    let mut g = game();
    tick(&mut g, pads(&[Pad::DpadLeft]));
    assert_eq!(g.mode, Mode::Playing, "d-pad left is CHALLENGES");
    assert!(g.play.challenge.is_some());
}

#[test]
fn a_challenge_copies_its_layout_code() {
    let mut g = game();
    g.start_challenge(1);
    g.play.run.as_mut().unwrap().phase =
        salt_line_sim::run::Phase::Over(salt_line_sim::run::RunOver::OutOfShells);
    g.finish_run();
    g.take_effects();
    let fx = tick(&mut g, keys(&[Key::C]));
    let code = fx
        .iter()
        .find_map(|e| match e {
            Effect::Clipboard(c) => Some(c.clone()),
            _ => None,
        })
        .expect("a code is copied");
    let challenge = salt_line_sim::challenge::get(1).unwrap();
    let expected = salt_line_sim::challenge::layout(challenge);
    assert_eq!(
        salt_line_sim::layout::Layout::from_code(&code)
            .unwrap()
            .digest(),
        expected.digest()
    );
    assert_eq!(g.mode, Mode::GameOver);
}

/// The result screen of a cleared custom challenge shows the shells left
/// on the cleared screen, the number its BEST is kept from, and calls it
/// complete: the refund a run would collect for the clear is not added.
#[test]
fn a_cleared_custom_challenge_shows_the_shells_its_best_keeps() {
    let layout = salt_line_sim::challenge::layout(salt_line_sim::challenge::get(0).unwrap());
    let digest = layout.digest();
    let mut g = game();
    g.start_custom_challenge(layout);
    g.dev.auto = true;
    run_until(&mut g, 5000, |g| g.mode == Mode::GameOver);
    let left = g.play.run.as_ref().unwrap().shells;
    assert_eq!(
        g.save.custom_challenge_best(digest),
        Some(left as u8),
        "SHELLS LEFT and BEST read the same clear"
    );
    assert!(!g.challenge_failed());
    assert_eq!(g.status, "CHALLENGE COMPLETE");
}

/// Clearing the last course with the last shell, after four or more shots
/// on it (so no refund), is a completed course, not a failed one.
#[test]
fn the_last_course_cleared_with_the_last_shell_is_complete() {
    let last = salt_line_sim::challenge::ALL.len() - 1;
    let mut g = game();
    g.start_challenge(last);
    g.dev.auto = true;
    let mut spent = false;
    for _ in 0..10_000 {
        if g.mode == Mode::GameOver {
            break;
        }
        // Before the shot that brings down the last target: as if every
        // other shell had been spent missing on this course.
        let ready = g.mode == Mode::Playing && g.play.anim.is_none();
        if let Some(run) = g.play.run.as_mut().filter(|_| ready && !spent) {
            let standing = run
                .screen
                .structures
                .iter()
                .filter(|s| !s.is_down())
                .count();
            if run.phase == Phase::Firing && standing == 1 {
                run.shells = 1;
                run.shots_on_screen = run.shots_on_screen.max(4);
                spent = true;
            }
        }
        tick(&mut g, idle());
    }
    assert!(spent && g.mode == Mode::GameOver);
    assert_eq!(g.play.challenge, Some(last));
    assert_eq!(g.play.run.as_ref().unwrap().shells, 0);
    assert!(!g.challenge_failed(), "the course was cleared");
    assert_eq!(g.status, "CHALLENGE COURSE COMPLETE");
    // PLAY AGAIN starts the course over, as after any completed course.
    tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.play.challenge, Some(0));
}

#[test]
fn a_challenge_leaves_the_run_kept_for_continue() {
    // A run quit to the title is offered as CONTINUE.
    let mut g = playing(77);
    g.mode = Mode::Paused;
    tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.mode, Mode::Title);
    let kept = g.run_file.resumable.clone().expect("CONTINUE is offered");
    tick(&mut g, idle());

    // A challenge from the title, quit back to it, and a custom one.
    tick(&mut g, keys(&[Key::H]));
    assert_eq!(g.play.challenge, Some(0));
    tick(&mut g, idle());
    g.mode = Mode::Paused;
    tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.mode, Mode::Title);
    let layout = salt_line_sim::challenge::layout(salt_line_sim::challenge::get(0).unwrap());
    g.start_custom_challenge(layout);
    g.mode = Mode::Title;
    tick(&mut g, idle());
    g.take_effects();

    assert_eq!(
        g.run_file.resumable.as_ref(),
        Some(&kept),
        "CONTINUE is still offered"
    );
    // So a new run still asks before it replaces the kept one on disk.
    let fx = tick(&mut g, keys(&[Key::N]));
    assert_eq!(g.mode, Mode::Title, "the first press only asks");
    assert!(!fx.iter().any(is_run_write), "nothing overwrote it: {fx:?}");
}

/// Every course starts with fewer than ten shells, so its first shot sounds
/// the low-shell warning, as it does for a course picked from the title.
/// The next course, reached by clearing one, must warn too: the flag is
/// per course, not per sitting.
#[test]
fn the_low_shell_warning_sounds_again_on_the_next_course() {
    let warned = |fx: &[Effect]| fx.contains(&Effect::Play(Sound::LowShell));
    let mut g = game();
    g.start_challenge(0);
    g.dev.auto = true;
    let first = run_until(&mut g, 10_000, |g| g.play.challenge == Some(1));
    assert!(warned(&first), "course 1 warned");
    assert!(!g.play.low_shell_warned, "re-armed for course 2");
    let second = run_until(&mut g, 10_000, |g| {
        g.play.run.as_ref().is_some_and(|r| !r.log.is_empty())
    });
    assert!(warned(&second), "course 2 warned on its first shot");
}

#[test]
fn a_failed_challenge_retries_itself_not_a_seeded_run() {
    let mut g = game();
    g.start_challenge(1);
    g.play.run.as_mut().unwrap().phase =
        salt_line_sim::run::Phase::Over(salt_line_sim::run::RunOver::OutOfShells);
    g.finish_run();
    assert_eq!(g.mode, Mode::GameOver);
    assert!(g.challenge_failed());
    assert_eq!(g.status, "CHALLENGE FAILED", "not COURSE COMPLETE");
    tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(g.play.challenge, Some(1));
    assert_eq!(g.play.run.as_ref().unwrap().shells, 4);
}

#[test]
fn a_phone_remembers_the_controller_across_launches() {
    let mut g = Game::new(true, Save::default());
    assert!(g.input.touch_active);
    tick(&mut g, pads(&[Pad::A]));
    assert_eq!(g.save.controller, Some(true));
    let reloaded = Game::new(true, Save::parse(&g.save.serialize()));
    assert!(reloaded.input.controller_active && !reloaded.input.touch_active);

    let mut g = reloaded;
    tick(
        &mut g,
        Intents {
            events: vec![Event::FingerDown {
                index: 0,
                x: 15.0,
                y: 15.0,
            }],
            ..Intents::default()
        },
    );
    assert_eq!(g.save.controller, Some(false));
    assert!(Game::new(true, g.save.clone()).input.touch_active);
}

#[test]
fn back_pauses_and_back_again_resumes() {
    let mut g = playing(1);
    tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(g.mode, Mode::Paused);
    let fx = tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(g.mode, Mode::Playing);
    assert!(fx.contains(&Effect::Play(Sound::Ui)));
}

#[test]
fn the_platform_back_gesture_is_the_back_action_once() {
    let mut g = playing(1);
    g.events(&[Event::Back]);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Paused);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Paused, "taken once, not held");
}

#[test]
fn quitting_to_the_title_keeps_the_run_for_continue() {
    let mut g = playing(5);
    tick(&mut g, keys(&[Key::Escape]));
    let fx = tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.mode, Mode::Title);
    assert!(g.run_file.resumable.is_some());
    assert!(!fx.contains(&Effect::RunFile(RunFile::Discard)));
    // Entering the title looks at the display again.
    assert!(fx.contains(&Effect::RecheckDisplay));

    // Confirm is CONTINUE now, and puts the player back where they were.
    let seed = g.play.run.as_ref().unwrap().run_seed;
    tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.run_file.resumed);
    assert_eq!(g.play.run.as_ref().unwrap().run_seed, seed);
    assert_eq!(g.status, format!("SCREEN 1  SEED {}", format_seed(seed)));
}

#[test]
fn a_new_run_over_a_saved_one_asks_twice() {
    let mut g = playing(5);
    tick(&mut g, keys(&[Key::Escape]));
    tick(&mut g, keys(&[Key::R]));
    let fx = tick(&mut g, keys(&[Key::N]));
    assert_eq!(g.mode, Mode::Title);
    assert_eq!(g.run_file.discard_armed, Some("daily"));
    assert!(fx.contains(&Effect::Play(Sound::Ui)));
    // A different action arms itself instead.
    tick(&mut g, keys(&[Key::S]));
    assert_eq!(g.run_file.discard_armed, Some("seed"));
    tick(&mut g, keys(&[Key::N]));
    tick(&mut g, keys(&[Key::N]));
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.play.daily);
    assert!(g.run_file.resumable.is_none());
    assert_eq!(g.run_file.discard_armed, None);
}

#[test]
fn controls_and_back() {
    let mut g = game();
    tick(&mut g, keys(&[Key::V]));
    assert_eq!(g.mode, Mode::Controls);
    tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(g.mode, Mode::Title);
}

#[test]
fn back_on_the_title_quits_on_the_second_press() {
    let mut g = game();
    assert!(!tick(&mut g, keys(&[Key::Escape])).contains(&Effect::Quit));
    assert!(g.quit_armed.is_some());
    tick(&mut g, Intents::default());
    assert!(tick(&mut g, keys(&[Key::Escape])).contains(&Effect::Quit));
}

#[test]
fn an_armed_quit_on_the_title_lapses() {
    let mut g = game();
    tick(&mut g, keys(&[Key::Escape]));
    assert!(g.busy(), "the lapse needs frames to count down");
    let frames = (versus::QUIT_CONFIRM / FRAME).ceil() as usize + 1;
    for _ in 0..frames {
        tick(&mut g, Intents::default());
    }
    assert_eq!(g.quit_armed, None);
    assert!(!tick(&mut g, keys(&[Key::Escape])).contains(&Effect::Quit));
}

#[test]
fn leaving_the_title_disarms_quit() {
    let mut g = game();
    tick(&mut g, keys(&[Key::Escape]));
    tick(&mut g, keys(&[Key::V]));
    assert_eq!(g.mode, Mode::Controls);
    assert_eq!(g.quit_armed, None);
    tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(g.mode, Mode::Title);
    assert!(!tick(&mut g, keys(&[Key::Escape])).contains(&Effect::Quit));
}

// ------------------------------------------------------------- seed entry

#[test]
fn a_lowercase_seed_is_stored_as_the_capitals_it_draws() {
    let mut g = game();
    g.open_seed_entry();
    for c in "salt".chars() {
        tick(&mut g, typing(Typed::Char(c)));
    }
    assert_eq!(g.seed_text, "SALT");
    tick(&mut g, typing(Typed::Enter));
    assert_eq!(g.play.last_seed, parse_seed("SALT"));
}

#[test]
fn a_typed_character_the_face_cannot_draw_is_not_kept_in_the_seed() {
    // `#`, `_` and `@` have no glyph, so they drew as a gap: `SALT_LINE`
    // looked like `SALT LINE` and named a different run.
    let mut g = game();
    g.open_seed_entry();
    for c in "salt_line#@ 1.".chars() {
        tick(&mut g, typing(Typed::Char(c)));
    }
    assert_eq!(g.seed_text, "SALTLINE 1.");
    assert!(g
        .seed_text
        .chars()
        .all(|c| crate::font::small_glyph(c).is_some()));
    tick(&mut g, typing(Typed::Enter));
    assert_eq!(g.play.last_seed, parse_seed("SALTLINE 1."));
}

#[test]
fn a_typed_seed_starts_that_run() {
    let mut g = game();
    tick(&mut g, keys(&[Key::S]));
    assert_eq!(g.mode, Mode::SeedEntry);
    for c in "SALTY".chars() {
        tick(&mut g, typing(Typed::Char(c)));
    }
    tick(&mut g, typing(Typed::Backspace));
    assert_eq!(g.seed_text, "SALT");
    tick(&mut g, typing(Typed::Enter));
    assert_eq!(g.mode, Mode::Playing);
    assert!(!g.play.daily);
    assert_eq!(g.play.last_seed, parse_seed("SALT"));
}

#[test]
fn a_blank_seed_is_todays_daily_seed_but_not_a_daily_run() {
    let mut g = game();
    tick(&mut g, keys(&[Key::S]));
    tick(
        &mut g,
        Intents {
            today: TODAY + 1,
            ..typing(Typed::Enter)
        },
    );
    assert_eq!(g.play.last_seed, daily_seed(TODAY + 1));
    assert!(!g.play.daily);
}

#[test]
fn seed_text_stops_at_twenty_characters_and_escape_leaves() {
    let mut g = game();
    g.open_seed_entry();
    for _ in 0..30 {
        tick(&mut g, typing(Typed::Char('7')));
    }
    assert_eq!(g.seed_text.len(), SEED_MAX);
    tick(&mut g, typing(Typed::Escape));
    assert_eq!(g.mode, Mode::Title);
}

#[test]
fn the_controller_types_on_the_keypad() {
    let mut g = game();
    g.open_seed_entry();
    // Right once from the first key, then A presses it.
    tick(&mut g, pads(&[Pad::DpadRight]));
    tick(&mut g, pads(&[Pad::A]));
    assert_eq!(g.seed_text, "B");
    assert_eq!(keypad::KEYS[1], Action::Type('B'));
    // B deletes, then leaves once nothing is typed.
    tick(&mut g, pads(&[Pad::B]));
    assert_eq!(g.seed_text, "");
    assert_eq!(g.mode, Mode::SeedEntry);
    tick(&mut g, pads(&[Pad::B]));
    assert_eq!(g.mode, Mode::Title);
}

// ------------------------------------------------------------------ aim

#[test]
fn a_tap_steps_the_aim_once_and_is_learned_once() {
    let mut g = playing(1);
    let quantum = g
        .play
        .run
        .as_ref()
        .unwrap()
        .loadout
        .angle_quantum_ticks
        .max(1);
    let fx = tick(&mut g, keys(&[Key::Right]));
    assert_eq!(g.play.angle_ticks, 900 + quantum);
    assert_eq!(g.save.learned & LEARN_ANGLE, LEARN_ANGLE);
    let learned = |e: &Effect| matches!(e, Effect::Store(Store::Learned));
    assert_eq!(count(&fx, learned), 1);
    let fx = tick(&mut g, keys(&[Key::Right]));
    assert_eq!(count(&fx, learned), 0, "already learned");
}

#[test]
fn a_held_key_repeats_after_the_delay() {
    let mut g = playing(1);
    tick(&mut g, keys(&[Key::Up]));
    assert_eq!(g.play.power_ticks, 605);
    // Held for just under the delay: nothing more.
    for _ in 0..16 {
        tick(&mut g, held(&[Key::Up]));
    }
    assert_eq!(g.play.power_ticks, 605);
    // Held on: repeats every 35 ms, about one every other frame.
    for _ in 0..60 {
        tick(&mut g, held(&[Key::Up]));
    }
    assert!(g.play.power_ticks > 605 + 5 * 20, "{}", g.play.power_ticks);
    // Let go: it stops.
    let before = g.play.power_ticks;
    tick(&mut g, idle());
    tick(&mut g, idle());
    assert_eq!(g.play.power_ticks, before);
}

/// A key, pad button or stick let go and pushed again on a screen that does
/// not read it (the pause plate here; a shell in the air or a draft too) is
/// a new press when play reads it again: one step, then the delay. It used
/// to keep the old hold's repeat state and step at the full repeat rate at
/// once. One held all the way through carries on repeating, as before.
#[test]
fn a_hold_let_go_and_pushed_again_while_paused_starts_over() {
    let quantum = |g: &Game| {
        g.play
            .run
            .as_ref()
            .unwrap()
            .loadout
            .angle_quantum_ticks
            .max(1)
    };
    // How each device goes down (a press where it has one) and is held.
    type Press = fn() -> Intents;
    type Hold = fn(&mut Intents);
    let cases: [(&str, Press, Hold); 3] = [
        (
            "key",
            || keys(&[Key::Right]),
            |i| i.keys_held.push(Key::Right),
        ),
        (
            "pad",
            || pads(&[Pad::DpadRight]),
            |i| i.pads_held.push(Pad::DpadRight),
        ),
        ("stick", idle, |i| i.stick[input::STICK_RIGHT] = true),
    ];
    let down = |press: Press, hold: Hold| {
        let mut i = press();
        hold(&mut i);
        i
    };
    for (name, press, hold) in cases {
        let mut g = playing(1);
        let q = quantum(&g);
        // Held well past the delay, so it is repeating.
        tick(&mut g, down(press, hold));
        for _ in 0..40 {
            tick(&mut g, down(idle, hold));
        }
        // Pause, let go there, and push again: the plate reads none of it.
        let mut i = keys(&[Key::Escape]);
        hold(&mut i);
        tick(&mut g, i);
        assert_eq!(g.mode, Mode::Paused, "{name}");
        tick(&mut g, idle());
        tick(&mut g, idle());
        tick(&mut g, down(press, hold));
        let mut i = keys(&[Key::Enter]);
        hold(&mut i);
        tick(&mut g, i);
        assert_eq!(g.mode, Mode::Playing, "{name}");
        // Ten frames in play: under the delay, so a new press is one step.
        let before = g.play.angle_ticks;
        for _ in 0..10 {
            tick(&mut g, down(idle, hold));
        }
        assert_eq!(g.play.angle_ticks, before + q, "{name}");

        // Held on past the delay, then through a pause without a let-go:
        // still repeating.
        for _ in 0..30 {
            tick(&mut g, down(idle, hold));
        }
        let mut i = keys(&[Key::Escape]);
        hold(&mut i);
        tick(&mut g, i);
        let mut i = keys(&[Key::Enter]);
        hold(&mut i);
        tick(&mut g, i);
        assert_eq!(g.mode, Mode::Playing, "{name}");
        let before = g.play.angle_ticks;
        for _ in 0..10 {
            tick(&mut g, down(idle, hold));
        }
        assert!(g.play.angle_ticks >= before + 4 * q, "{name}");
    }
}

#[test]
fn shift_makes_the_steps_coarse_and_the_aim_is_clamped() {
    let mut g = playing(1);
    let mut i = keys(&[Key::Down]);
    i.keys_held.push(Key::Shift);
    tick(&mut g, i);
    assert_eq!(g.play.power_ticks, 550);
    g.play.power_ticks = POWER_TICKS_MAX - 1;
    tick(&mut g, keys(&[Key::Up]));
    assert_eq!(g.play.power_ticks, POWER_TICKS_MAX);
    g.play.angle_ticks = 0;
    tick(&mut g, keys(&[Key::Left]));
    assert_eq!(g.play.angle_ticks, 0);
}

#[test]
fn the_stick_aims_as_the_dpad_does() {
    let mut g = playing(1);
    let mut i = idle();
    i.stick[input::STICK_RIGHT] = true;
    tick(&mut g, i);
    assert!(g.play.angle_ticks > 900);
    assert!(g.input.controller_active);
}

#[test]
fn the_fuse_moves_only_with_airburst() {
    let mut g = playing(1);
    let fuse = g.play.run.as_ref().unwrap().fuse;
    tick(&mut g, keys(&[Key::BracketRight]));
    assert_eq!(g.play.run.as_ref().unwrap().fuse, fuse);
    g.play
        .run
        .as_mut()
        .unwrap()
        .loadout
        .take(Modifier::Airburst);
    tick(&mut g, keys(&[Key::BracketRight]));
    assert!(g.play.run.as_ref().unwrap().fuse > fuse);
}

#[test]
fn reposition_without_enfilade_says_so() {
    let mut g = playing(1);
    tick(&mut g, keys(&[Key::Period]));
    assert_eq!(g.status, "NO ENFILADE");
    assert_eq!(g.play.run.as_ref().unwrap().emplacement_offset, 0.0);
}

#[test]
fn opposing_reposition_presses_cancel_on_the_same_frame() {
    let mut g = playing(1);
    let before_status = g.status.clone();
    tick(&mut g, keys(&[Key::Comma, Key::Period]));
    assert_eq!(g.status, before_status);
    assert_eq!(g.play.run.as_ref().unwrap().emplacement_offset, 0.0);

    g.play
        .run
        .as_mut()
        .unwrap()
        .loadout
        .take(Modifier::Enfilade);
    tick(&mut g, keys(&[Key::Comma, Key::Period]));
    assert_eq!(g.status, before_status);
    assert_eq!(g.play.run.as_ref().unwrap().emplacement_offset, 0.0);

    // Individual presses still move in their respective directions.
    tick(&mut g, keys(&[Key::Period]));
    assert_eq!(g.play.run.as_ref().unwrap().emplacement_offset, 5.0);
    tick(&mut g, keys(&[Key::Comma]));
    assert_eq!(g.play.run.as_ref().unwrap().emplacement_offset, 0.0);
}

// ----------------------------------------------------------------- firing

#[test]
fn firing_replays_the_shot_then_lands_it() {
    let mut g = playing(1);
    let shells = g.play.run.as_ref().unwrap().shells;
    let fx = tick(&mut g, keys(&[Key::Space]));
    assert!(g.play.anim.is_some());
    assert_eq!(g.play.run.as_ref().unwrap().shells, shells - 1);
    assert!(fx.contains(&Effect::Play(Sound::Fire)));
    assert!(fx.contains(&Effect::Play(Sound::Flight)));
    // The log grew, so the run file is written in the same frame.
    assert_eq!(count(&fx, is_run_write), 1);
    assert!(!g.play.last_arc.is_empty());

    // The screen shown is the one before the shot until the shell lands.
    assert!(std::ptr::eq(
        g.shown_screen().unwrap(),
        &g.play.anim.as_ref().unwrap().before
    ));

    // No aiming while it flies.
    let aim = (g.play.angle_ticks, g.play.power_ticks);
    tick(&mut g, keys(&[Key::Up]));
    assert_eq!((g.play.angle_ticks, g.play.power_ticks), aim);

    let fx = run_until(&mut g, 2000, |g| g.play.anim.is_none());
    let impacts = count(&fx, |e| {
        matches!(
            e,
            Effect::Play(Sound::Terrain | Sound::Structure | Sound::Ricochet | Sound::Airburst)
        )
    });
    assert_eq!(impacts, 1);
    assert_eq!(count(&fx, is_run_write), 0, "nothing new to write");
    assert_eq!(g.save.learned & LEARN_CRATER, LEARN_CRATER);
    assert!(std::ptr::eq(
        g.shown_screen().unwrap(),
        &g.play.run.as_ref().unwrap().screen
    ));
}

#[test]
fn a_one_shot_clear_is_an_ace_and_pays_three_shells() {
    let mut g = playing(0xC0FFEE);
    let before = g.play.run.as_ref().unwrap().shells;
    fire_solver(&mut g);
    let fx = run_until(&mut g, 4000, |g| g.play.clear_hold > 0.0);
    assert!(fx.contains(&Effect::Play(Sound::Win)), "a one-shot fans");
    assert!(fx.contains(&Effect::Pulse(crate::haptics::Haptic::Win)));
    let call = g.clear_callout().unwrap();
    assert_eq!(call.headline(), "ACE");
    assert_eq!(call.detail().as_deref(), Some("+3 SHELLS"));
    assert_eq!(g.play.run.as_ref().unwrap().phase, Phase::Cleared);
    assert_eq!(g.play.run.as_ref().unwrap().shells, before - 1);
    run_until(&mut g, 4000, |g| {
        g.play.run.as_ref().map(|r| r.phase) != Some(Phase::Cleared)
    });
    assert_eq!(g.play.run.as_ref().unwrap().shells, before - 1 + 3);
    assert_eq!(g.play.clear_hold, 0.0);
}

#[test]
fn a_two_shot_clear_dings_and_pays_two() {
    let mut g = playing(0xC0FFEE);
    let before = g.play.run.as_ref().unwrap().shells;
    g.play.angle_ticks = 20;
    g.play.power_ticks = 40;
    tick(&mut g, keys(&[Key::Space]));
    run_until(&mut g, 4000, |g| g.play.anim.is_none());
    assert_eq!(g.play.run.as_ref().unwrap().phase, Phase::Firing);
    fire_solver(&mut g);
    let fx = run_until(&mut g, 4000, |g| g.play.clear_hold > 0.0);
    assert!(fx.contains(&Effect::Play(Sound::Hit)));
    assert!(!fx.contains(&Effect::Play(Sound::Win)));
    let call = g.clear_callout().unwrap();
    assert_eq!(call.headline(), "NICE");
    assert_eq!(call.detail().as_deref(), Some("+2 SHELLS"));
    run_until(&mut g, 4000, |g| {
        g.play.run.as_ref().map(|r| r.phase) != Some(Phase::Cleared)
    });
    // Two shells spent, two paid back.
    assert_eq!(g.play.run.as_ref().unwrap().shells, before);
}

#[test]
fn a_scrape_says_clear_and_pays_nothing() {
    let mut g = playing(0xC0FFEE);
    let before = g.play.run.as_ref().unwrap().shells;
    for _ in 0..3 {
        g.play.angle_ticks = 20;
        g.play.power_ticks = 40;
        tick(&mut g, keys(&[Key::Space]));
        run_until(&mut g, 4000, |g| g.play.anim.is_none());
        assert_eq!(g.play.run.as_ref().unwrap().phase, Phase::Firing);
    }
    fire_solver(&mut g);
    let fx = run_until(&mut g, 4000, |g| g.play.clear_hold > 0.0);
    assert!(!fx.contains(&Effect::Play(Sound::Win)));
    assert!(!fx.contains(&Effect::Play(Sound::Hit)));
    let call = g.clear_callout().unwrap();
    assert_eq!(call.headline(), "CLEAR");
    assert_eq!(call.detail(), None);
    run_until(&mut g, 4000, |g| {
        g.play.run.as_ref().map(|r| r.phase) != Some(Phase::Cleared)
    });
    assert_eq!(g.play.run.as_ref().unwrap().shells, before - 4);
}

#[test]
fn a_supply_screen_cheers_the_shells_it_grants_and_leaves_the_gun_live() {
    let mut g = playing(0xC0FFEE);
    g.play
        .run
        .as_mut()
        .unwrap()
        .loadout
        .take(salt_line_sim::modifiers::Modifier::ScavengerRites);
    g.jump_to(4);
    let before = g.play.run.as_ref().unwrap().shells;
    g.play.run.as_mut().unwrap().phase = Phase::Cleared;
    g.play.run.as_mut().unwrap().shots_on_screen = 1;
    g.play.clear_hold = 0.05;
    let fx = run_until(&mut g, 400, |g| g.play.supply_cheer > 0.0);
    assert!(fx.contains(&Effect::Play(Sound::Hit)));
    assert!(fx.contains(&Effect::Pulse(crate::haptics::Haptic::Hit)));
    assert_eq!(g.play.supply_shells, 6);
    assert_eq!(
        crate::presentation::supply_line(g.play.supply_shells),
        "SUPPLY  +6 SHELLS"
    );
    let run = g.play.run.as_ref().unwrap();
    assert_eq!(run.screen_index, 6);
    assert_eq!(run.phase, Phase::Firing);
    // The shot was already counted. The clear pays 3, the gift pays 6.
    assert_eq!(run.shells, before + 3 + 6);
    let aim = g.play.angle_ticks;
    tick(&mut g, keys(&[Key::Right]));
    assert_ne!(g.play.angle_ticks, aim);
    assert!(g.play.supply_cheer > 0.0);
}

#[test]
fn a_full_reserve_says_the_supply_was_full() {
    let mut g = playing(0xC0FFEE);
    {
        let run = g.play.run.as_mut().unwrap();
        run.loadout
            .take(salt_line_sim::modifiers::Modifier::ForcedMarch);
        run.loadout
            .take(salt_line_sim::modifiers::Modifier::ScavengerRites);
        run.shells = run.loadout.cap();
        run.phase = Phase::Cleared;
        run.shots_on_screen = 4;
    }
    g.jump_to(4);
    // jump_to rebuilds the screen and leaves the phase alone.
    g.play.run.as_mut().unwrap().phase = Phase::Cleared;
    g.play.run.as_mut().unwrap().shots_on_screen = 4;
    g.play.clear_hold = 0.05;
    let fx = run_until(&mut g, 400, |g| g.play.supply_cheer > 0.0);
    assert!(!fx.contains(&Effect::Play(Sound::Hit)));
    assert_eq!(g.play.supply_shells, 0);
    assert_eq!(crate::presentation::supply_line(0), "SUPPLY  FULL");
}

#[test]
fn a_draft_into_a_supply_screen_cheers_the_gift() {
    let mut g = at_draft();
    let before = g.play.run.as_ref().unwrap().shells;
    let offer = g.play.run.as_ref().unwrap().offers[0];
    let instant = offer.entry().effect.instant_shells;
    g.play
        .run
        .as_mut()
        .unwrap()
        .loadout
        .take(salt_line_sim::modifiers::Modifier::ScavengerRites);
    g.play.run.as_mut().unwrap().screen_index = 19;
    let fx = tick(&mut g, keys(&[Key::Num1]));
    let run = g.play.run.as_ref().unwrap();
    assert_eq!(run.screen_index, 21);
    assert!(g.play.supply_cheer > 0.0);
    let cap = run.loadout.cap();
    let mid = before.saturating_add(instant).min(cap);
    assert_eq!(run.shells, mid + g.play.supply_shells);
    assert_eq!(
        fx.contains(&Effect::Play(Sound::Hit)),
        g.play.supply_shells > 0
    );
    assert!(fx.contains(&Effect::Play(Sound::Draft)));
}

#[test]
fn a_miss_is_named_on_the_frame_the_crater_appears_and_clears_when_the_next_shell_leaves() {
    let mut g = playing(0xC0FFEE);
    g.play.angle_ticks = 20;
    g.play.power_ticks = 40;
    let fx = tick(&mut g, keys(&[Key::Space]));
    assert!(fx.contains(&Effect::Play(Sound::Fire)));
    assert!(
        g.play.anim.is_some(),
        "the shell is in the air on the fire frame"
    );
    assert_eq!(g.play.miss, None, "the read waits for the hole");
    assert!(std::ptr::eq(
        g.shown_screen().unwrap(),
        &g.play.anim.as_ref().unwrap().before
    ));

    run_until(&mut g, 4000, |g| g.play.miss.is_some());
    assert_eq!(g.play.miss, Some(crate::presentation::MissRead::Short));
    assert!(
        g.play.anim.as_ref().is_some_and(|a| a.done()),
        "the word and the crater are the same frame"
    );
    assert!(std::ptr::eq(
        g.shown_screen().unwrap(),
        &g.play.run.as_ref().unwrap().screen
    ));
    run_until(&mut g, 4000, |g| g.play.anim.is_none());
    assert_eq!(
        g.play.miss,
        Some(crate::presentation::MissRead::Short),
        "the read stays while the next shot is aimed"
    );
    tick(&mut g, keys(&[Key::Space]));
    assert_eq!(g.play.miss, None, "gone the frame the next shell leaves");
}

#[test]
fn a_cup_ends_after_four_screens_and_leaves_the_board_and_the_saved_run() {
    let mut g = game();
    g.run_file.resumable = Some(crate::resume::Saved::of(
        &salt_line_sim::run::RunState::new(7, 320),
        false,
    ));
    g.start_cup(0xC0FFEE);
    assert!(g.play.cup);
    assert!(g.run_file.resumable.is_some(), "CONTINUE stays");
    assert!(!g.run_file.run_persist);
    for _ in 0..12 {
        if g.mode == Mode::GameOver {
            break;
        }
        fire_solver(&mut g);
        run_until(&mut g, 8000, |g| {
            g.mode == Mode::GameOver || (g.play.anim.is_none() && g.play.clear_hold <= 0.0)
        });
    }
    assert_eq!(g.mode, Mode::GameOver);
    let result = g.cup_result();
    assert_eq!(result.screens, 4);
    assert_eq!(result.word, "ACE", "band 0 solves in one shot");
    assert!(g.save.scores.is_empty());
    assert!(g.run_file.resumable.is_some());
    assert!(g.play.cup_new_best);
    assert_eq!(g.save.cup_best(0xC0FFEE).unwrap().aces, result.aces as u8);
    let seed = g.play.last_seed;
    tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.play.cup);
    assert_eq!(g.play.last_seed, seed);
}

/// A cup leaves CONTINUE alone, and CONTINUE afterwards is the endless run
/// again: not cut off as a cup at its next clear and not kept off the
/// board. A course started after a cup is a course too.
#[test]
fn a_run_or_course_started_after_a_cup_is_not_a_cup() {
    let mut g = game();
    g.run_file.resumable = Some(crate::resume::Saved::of(
        &salt_line_sim::run::RunState::new(7, 320),
        false,
    ));
    g.start_cup(0xC0FFEE);
    g.play.run.as_mut().unwrap().shells = 1;
    g.play.angle_ticks = 20;
    g.play.power_ticks = 40;
    tick(&mut g, keys(&[Key::Space]));
    run_until(&mut g, 8000, |g| g.mode == Mode::GameOver);
    assert!(g.play.cup);
    tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(g.mode, Mode::Title);

    g.continue_run();
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(g.play.last_seed, 7);
    assert!(!g.play.cup, "CONTINUE is the endless run");
    g.play.run.as_mut().unwrap().shells = 0;
    g.finish_run();
    assert!(
        g.play.endless_result.is_some(),
        "scored as an endless run, not graded as a cup"
    );
    assert!(g.save.cup_best(7).is_none());

    g.start_cup(0xC0FFEE);
    g.finish_run();
    g.start_challenge(0);
    assert!(!g.play.cup, "a course is not a cup");
    g.start_cup(0xC0FFEE);
    g.finish_run();
    let layout = salt_line_sim::challenge::layout(salt_line_sim::challenge::get(0).unwrap());
    g.start_custom_challenge(layout);
    assert!(g.play.custom_challenge.is_some());
    assert!(!g.play.cup, "a custom challenge is not a cup");
}

#[test]
fn a_cup_that_runs_out_of_shells_is_not_an_ace() {
    let mut g = game();
    g.start_cup(0xC0FFEE);
    g.play.run.as_mut().unwrap().shells = 1;
    g.play.angle_ticks = 20;
    g.play.power_ticks = 40;
    tick(&mut g, keys(&[Key::Space]));
    run_until(&mut g, 8000, |g| g.mode == Mode::GameOver);
    let result = g.cup_result();
    assert!(result.screens < 4);
    assert_eq!(result.word, "CLEAR");
    assert!(g.save.scores.is_empty());
}

/// A cup three screens in, the shell that clears its fourth just fired:
/// the cup is decided, and its flight and clear hold are still to play.
fn cup_decided_in_flight() -> Game {
    let mut g = game();
    g.start_cup(0xC0FFEE);
    while g.play.run.as_ref().unwrap().screens_cleared < 3 {
        fire_solver(&mut g);
        run_until(&mut g, 8000, |g| {
            g.play.anim.is_none() && g.play.clear_hold <= 0.0
        });
    }
    fire_solver(&mut g);
    let run = g.play.run.as_ref().unwrap();
    assert_eq!(run.phase, Phase::Cleared, "band 0 solves in one shot");
    assert!(g.play.anim.is_some(), "the clearing shell is in the air");
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.save.cup_best(0xC0FFEE).is_none());
    g
}

/// The same, a frame into the hold on the cleared fourth screen.
fn cup_decided_in_hold() -> Game {
    let mut g = cup_decided_in_flight();
    run_until(&mut g, 8000, |g| g.play.anim.is_none());
    assert!(g.play.clear_hold > 0.0, "held on the cleared screen");
    assert_eq!(g.mode, Mode::Playing);
    g
}

#[test]
fn quitting_a_cup_on_its_last_clear_keeps_the_cup() {
    // The pause froze the flight or the hold, and QUIT left for the title
    // with the cup never ended: no result, no best. It ends as the hold
    // would have ended it.
    for (when, mut g) in [
        ("flight", cup_decided_in_flight()),
        ("hold", cup_decided_in_hold()),
    ] {
        tick(&mut g, keys(&[Key::Escape]));
        assert_eq!(g.mode, Mode::Paused, "{when}");
        tick(&mut g, keys(&[Key::R]));
        assert_eq!(g.mode, Mode::GameOver, "{when}: the cup's result");
        assert_eq!(g.cup_result().screens, 4, "{when}");
        assert!(g.play.cup_new_best, "{when}");
        assert_eq!(g.save.cup_best(0xC0FFEE).unwrap().screens, 4, "{when}");
        assert!(g.save.scores.is_empty(), "{when}: not on the endless board");
    }
}

#[test]
fn a_cup_paused_by_the_platform_on_its_last_clear_is_saved() {
    // The platform pausing the app froze the flight or the hold, so a kill
    // in the background lost the cup: a cup is never kept to continue. A
    // focus loss alone (alt-tab, the notification shade) still only pauses.
    for (when, mut g) in [
        ("flight", cup_decided_in_flight()),
        ("hold", cup_decided_in_hold()),
    ] {
        g.focus_lost(&[]);
        assert_eq!(g.mode, Mode::Paused, "{when}: focus lost only pauses");
        assert!(g.save.cup_best(0xC0FFEE).is_none(), "{when}");
        let fx = g.app_paused(&[]);
        assert_eq!(g.mode, Mode::GameOver, "{when}: the cup's result");
        assert_eq!(g.save.cup_best(0xC0FFEE).unwrap().screens, 4, "{when}");
        assert!(g.play.cup_new_best, "{when}");
        assert!(
            fx.iter().any(|e| matches!(e, Effect::Store(_))),
            "{when}: the best is written before the app can be killed: {fx:?}"
        );
    }
    // Paused by the platform with no focus loss first, and over the
    // player's own pause, too.
    let mut g = cup_decided_in_hold();
    g.app_paused(&[]);
    assert_eq!(g.mode, Mode::GameOver);
    assert!(g.save.cup_best(0xC0FFEE).is_some());
    let mut g = cup_decided_in_flight();
    tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(g.mode, Mode::Paused);
    g.app_paused(&[]);
    assert_eq!(g.mode, Mode::GameOver);
    assert!(g.save.cup_best(0xC0FFEE).is_some());
}

#[test]
fn closing_on_a_decided_cup_or_challenge_saves_the_result() {
    for (when, mut g) in [
        ("flight", cup_decided_in_flight()),
        ("hold", cup_decided_in_hold()),
    ] {
        let fx = g.closing(&[]);
        assert_eq!(g.mode, Mode::GameOver, "{when}: the cup ends on close");
        assert_eq!(g.save.cup_best(0xC0FFEE).unwrap().screens, 4, "{when}");
        assert!(
            fx.iter()
                .any(|e| matches!(e, Effect::Store(Store::Settings))),
            "{when}: cup best must be flushed on close: {fx:?}"
        );
    }

    let mut g = game();
    g.start_challenge(0);
    fire_solver(&mut g);
    assert_eq!(g.play.run.as_ref().unwrap().phase, Phase::Cleared);
    assert_eq!(g.save.challenge_best(0), None);
    let fx = g.closing(&[]);
    assert!(
        g.save.challenge_best(0).is_some(),
        "challenge clear kept on close"
    );
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::Store(Store::Settings))),
        "challenge best must be flushed on close: {fx:?}"
    );
}

#[test]
fn leaving_a_challenge_as_its_clearing_shell_flies_keeps_the_clear() {
    // The course's best was kept when the clear's flight ended, so a QUIT
    // or a kill while the shell was in the air lost a clear already made.
    let cleared = || {
        let mut g = game();
        g.start_challenge(0);
        fire_solver(&mut g);
        assert_eq!(g.play.run.as_ref().unwrap().phase, Phase::Cleared);
        assert!(g.play.anim.is_some());
        assert_eq!(g.save.challenge_best(0), None);
        g
    };
    let mut g = cleared();
    tick(&mut g, keys(&[Key::Escape]));
    tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.mode, Mode::Title);
    assert!(g.save.challenge_best(0).is_some(), "quit");

    // Over the player's own pause, as over one from focus loss.
    let mut g = cleared();
    tick(&mut g, keys(&[Key::Escape]));
    g.focus_lost(&[]);
    assert_eq!(g.mode, Mode::Paused);
    assert!(
        g.save.challenge_best(0).is_some(),
        "paused, then focus lost"
    );

    let mut g = cleared();
    let fx = g.focus_lost(&[]);
    assert_eq!(g.mode, Mode::Paused, "the flight is paused, not skipped");
    assert!(g.save.challenge_best(0).is_some(), "focus lost");
    assert!(
        fx.iter().any(|e| matches!(e, Effect::Store(_))),
        "written before the app can be killed: {fx:?}"
    );
    // Resumed, the flight and the clear play out as before, once.
    let best = g.save.challenge_best(0);
    tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(g.mode, Mode::Playing);
    run_until(&mut g, 8000, |g| g.play.clear_hold > 0.0);
    assert_eq!(g.save.challenge_best(0), best);
}

#[test]
fn a_worse_cup_is_not_a_new_best_and_an_endless_loss_starts_one() {
    let mut g = game();
    g.start_cup(0xC0FFEE);
    g.finish_run();
    assert!(g.play.cup_new_best);
    let kept = g.save.cup_best(0xC0FFEE).unwrap();
    g.start_cup(0xC0FFEE);
    g.play.run.as_mut().unwrap().shells = 0;
    g.finish_run();
    assert!(
        !g.play.cup_new_best,
        "running out before the first mark is not better"
    );
    assert_eq!(g.save.cup_best(0xC0FFEE).unwrap(), kept);

    let mut g = playing(0xC0FFEE);
    g.finish_run();
    assert!(!g.play.cup);
    assert_eq!(g.mode, Mode::GameOver);
    tick(&mut g, keys(&[Key::N]));
    assert!(g.play.cup);
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(g.play.last_seed, 0xC0FFEE);
}

#[test]
fn an_endless_loss_shows_the_best_on_this_seed_and_keeps_a_better_streak() {
    let mut g = playing(7);
    g.save.place(crate::save_format::Entry {
        seed: 7,
        screens: 12,
        shells: 1,
        shots: 20,
        daily: false,
    });
    g.save.streak_best = 4;
    g.finish_run();
    let mark = g.play.endless_result.unwrap();
    assert_eq!(mark.prior_screens, Some(12));
    assert!(!mark.new_best);
    assert_eq!(mark.streak_best, 4);
    assert!(!mark.streak_new);
    assert_eq!(
        crate::presentation::endless_result_line(
            0,
            mark.prior_screens,
            mark.streak,
            mark.streak_best,
            mark.streak_new,
        )
        .as_deref(),
        Some("BEST HERE 12   STREAK 4")
    );

    let mut g = playing(9);
    // A solved first screen is a one-shot, which sets the streak.
    fire_solver(&mut g);
    run_until(&mut g, 4000, |g| g.play.clear_hold > 0.0);
    run_until(&mut g, 4000, |g| {
        g.play.anim.is_none() && g.play.clear_hold <= 0.0
    });
    g.finish_run();
    let mark = g.play.endless_result.unwrap();
    assert!(mark.new_best);
    assert!(mark.streak_new);
    assert!(g.save.streak_best >= 1);
}

#[test]
fn a_clear_does_not_keep_a_miss_read() {
    let mut g = playing(0xC0FFEE);
    fire_solver(&mut g);
    run_until(&mut g, 4000, |g| g.play.clear_hold > 0.0);
    assert_eq!(g.play.miss, None);
}

fn fire_solver(g: &mut Game) {
    let (angle, power, fuse) = {
        let run = g.play.run.as_ref().unwrap();
        let target = run
            .screen
            .structures
            .iter()
            .position(|s| !s.is_down())
            .unwrap();
        let shot = salt_line_sim::solver::first_solution(&run.screen, &run.loadout, target)
            .unwrap()
            .shot;
        (
            shot.angle_ticks,
            shot.power_ticks,
            run.screen.default_fuse(target),
        )
    };
    if let Some(fuse) = fuse {
        g.play.run.as_mut().unwrap().set_fuse(fuse);
    }
    g.play.angle_ticks = angle;
    g.play.power_ticks = power;
    tick(g, keys(&[Key::Space]));
}

#[test]
fn shell_run_clock_lesson_waits_until_the_reserve_falls_below_starting_value() {
    let mut g = playing(1);
    g.save.learned |= LEARN_WIND;
    assert_eq!(
        g.play.run.as_ref().unwrap().shells,
        salt_line_sim::START_SHELLS
    );

    g.fire();
    assert_eq!(g.save.learned & LEARN_SHELLS, 0);
    assert!(g.play.run.as_ref().unwrap().shells < salt_line_sim::START_SHELLS);

    g.play.anim = None;
    g.fire();
    assert_eq!(g.save.learned & LEARN_SHELLS, LEARN_SHELLS);
}

#[test]
fn the_shells_prompt_shows_only_once_the_reserve_is_below_its_start() {
    const PROMPT: &str = "SHELLS ARE THE RUN CLOCK - SPEND CAREFULLY";
    let mut g = playing(1);
    g.save.learned |= LEARN_ANGLE | LEARN_POWER | LEARN_FIRE | LEARN_CRATER | LEARN_WIND;
    let start = salt_line_sim::START_SHELLS;
    g.play.run.as_mut().unwrap().shells = start + 5;
    assert_eq!(g.onboarding_prompt(Phase::Firing, None), None);
    g.play.run.as_mut().unwrap().shells = start;
    assert_eq!(g.onboarding_prompt(Phase::Firing, None), None);
    g.play.run.as_mut().unwrap().shells = start - 1;
    assert_eq!(
        g.onboarding_prompt(Phase::Firing, None).as_deref(),
        Some(PROMPT)
    );
    g.save.learned |= LEARN_SHELLS;
    assert_eq!(g.onboarding_prompt(Phase::Firing, None), None);
}

#[test]
fn a_long_frame_moves_the_replay_a_tenth_of_a_second_at_most() {
    let mut g = playing(1);
    tick(&mut g, keys(&[Key::Space]));
    let t = g.play.anim.as_ref().unwrap().t;
    g.tick(30.0, &idle());
    assert!((g.play.anim.as_ref().unwrap().t - t - resume::MAX_FRAME_DELTA).abs() < 1e-9);
    g.status_time = 1.0;
    g.tick(f64::NAN, &idle());
    assert_eq!(g.status_time, 1.0, "a NaN frame is no time at all");
    g.tick(-1.0, &idle());
    assert_eq!(g.status_time, 1.0);
}

#[test]
fn the_last_shell_ends_the_run_and_it_is_scored_exactly_once() {
    let mut g = playing(9);
    let seed = g.play.last_seed;
    g.play.run.as_mut().unwrap().shells = 1;
    tick(&mut g, keys(&[Key::Space]));
    let fx = run_until(&mut g, 4000, |g| g.mode == Mode::GameOver);
    assert_eq!(count(&fx, is_score), 1);
    // Not on the board until the write says it is on disk.
    assert!(g.save.scores.is_empty());
    // The run file goes first, as part of the score: nothing discards it
    // unconfirmed ahead of it.
    assert!(!fx.contains(&Effect::RunFile(RunFile::Discard)));
    let score = fx.iter().position(is_score).unwrap();
    // Scored with its line kept in case the board cannot be written.
    let Effect::Store(why) = fx[score].clone() else {
        unreachable!()
    };
    assert_eq!(why.clear(), Some(""), "the finished log must go first");
    match &why {
        Store::Score {
            entries, announce, ..
        } => {
            assert_eq!(entries.iter().map(|e| e.seed).collect::<Vec<_>>(), [seed]);
            assert!(!announce);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(g.run_file.unscored.len(), 1, "waiting until it is on disk");
    assert_eq!(g.save_to_store(&why).scores.len(), 1);
    assert!(g.stored(why, true).is_empty());
    assert_eq!(g.save.scores.len(), 1);
    assert_eq!(g.save.scores[0].seed, seed);
    assert!(g.run_file.unscored.is_empty());
    assert!(fx.contains(&Effect::RecheckDisplay));
    let fx = frames(&mut g, 60);
    assert_eq!(count(&fx, is_score), 0);
    assert_eq!(count(&fx, is_run_write), 0);
}

#[test]
fn game_over_copies_the_seed_and_replays_it() {
    let mut g = playing(9);
    g.finish_run();
    g.take_effects();
    let fx = tick(&mut g, keys(&[Key::C]));
    assert!(fx.contains(&Effect::Clipboard(format_seed(9))));
    assert_eq!(g.status, format!("COPIED {}", format_seed(9)));
    tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(g.play.last_seed, 9);
    g.finish_run();
    tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(g.mode, Mode::Title);
}

#[test]
fn quitting_a_run_that_already_ended_scores_it() {
    let mut g = playing(9);
    *g.play.run.as_mut().unwrap() = spent_run(9);
    g.mode = Mode::Paused;
    let fx = tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.mode, Mode::GameOver);
    assert_eq!(count(&fx, is_score), 1);
    assert!(g.run_file.resumable.is_none());
}

#[test]
fn an_unreadable_save_is_not_written_over() {
    let g = Game::new(
        false,
        Save {
            unreadable: true,
            ..Save::default()
        },
    );
    assert_eq!(g.status, "SAVE COULD NOT BE READ - LEFT UNCHANGED");

    let mut g = playing(1);
    g.save.unreadable = true;
    g.finish_run();
    let fx = g.take_effects();
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::Store(Store::Score { .. }))),
        "the board is not replaced: {fx:?}"
    );
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::RunFile(RunFile::Write(_)))),
        "the finished run stays in the run file: {fx:?}"
    );

    let mut g = game();
    g.save.unreadable = true;
    g.stored(Store::Settings, false);
    assert_eq!(g.status, "SAVE COULD NOT BE READ - LEFT UNCHANGED");
    g.status.clear();
    g.stored(Store::Settings, false);
    assert_eq!(g.status, "", "one note a session");

    let mut g = game();
    g.mark_layouts_unreadable();
    assert!(g.layouts.slots.damaged);
    assert_eq!(g.status, "MAPS COULD NOT BE READ - LEFT UNCHANGED");
    g.mark_history_unreadable();
    assert!(g.history.file.unreadable);
    assert!(g.history.file.written().is_none());
}

#[test]
fn a_board_that_cannot_be_written_keeps_the_run_and_says_so() {
    let mut g = game();
    g.run_file.unscored.push(Unscored {
        entry: entry(1),
        line: "line\n".into(),
    });
    let fx = g.stored(
        Store::Score {
            entries: vec![entry(1)],
            clear: Some(String::new()),
            announce: false,
        },
        false,
    );
    assert_eq!(fx[0], Effect::RunFile(RunFile::Write("line\n".into())));
    assert_eq!(g.run_file.unscored.len(), 1);
    assert_eq!(g.status, "SCORE NOT SAVED");
    assert!(
        g.save.scores.is_empty(),
        "a failed score stays off the board"
    );

    // A save from a newer build fails every write: one note saying why.
    let mut g = game();
    g.save.from_the_future = true;
    g.stored(Store::Settings, false);
    assert_eq!(g.status, "SAVE IS FROM A NEWER VERSION");
    g.status.clear();
    g.stored(Store::Settings, false);
    assert_eq!(g.status, "");
    assert!(g.stored(Store::Learned, false).is_empty());
}

// ------------------------------------------------------------------ draft

#[test]
fn a_draft_pick_takes_the_offer() {
    let mut g = at_draft();
    let offer = g.play.run.as_ref().unwrap().offers[1];
    let fx = tick(&mut g, keys(&[Key::Num2]));
    assert!(g.play.run.as_ref().unwrap().loadout.has(offer));
    assert!(fx.contains(&Effect::Play(Sound::Draft)));
    assert_eq!(g.status, format!("TOOK {}", offer.name()));
    assert_eq!(g.save.learned & LEARN_DRAFT, LEARN_DRAFT);
    // A draft pick is logged, so the run file follows it.
    assert_eq!(count(&fx, is_run_write), 1);
}

#[test]
fn in_a_draft_pad_a_picks_the_second_card_and_does_not_fire() {
    let mut g = at_draft();
    let offer = g.play.run.as_ref().unwrap().offers[1];
    tick(&mut g, pads(&[Pad::A]));
    assert!(g.play.run.as_ref().unwrap().loadout.has(offer));
    assert!(g.play.anim.is_none());
}

#[test]
fn in_a_draft_pad_b_pauses_and_y_takes_the_third_card() {
    let mut g = at_draft();
    let offers = g.play.run.as_ref().unwrap().offers.clone();
    assert!(
        offers.len() >= 3,
        "the third card is the one B used to steal"
    );
    tick(&mut g, pads(&[Pad::B]));
    assert_eq!(g.mode, Mode::Paused);
    assert_eq!(g.play.run.as_ref().unwrap().phase, Phase::Drafting);
    assert_eq!(g.play.run.as_ref().unwrap().loadout.stacks(offers[2]), 0);
    // B on the pause screen resumes; the draft is still open.
    tick(&mut g, pads(&[Pad::B]));
    assert_eq!(g.mode, Mode::Playing);
    tick(&mut g, pads(&[Pad::Y]));
    assert!(g.play.run.as_ref().unwrap().loadout.has(offers[2]));
    assert_ne!(g.play.run.as_ref().unwrap().phase, Phase::Drafting);
}

#[test]
fn the_draft_prompt_names_the_keys_until_a_card_is_taken() {
    let g = at_draft();
    assert_eq!(
        g.onboarding_prompt(Phase::Drafting, None).as_deref(),
        Some("1 2 3  PICK A MODIFIER")
    );
}

#[test]
fn the_draft_prompt_names_the_controller_buttons() {
    let mut g = at_draft();
    g.input.controller_active = true;
    assert_eq!(
        g.onboarding_prompt(Phase::Drafting, None).as_deref(),
        Some("X A Y  PICK A MODIFIER")
    );
}

// ------------------------------------------------------------ drag aiming

fn drag_game() -> Game {
    let mut g = playing(1);
    g.input.touch_active = true;
    g.save.touch_aim = Some(TouchAim::Drag);
    g
}

#[test]
fn a_drag_aims_live_and_fires_on_release() {
    let mut g = drag_game();
    g.events(&[Event::FingerDown {
        index: 0,
        x: 200.0,
        y: 100.0,
    }]);
    g.events(&[Event::FingerMoved {
        index: 0,
        x: 150.0,
        y: 140.0,
    }]);
    tick(&mut g, idle());
    let aim = (g.play.angle_ticks, g.play.power_ticks);
    assert_ne!(aim, (900, 600));
    assert_eq!(g.input.drag_from, Some((900, 600)));
    assert_eq!(
        g.onboarding_prompt(Phase::Firing, None).as_deref(),
        Some("LET GO TO FIRE  PULL BACK TO CANCEL")
    );
    g.events(&[Event::FingerUp { index: 0 }]);
    let fx = tick(&mut g, idle());
    assert!(fx.contains(&Effect::Play(Sound::Fire)));
    assert!(g.play.anim.is_some());
    assert_eq!(g.input.drag_from, None);
}

#[test]
fn a_drag_pulled_back_into_the_dead_zone_cancels() {
    let mut g = drag_game();
    g.events(&[Event::FingerDown {
        index: 0,
        x: 200.0,
        y: 100.0,
    }]);
    g.events(&[Event::FingerMoved {
        index: 0,
        x: 150.0,
        y: 140.0,
    }]);
    tick(&mut g, idle());
    g.events(&[Event::FingerMoved {
        index: 0,
        x: 201.0,
        y: 101.0,
    }]);
    tick(&mut g, idle());
    assert_eq!((g.play.angle_ticks, g.play.power_ticks), (900, 600));
    g.events(&[Event::FingerUp { index: 0 }]);
    tick(&mut g, idle());
    assert!(g.play.anim.is_none());
}

#[test]
fn fire_and_drag_release_on_same_frame_fires_once() {
    let mut g = drag_game();
    let shells_before = g.play.run.as_ref().unwrap().shells;
    let log_before = g.play.run.as_ref().unwrap().log.len();
    // Pull slightly back and down for a high, weak lob that lands short and
    // leaves the screen in Phase::Firing.
    g.events(&[
        Event::FingerDown {
            index: 0,
            x: 200.0,
            y: 100.0,
        },
        Event::FingerMoved {
            index: 0,
            x: 196.0,
            y: 118.0,
        },
    ]);
    tick(&mut g, idle());
    let expected_aim = (g.play.angle_ticks, g.play.power_ticks);
    assert_ne!(expected_aim, (900, 600));

    // Press Enter and lift the drag on the same frame.
    g.events(&[Event::key(Key::Enter), Event::FingerUp { index: 0 }]);
    tick(&mut g, idle());

    let run = g.play.run.as_ref().unwrap();
    assert_eq!(run.shells, shells_before - 1, "must spend only one shell");
    assert_eq!(run.log.len(), log_before + 1, "must log only one shot");
    assert_eq!(
        (
            run.log.last().unwrap().angle_ticks,
            run.log.last().unwrap().power_ticks
        ),
        expected_aim,
        "must fire the released drag aim"
    );
    assert_eq!(g.input.drag_from, None);
}

#[test]
fn firing_or_quitting_mid_drag_clears_drag_from() {
    // Case 1: Firing with Enter while holding a drag must clear drag_from
    // on the flight frame so landing does not restore the pre-drag aim.
    let mut g = drag_game();
    let initial = (g.play.angle_ticks, g.play.power_ticks);
    g.events(&[
        Event::FingerDown {
            index: 0,
            x: 200.0,
            y: 100.0,
        },
        Event::FingerMoved {
            index: 0,
            x: 196.0,
            y: 118.0,
        },
    ]);
    tick(&mut g, idle());
    let fired_aim = (g.play.angle_ticks, g.play.power_ticks);
    assert_ne!(fired_aim, initial);
    assert_eq!(g.input.drag_from, Some(initial));

    g.events(&[Event::key(Key::Enter)]);
    tick(&mut g, idle());
    assert!(g.play.anim.is_some());

    // Next frame enters the anim.is_some() guard in handle_play_input.
    tick(&mut g, idle());
    assert_eq!(
        g.input.drag_from, None,
        "flight frame after firing mid-drag must clear drag_from"
    );
    // Once the shot lands and handle_play_input runs drag_aim again, the
    // fired aim must not be overwritten with the pre-drag aim.
    g.play.anim = None;
    g.play.clear_hold = 0.0;
    tick(&mut g, idle());
    assert_eq!(
        (g.play.angle_ticks, g.play.power_ticks),
        fired_aim,
        "landing after firing mid-drag must keep the fired aim"
    );

    // Case 2: Pausing mid-drag and quitting to title must clear drag_from so
    // a new run does not inherit it.
    let mut g = drag_game();
    g.play.angle_ticks = 420;
    g.play.power_ticks = 310;
    g.events(&[
        Event::FingerDown {
            index: 0,
            x: 200.0,
            y: 100.0,
        },
        Event::FingerMoved {
            index: 0,
            x: 150.0,
            y: 140.0,
        },
    ]);
    tick(&mut g, idle());
    assert_eq!(g.input.drag_from, Some((420, 310)));
    g.events(&[Event::Back]);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Paused);
    g.events(&[Event::key(Key::R)]);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Title);
    assert_eq!(
        g.input.drag_from, None,
        "quitting paused run mid-drag must clear drag_from"
    );

    // Case 3: Leaving versus clears drag_from so a subsequent run cannot
    // inherit a stale drag aim from the match.
    let mut g = drag_game();
    g.start_versus();
    g.input.drag_from = Some((500, 400));
    g.leave_versus();
    assert_eq!(g.mode, Mode::Title);
    assert_eq!(
        g.input.drag_from, None,
        "leaving versus must clear drag_from"
    );
}

#[test]
fn a_platform_canceled_drag_restores_aim_without_firing() {
    let mut g = drag_game();
    let before = (g.play.angle_ticks, g.play.power_ticks);
    g.events(&[
        Event::FingerDown {
            index: 0,
            x: 200.0,
            y: 100.0,
        },
        Event::FingerMoved {
            index: 0,
            x: 150.0,
            y: 140.0,
        },
    ]);
    tick(&mut g, idle());
    assert_ne!((g.play.angle_ticks, g.play.power_ticks), before);

    g.events(&[Event::FingerCanceled { index: 0 }]);
    let fx = tick(&mut g, idle());
    assert!(!fx.contains(&Effect::Play(Sound::Fire)));
    assert!(g.play.anim.is_none());
    assert_eq!((g.play.angle_ticks, g.play.power_ticks), before);

    // The platform can reuse the same finger index after cancellation.
    g.events(&[Event::FingerDown {
        index: 0,
        x: 200.0,
        y: 100.0,
    }]);
    assert!(g.input.touch.drag().is_some());
}

#[test]
fn losing_focus_mid_drag_puts_the_aim_back() {
    let mut g = drag_game();
    g.events(&[Event::FingerDown {
        index: 0,
        x: 200.0,
        y: 100.0,
    }]);
    g.events(&[Event::FingerMoved {
        index: 0,
        x: 150.0,
        y: 140.0,
    }]);
    tick(&mut g, idle());
    g.focus_lost(&[]);
    assert_eq!(g.mode, Mode::Paused);
    // Back by touch: a key press would hand aiming to the keyboard.
    g.events(&[Event::Back]);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Playing);
    tick(&mut g, idle());
    assert_eq!((g.play.angle_ticks, g.play.power_ticks), (900, 600));
    assert!(g.play.anim.is_none());
}

#[test]
fn touch_buttons_press_their_actions() {
    let mut g = playing(1);
    let fire = Button {
        rect: crate::touch::Rect::new(10, 10, 20, 20),
        action: Action::Fire,
    };
    g.set_buttons(&[fire]);
    g.events(&[Event::FingerDown {
        index: 0,
        x: 15.0,
        y: 15.0,
    }]);
    assert!(g.input.touch_active);
    tick(&mut g, idle());
    assert!(g.play.anim.is_some());
    // A key press hands the prompts back to the keyboard.
    tick(&mut g, keys(&[Key::M]));
    assert!(!g.input.touch_active);
}

// -------------------------------------------------------- focus and pause

#[test]
fn a_paused_shot_holds_its_sound_until_the_run_resumes() {
    let mut g = playing(1);
    let fx = tick(&mut g, keys(&[Key::Space]));
    assert!(fx.contains(&Effect::Play(Sound::Flight)));
    assert!(!fx.iter().any(|e| matches!(e, Effect::HoldSfx(_))));
    let fx = g.focus_lost(&[]);
    assert_eq!(g.mode, Mode::Paused);
    assert!(fx.contains(&Effect::HoldSfx(true)));
    let fx = tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(g.mode, Mode::Playing);
    assert!(fx.contains(&Effect::HoldSfx(false)));
}

#[test]
fn losing_focus_pauses_a_live_screen() {
    let mut g = playing(1);
    let fx = g.focus_lost(&[]);
    assert_eq!(g.mode, Mode::Paused);
    assert!(fx.contains(&Effect::Redraw));

    let mut g = playing(1);
    g.app_paused(&[]);
    assert_eq!(g.mode, Mode::Paused);
}

#[test]
fn losing_focus_does_not_pause_a_draft_the_autopilot_or_a_capture() {
    let mut g = at_draft();
    g.focus_lost(&[]);
    assert_eq!(g.mode, Mode::Playing);

    let mut g = playing(1);
    g.dev.auto = true;
    g.focus_lost(&[]);
    assert_eq!(g.mode, Mode::Playing);

    let mut g = playing(1);
    g.dev.capturing = true;
    g.focus_lost(&[]);
    assert_eq!(g.mode, Mode::Playing);

    let mut g = game();
    g.focus_lost(&[]);
    assert_eq!(g.mode, Mode::Title);
}

// --------------------------------------------------------------- settings

#[test]
fn volume_changes_are_written_once_they_settle() {
    let mut g = game();
    tick(&mut g, keys(&[Key::V]));
    let fx = tick(&mut g, keys(&[Key::Left]));
    assert_eq!(g.save.volume, Save::default().volume - 5);
    assert!(fx.contains(&Effect::Volume(g.volume_db())));
    assert!(fx.contains(&Effect::Play(Sound::Ui)));
    assert_eq!(count(&fx, is_settings), 0, "not every step");
    let fx = frames(&mut g, 60);
    assert_eq!(count(&fx, is_settings), 1);
}

#[test]
fn leaving_controls_or_losing_focus_writes_settings_at_once() {
    let mut g = game();
    tick(&mut g, keys(&[Key::V]));
    tick(&mut g, keys(&[Key::L]));
    assert_eq!(g.save.last_arc, Some(false));
    let fx = tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(count(&fx, is_settings), 1);

    // Anywhere else a change is written in its own frame.
    let mut g = playing(1);
    let fx = tick(&mut g, keys(&[Key::M]));
    assert!(g.save.muted);
    assert_eq!(g.status, "SOUND MUTED");
    assert_eq!(count(&fx, is_settings), 1);

    // In Controls, focus loss does not wait for the change to settle.
    let mut g = game();
    tick(&mut g, keys(&[Key::V]));
    tick(&mut g, keys(&[Key::Right]));
    let fx = g.focus_lost(&[]);
    assert_eq!(count(&fx, is_settings), 1);
    assert_eq!(
        count(&g.closing(&[]), is_settings),
        0,
        "nothing left to write"
    );
}

#[test]
fn muting_silences_every_player() {
    let mut g = game();
    let fx = tick(&mut g, keys(&[Key::M]));
    assert!(fx.contains(&Effect::Volume(-80.0)));
    let fx = tick(&mut g, keys(&[Key::M]));
    assert!(fx.contains(&Effect::Volume(g.volume_db())));
    assert!(g.volume_db() < 0.0 && g.volume_db() > -80.0);
}

#[test]
fn the_title_music_button_is_separate_from_effects_and_persists() {
    let mut g = game();
    g.set_buttons(&[button(Action::TitleMusic)]);
    g.events(&[
        Event::FingerDown {
            index: 0,
            x: 5.0,
            y: 5.0,
        },
        Event::FingerUp { index: 0 },
    ]);
    let fx = tick(&mut g, idle());
    assert!(!g.save.title_music);
    assert!(!g.save.muted);
    assert_eq!(g.status, "TITLE MUSIC OFF");
    assert!(fx.contains(&Effect::TitleMusic(false)));
    assert_eq!(count(&fx, is_settings), 1);
}

#[test]
fn starting_a_run_stops_the_title_loop() {
    let mut g = game();
    let fx = tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(g.mode, Mode::Playing);
    assert!(fx.contains(&Effect::TitleMusic(false)));
}

#[test]
fn a_settings_write_that_fails_says_so() {
    let mut g = game();
    g.stored(Store::Settings, false);
    assert_eq!(g.status, "SETTINGS NOT SAVED");
}

// ---------------------------------------------------------- crash reports

#[test]
fn last_sessions_crash_report_is_copied_once_and_retired() {
    let mut g = game();
    g.crash.last_crash = Some("SALT LINE CRASH REPORT".into());
    let fx = tick(&mut g, keys(&[Key::C]));
    assert!(fx.contains(&Effect::Clipboard("SALT LINE CRASH REPORT".into())));
    assert_eq!(
        count(&fx, |e| *e == Effect::CrashReport(CrashReport::Retire)),
        1
    );
    let fx = tick(&mut g, keys(&[Key::C]));
    assert_eq!(
        count(&fx, |e| *e == Effect::CrashReport(CrashReport::Retire)),
        0
    );
    // Starting a run stops offering it; the file was already moved.
    let fx = tick(&mut g, keys(&[Key::Enter]));
    assert!(g.crash.last_crash.is_none());
    assert_eq!(
        count(&fx, |e| *e == Effect::CrashReport(CrashReport::Retire)),
        0
    );
}

#[test]
fn starting_a_run_retires_an_uncopied_report() {
    let mut g = game();
    g.crash.last_crash = Some("report".into());
    let fx = tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(
        count(&fx, |e| *e == Effect::CrashReport(CrashReport::Retire)),
        1
    );
}

#[test]
fn the_error_screen_copies_only_a_finished_report() {
    let mut g = playing(1);
    g.status_time = 2.0;
    let fx = g.broken_tick(FRAME, &keys(&[Key::C]), || None);
    assert!(g.crash.broken);
    assert!(g.idle());
    assert!(fx.iter().all(|e| !matches!(e, Effect::Clipboard(_))));
    assert_eq!(g.status, "REPORT NOT READY - TRY AGAIN");
    let fx = g.broken_tick(FRAME, &keys(&[Key::C]), || Some("report".into()));
    assert!(fx.contains(&Effect::Clipboard("report".into())));
    let fx = g.broken_tick(FRAME, &keys(&[Key::Escape]), || unreachable!());
    assert!(fx.contains(&Effect::Quit));
}

// ----------------------------------------------------------------- resume

#[test]
fn a_rebuild_that_never_finished_is_thrown_away() {
    let mut g = game();
    let fx = g.saved_run(SavedRun::Interrupted);
    assert_eq!(
        fx[0],
        Effect::RunFile(RunFile::Abandon(Abandoned::Interrupted))
    );
    assert_eq!(g.status, resume::Stale::Diverged.note());
    assert_eq!(g.status_time, STALE_STATUS_TIME);
    assert!(g.run_file.resumable.is_none());
}

#[test]
fn a_saved_run_is_offered_and_its_file_put_back() {
    let mut run = RunState::new(42, 320);
    run.fire(Shot::new(1400, 330), false);
    let line = Saved::of(&run, true).to_line();
    let mut g = game();
    let fx = g.saved_run(SavedRun::Found(line));
    assert_eq!(fx, vec![Effect::RunFile(RunFile::Restore)]);
    assert_eq!(g.run_file.resumable.as_ref().map(|s| s.seed), Some(42));

    let fx = tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.play.daily);
    assert_eq!(g.play.run.as_ref().unwrap().log.len(), 1);
    // Already on disk as rebuilt: nothing to write.
    assert_eq!(count(&fx, is_run_write), 0);
}

#[test]
fn a_run_from_another_width_keeps_it_letterboxed_until_the_title() {
    let run = RunState::new(42, 400);
    let mut g = game();
    g.saved_run(SavedRun::Found(Saved::of(&run, false).to_line()));
    let fx = tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(g.display.buffer_w, 400);
    assert!(g.display.kept_width);
    assert!(fx.contains(&Effect::Aspect(Aspect::Keep)));
    tick(&mut g, keys(&[Key::Escape]));
    let fx = tick(&mut g, keys(&[Key::R]));
    assert_eq!(g.mode, Mode::Title);
    let fx = [fx, tick(&mut g, idle())].concat();
    assert_eq!(g.display.buffer_w, 320);
    assert!(!g.display.kept_width);
    assert!(fx.contains(&Effect::Aspect(Aspect::Keep)));
}

#[test]
fn a_saved_run_that_had_ended_is_scored_at_launch() {
    let run = spent_run(3);
    let line = Saved::of(&run, false).to_line();
    let mut g = game();
    let fx = g.saved_run(SavedRun::Found(line.clone()));
    // Put back first, so a clear that cannot be written leaves it in place.
    assert_eq!(fx[0], Effect::RunFile(RunFile::Restore));
    let Effect::Store(why) = fx[1].clone() else {
        panic!("{:?}", fx[1])
    };
    // The file goes before the score, confirmed.
    assert_eq!(why.clear(), Some(""));
    match &why {
        Store::Score { announce, .. } => assert!(announce),
        other => panic!("{other:?}"),
    }
    // Its line kept, in case this launch cannot write the board either.
    let kept: Vec<&str> = g
        .run_file
        .unscored
        .iter()
        .map(|u| u.line.as_str())
        .collect();
    assert_eq!(kept, [line.as_str()]);
    assert!(g.run_file.resumable.is_none());
    g.stored(why, true);
    assert_eq!(g.save.scores.len(), 1);
    assert_eq!(g.status, "LAST RUN SCORED");
}

#[test]
fn a_kept_score_beside_a_saved_run_is_scored_and_the_run_offered() {
    let finished = Saved::of(&spent_run(3), false).to_line();
    let mut live = RunState::new(42, 320);
    live.fire(Shot::new(1400, 330), false);
    let live = Saved::of(&live, false).to_line();
    let mut g = game();
    let fx = g.saved_run(SavedRun::Found(format!("{finished}{live}")));
    assert_eq!(fx[0], Effect::RunFile(RunFile::Restore));
    let Effect::Store(why) = fx[1].clone() else {
        panic!("{:?}", fx[1])
    };
    // The finished line goes, the live one stays, before the board.
    assert_eq!(why.clear(), Some(live.as_str()));
    assert_eq!(g.run_file.resumable.as_ref().map(|s| s.seed), Some(42));
    // Not written: kept, with the run to continue after it.
    let fx = g.stored(why, false);
    assert_eq!(
        fx[0],
        Effect::RunFile(RunFile::Write(format!("{finished}{live}")))
    );

    // A line gone bad beside a good run: the run is kept, alone.
    let mut g = game();
    let fx = g.saved_run(SavedRun::Found(format!("resume junk\n{live}")));
    assert_eq!(fx[0], Effect::RunFile(RunFile::Restore));
    assert_eq!(fx[1], Effect::RunFile(RunFile::Write(live.clone())));
    assert_eq!(g.status_time, STALE_STATUS_TIME);
    assert!(g.run_file.resumable.is_some());
}

#[test]
fn a_save_from_a_newer_build_scores_nothing_and_leaves_the_run_file_alone() {
    let mut g = playing(9);
    g.save.from_the_future = true;
    *g.play.run.as_mut().unwrap() = spent_run(9);
    g.take_effects();
    g.finish_run();
    let fx = g.take_effects();
    // No clear and no save write, which would only be refused: the finished
    // run is written back as it is, for a build that can score it.
    assert_eq!(count(&fx, is_score), 0);
    let line = Saved::of(&spent_run(9), false).to_line();
    assert!(fx.contains(&Effect::RunFile(RunFile::Write(line.clone()))));
    assert_eq!(g.status, "SAVE IS FROM A NEWER VERSION");
    assert_eq!(g.run_file.unscored.len(), 1);

    // At launch too: the file is only put back.
    let mut g = game();
    g.save.from_the_future = true;
    let fx = g.saved_run(SavedRun::Found(line.clone()));
    assert_eq!(count(&fx, is_score), 0);
    assert_eq!(fx[0], Effect::RunFile(RunFile::Restore));
    assert!(!fx.contains(&Effect::RunFile(RunFile::Discard)));
}

#[test]
fn a_score_that_never_touched_the_run_file_leaves_the_waiting_ones_waiting() {
    let mut g = game();
    g.run_file.unscored.push(Unscored {
        entry: entry(1),
        line: "line\n".into(),
    });
    // A `--salt-screen` run with exactly the same entry.
    g.stored(
        Store::Score {
            entries: vec![entry(1)],
            clear: None,
            announce: false,
        },
        true,
    );
    assert_eq!(g.run_file.unscored.len(), 1);
    assert_eq!(g.save.scores.len(), 1);
}

#[test]
fn a_score_at_launch_does_not_hide_a_line_gone_bad() {
    let finished = Saved::of(&spent_run(3), false).to_line();
    let mut g = game();
    let fx = g.saved_run(SavedRun::Found(format!("resume junk\n{finished}")));
    let Some(Effect::Store(why)) = fx.into_iter().find(is_score) else {
        panic!("no score")
    };
    g.stored(why, true);
    assert!(g.status.contains("LAST RUN SCORED"), "{}", g.status);
    assert!(
        g.status.contains(resume::Stale::Damaged.note()),
        "{}",
        g.status
    );
}

#[test]
fn a_run_file_this_build_cannot_read_is_discarded() {
    let mut g = game();
    let fx = g.saved_run(SavedRun::Found("not a run".into()));
    assert!(matches!(
        fx[0],
        Effect::RunFile(RunFile::Abandon(Abandoned::Unreadable(_)))
    ));
    assert_eq!(g.status_time, STALE_STATUS_TIME);
    assert!(g.run_file.resumable.is_none());
}

#[test]
fn continue_that_cannot_rebuild_drops_the_run() {
    let mut g = game();
    let mut saved = Saved::of(&RunState::new(42, 320), false);
    // A logged shot at a screen the run never reached cannot replay.
    saved.log.push(salt_line_sim::run::LoggedShot {
        screen_index: 9,
        angle_ticks: 900,
        power_ticks: 600,
        fuse_tenths: 0,
        emplacement_offset: 0,
    });
    g.run_file.resumable = Some(saved);
    let fx = tick(&mut g, keys(&[Key::Enter]));
    assert!(fx.contains(&Effect::RunFile(RunFile::Discard)));
    assert_eq!(g.mode, Mode::Title);
    assert_eq!(g.status, resume::Stale::Diverged.note());
}

// -------------------------------------------------------------- dev flags

#[test]
fn a_screen_jump_is_not_kept_for_resume() {
    let mut g = game();
    let args = DevArgs::parse(&[
        "--salt-seed".into(),
        "7".into(),
        "--salt-screen".into(),
        "12".into(),
    ]);
    g.start_dev(&args, TODAY);
    assert_eq!(g.play.run.as_ref().unwrap().screen_index, 12);
    assert_eq!(g.status, "SCREEN 13");
    assert!(!g.run_file.run_persist);
    let fx = frames(&mut g, 30);
    assert_eq!(count(&fx, is_run_write), 0);
}

#[test]
fn the_autopilot_starts_a_run_and_plays_it() {
    let mut g = game();
    g.start_dev(&DevArgs::parse(&["--salt-auto".into()]), TODAY);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(g.play.last_seed, daily_seed(TODAY));
    run_until(&mut g, 600, |g| {
        g.play.run.as_ref().unwrap().total_shots > 0
    });
}

// ----------------------------------------------------------------- redraw

#[test]
fn a_quiet_frame_asks_for_no_redraw() {
    let mut g = playing(1);
    g.status_time = 0.0;
    assert!(!g.busy());
    assert_eq!(tick(&mut g, idle()), vec![]);
    let fx = tick(&mut g, keys(&[Key::Up]));
    assert!(fx.contains(&Effect::Redraw));
}

#[test]
fn f1_toggles_the_debug_overlay() {
    let mut g = playing(1);
    tick(&mut g, keys(&[Key::F1]));
    assert!(g.debug);
}

// ----------------------------------------------------------- display fit

#[test]
fn a_phone_starts_with_touch_controls_and_corner_insets() {
    let g = Game::new(true, Save::default());
    assert!(g.input.touch_active);
    assert_eq!(g.display.corner_pad, (10, 6));
    assert_eq!(Game::new(false, Save::default()).display.corner_pad, (0, 0));
}

#[test]
fn a_camera_cutout_is_letterboxed_and_followed() {
    let mut g = Game::new(true, Save::default());
    // A 20:9 phone held landscape with a camera hole on the left.
    g.fit_display((2400, 1080), (96, 0));
    // 2304 usable pixels at 6 screen pixels to one.
    assert_eq!((g.display.buffer_w, g.display.buffer_h), (384, 180));
    assert_eq!(
        g.display.letterbox,
        crate::input::Insets {
            left: 16,
            ..crate::input::Insets::default()
        }
    );
    // The phone turns round: the hole is on the right now.
    let mut i = idle();
    i.window = (2400, 1080);
    i.cutout = (0, 96);
    let fx = tick(&mut g, i);
    assert_eq!(
        g.display.letterbox,
        crate::input::Insets {
            right: 16,
            ..crate::input::Insets::default()
        }
    );
    assert!(fx.contains(&Effect::Buffer {
        w: 384,
        h: 180,
        letterbox: crate::input::Insets {
            right: 16,
            ..crate::input::Insets::default()
        }
    }));
}

#[test]
fn a_home_indicator_is_letterboxed_below_the_playfield() {
    let mut g = Game::new(true, Save::default());
    // The 2400×1080 phone from the camera-hole case, with 60 screen pixels
    // of home indicator added to the height. Usable area stays 2304×1080,
    // six screen pixels to one buffer pixel, so the indicator is 10 rows.
    g.fit_screen((2400, 1140), (96, 0), (0, 60));
    assert_eq!((g.display.buffer_w, g.display.buffer_h), (384, 180));
    assert_eq!(
        g.display.letterbox,
        crate::input::Insets {
            left: 16,
            bottom: 10,
            ..crate::input::Insets::default()
        }
    );
    // Turned the other way, and the indicator still along the bottom.
    let mut i = idle();
    i.window = (2400, 1140);
    i.cutout = (0, 96);
    i.safe_vertical = (0, 60);
    let fx = tick(&mut g, i);
    assert_eq!(
        g.display.letterbox,
        crate::input::Insets {
            right: 16,
            bottom: 10,
            ..crate::input::Insets::default()
        }
    );
    assert!(fx.iter().any(|e| matches!(
        e,
        Effect::Buffer {
            letterbox: crate::input::Insets {
                right: 16,
                bottom: 10,
                ..
            },
            ..
        }
    )));
}

#[test]
fn the_buffer_keeps_its_width_through_a_run() {
    let mut g = playing(1);
    let mut wide = idle();
    wide.window = (1600, 720);
    tick(&mut g, wide.clone());
    assert_eq!(g.display.buffer_w, 320, "the world is as wide as the run");
    // The next run is generated for the window as it is now.
    g.finish_run();
    let mut again = keys(&[Key::R]);
    again.window = (1600, 720);
    tick(&mut g, again);
    assert_eq!(g.display.buffer_w, 400);
    assert_eq!(g.play.run.as_ref().unwrap().width, 400);
}

// ---------------------------------------------------------- touch menus

fn button(action: Action) -> Button {
    Button {
        rect: crate::touch::Rect::new(0, 0, 10, 10),
        action,
    }
}

fn pulses(fx: &[Effect]) -> Vec<crate::haptics::Haptic> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::Pulse(h) => Some(*h),
            _ => None,
        })
        .collect()
}

#[test]
fn a_shot_is_felt_as_it_is_heard_unless_vibration_is_off() {
    use crate::haptics::Haptic;
    for on in [None, Some(true), Some(false)] {
        let mut g = playing(1);
        g.save.haptics = on;
        let mut fx = tick(&mut g, keys(&[Key::Space]));
        assert!(fx.contains(&Effect::Play(Sound::Fire)));
        fx.extend(run_until(&mut g, 4000, |g| g.play.anim.is_none()));
        let heard: Vec<Haptic> = fx
            .iter()
            .filter_map(|e| match e {
                Effect::Play(s) => Haptic::of(*s),
                _ => None,
            })
            .collect();
        assert!(heard.len() >= 2, "the shot fired and ended: {heard:?}");
        if on == Some(false) {
            assert_eq!(pulses(&fx), vec![]);
        } else {
            assert_eq!(pulses(&fx), heard, "on by default");
        }
    }
}

#[test]
fn the_vibration_toggle_is_saved_and_gives_a_sample_when_turned_on() {
    let mut g = game();
    g.mode = Mode::Controls;
    assert!(g.haptics_on());
    let tap = |g: &mut Game| {
        g.set_buttons(&[button(Action::Haptics)]);
        g.events(&[Event::FingerDown {
            index: 0,
            x: 5.0,
            y: 5.0,
        }]);
        g.events(&[Event::FingerUp { index: 0 }]);
        tick(g, idle())
    };
    let fx = tap(&mut g);
    assert_eq!(g.save.haptics, Some(false));
    assert_eq!(pulses(&fx), vec![], "turning it off is not felt");
    let fx = tap(&mut g);
    assert_eq!(g.save.haptics, Some(true));
    assert_eq!(pulses(&fx).len(), 1);
    assert!(g.save.serialize().contains("haptics 1\n"));
}

#[test]
fn shake_off_holds_the_camera_and_is_saved() {
    let mut g = playing(1);
    let before = g.play.run.as_ref().unwrap().screen.clone();
    g.play.cam_x = 10;
    g.play.anim = Some(Anim {
        traces: vec![],
        before,
        t: 1.0,
        longest: 0.0,
        collapsed: vec![],
        settled: 0.01,
        impact_played: true,
        collapse_played: true,
    });
    assert_ne!(g.view().cam_x, 10, "the landing still shakes by default");
    g.mode = Mode::Controls;
    tick(&mut g, keys(&[Key::O]));
    assert_eq!(g.save.reduced_motion, Some(true));
    assert_eq!(g.view().cam_x, 10);
    assert!(g.save.serialize().contains("motion 1\n"));
    assert!(!Save::default().serialize().contains("motion"));
}

#[test]
fn touch_settings_cycle_and_are_written_on_leaving() {
    let mut g = game();
    g.mode = Mode::Controls;
    g.set_buttons(&[button(Action::AimMode)]);
    g.events(&[Event::FingerDown {
        index: 0,
        x: 5.0,
        y: 5.0,
    }]);
    g.events(&[Event::FingerUp { index: 0 }]);
    let fx = tick(&mut g, idle());
    assert_eq!(g.save.touch_aim, Some(TouchAim::Drag));
    assert!(fx.contains(&Effect::Play(Sound::Ui)));
    g.set_buttons(&[button(Action::ArcHint)]);
    g.events(&[Event::FingerDown {
        index: 0,
        x: 5.0,
        y: 5.0,
    }]);
    g.events(&[Event::FingerUp { index: 0 }]);
    tick(&mut g, idle());
    assert_eq!(g.save.arc_hint, Some(DEFAULT_ARC_HINT.next()));
    g.set_buttons(&[button(Action::Back)]);
    g.events(&[Event::FingerDown {
        index: 0,
        x: 5.0,
        y: 5.0,
    }]);
    g.events(&[Event::FingerUp { index: 0 }]);
    let fx = tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Title);
    assert_eq!(count(&fx, is_settings), 1);
}

#[test]
fn seasonal_controls_change_only_cosmetics_and_persist_on_exit() {
    use crate::seasonal::Seasonal;
    let mut g = game();
    g.start_run(42, false);
    let before = Saved::of(g.play.run.as_ref().unwrap(), false).to_line();
    g.mode = Mode::Controls;
    tick(&mut g, keys(&[Key::U]));
    assert_eq!(g.save.seasonal, Some(Seasonal::Off));
    tick(&mut g, idle());
    tick(
        &mut g,
        Intents {
            pads: vec![Pad::RightShoulder],
            ..idle()
        },
    );
    assert_eq!(g.save.seasonal, Some(Seasonal::Halloween));
    g.set_buttons(&[button(Action::Seasonal)]);
    g.events(&[Event::FingerDown {
        index: 0,
        x: 5.0,
        y: 5.0,
    }]);
    g.events(&[Event::FingerUp { index: 0 }]);
    tick(&mut g, idle());
    assert_eq!(g.save.seasonal, Some(Seasonal::Thanksgiving));
    let after = Saved::of(g.play.run.as_ref().unwrap(), false).to_line();
    assert_eq!(before, after, "skins must not change the replay log");
    let fx = tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(count(&fx, is_settings), 1);
    let back = Save::parse(&g.save.serialize());
    assert_eq!(back.seasonal, Some(Seasonal::Thanksgiving));
}

#[test]
fn capture_season_does_not_overwrite_saved_choice() {
    use crate::seasonal::Seasonal;
    let mut g = game();
    g.save.seasonal = Some(Seasonal::Off);
    let args = DevArgs::parse(&["--salt-season=christmas".into()]);
    g.start_dev(&args, TODAY);
    assert_eq!(g.dev.season, Some(Seasonal::Christmas));
    assert_eq!(
        Save::parse(&g.save.serialize()).seasonal,
        Some(Seasonal::Off)
    );
}

#[test]
fn the_touch_keypad_types_a_seed() {
    let mut g = game();
    g.open_seed_entry();
    for key in [
        Action::Type('S'),
        Action::Type('E'),
        Action::Type('A'),
        keypad::DEL,
        Action::Type('A'),
    ] {
        g.set_buttons(&[button(key)]);
        g.events(&[Event::FingerDown {
            index: 0,
            x: 5.0,
            y: 5.0,
        }]);
        g.events(&[Event::FingerUp { index: 0 }]);
        tick(&mut g, idle());
    }
    assert_eq!(g.seed_text, "SEA");
    g.set_buttons(&[button(Action::Confirm)]);
    g.events(&[Event::FingerDown {
        index: 0,
        x: 5.0,
        y: 5.0,
    }]);
    g.events(&[Event::FingerUp { index: 0 }]);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(g.play.last_seed, parse_seed("SEA"));
}

#[test]
fn bind_lines_in_an_existing_save_still_bind() {
    let save = Save::parse(
        "version 2\nbind fire U B\nbind back C X\nbind aim_mode X X\nbind no_such_action L L\n",
    );
    let mut g = Game::new(false, save);
    g.fit_display(WINDOW, (0, 0));
    assert_eq!(g.action_binding(Action::Fire), ("U".into(), "B".into()));
    assert_eq!(g.action_binding(Action::Back), ("C".into(), "X".into()));
    // Unbindable and unknown names bind nothing; their neighbours keep their
    // defaults.
    assert_eq!(g.action_binding(Action::LastArc), ("L".into(), "X".into()));
    assert_eq!(g.action_binding(Action::AimMode), ("".into(), "".into()));
    tick(&mut g, keys(&[Key::Enter]));
    tick(&mut g, keys(&[Key::U]));
    assert!(g.play.anim.is_some(), "U fires");
    tick(&mut g, keys(&[Key::C]));
    assert_eq!(g.mode, Mode::Paused, "C is back");
}

/// The README's own example. F was not a key the game read, so the line
/// took Space away from FIRE and gave it nothing.
#[test]
fn the_readme_bind_example_fires_on_f() {
    let mut g = Game::new(false, Save::parse("version 2\nbind fire F X\n"));
    g.fit_display(WINDOW, (0, 0));
    assert_eq!(g.action_binding(Action::Fire), ("F".into(), "X".into()));
    tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(g.mode, Mode::Playing);
    tick(&mut g, keys(&[Key::Space]));
    assert!(g.play.anim.is_none(), "Space was bound away");
    tick(&mut g, keys(&[Key::F]));
    assert!(g.play.anim.is_some(), "F fires");
}

/// A was not a key either. In play nothing else reads these four; on other
/// screens D, S and W have default actions of their own.
#[test]
fn the_aim_can_be_moved_to_wasd_in_play() {
    let mut g = Game::new(
        false,
        Save::parse(
            "version 2\nbind left A DPAD_LEFT\nbind right D DPAD_RIGHT\n\
             bind up W DPAD_UP\nbind down S DPAD_DOWN\n",
        ),
    );
    g.fit_display(WINDOW, (0, 0));
    tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(g.mode, Mode::Playing);
    let before = (g.play.angle_ticks, g.play.power_ticks);
    tick(&mut g, keys(&[Key::A]));
    assert_ne!(g.play.angle_ticks, before.0, "A turns the barrel");
    tick(&mut g, keys(&[Key::W]));
    assert_ne!(g.play.power_ticks, before.1, "W changes the power");
}

#[test]
fn rebinding_moves_an_action_and_reset_restores_it() {
    let mut g = playing(1);
    g.save
        .bindings
        .push(("fire".into(), "U".into(), "B".into()));
    tick(&mut g, keys(&[Key::Space]));
    assert!(g.play.anim.is_none(), "space no longer fires");
    assert_eq!(g.input_label(Action::Fire), "U");
    tick(&mut g, keys(&[Key::U]));
    assert!(g.play.anim.is_some());

    let mut g = game();
    g.save
        .bindings
        .push(("back".into(), "C".into(), "B".into()));
    g.mode = Mode::Controls;
    let fx = tick(&mut g, keys(&[Key::R]));
    assert!(g.save.bindings.is_empty());
    assert_eq!(g.status, "DEFAULT BINDINGS RESTORED");
    assert_eq!(count(&fx, is_settings), 0, "written on leaving Controls");
}

// ------------------------------------------------------- events in order

fn typed_key(key: Key, typed: Typed) -> Event {
    Event::Key {
        key: Some(key),
        typed: Some(typed),
    }
}

fn with_events(events: Vec<Event>) -> Intents {
    Intents { events, ..idle() }
}

#[test]
fn an_m_typed_in_a_seed_does_not_also_mute() {
    let mut g = game();
    g.open_seed_entry();
    tick(
        &mut g,
        with_events(vec![typed_key(Key::M, Typed::Char('M'))]),
    );
    assert_eq!(g.seed_text, "M");
    assert!(!g.save.muted);
    // Outside seed entry the same key is only a press.
    let mut g = game();
    tick(
        &mut g,
        with_events(vec![typed_key(Key::M, Typed::Char('M'))]),
    );
    assert!(g.save.muted);
}

#[test]
fn the_enter_that_starts_a_seeded_run_does_not_fire_but_a_later_space_does() {
    let mut g = game();
    g.open_seed_entry();
    tick(
        &mut g,
        with_events(vec![
            typed_key(Key::S, Typed::Char('S')),
            typed_key(Key::Enter, Typed::Enter),
        ]),
    );
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(g.play.last_seed, parse_seed("S"));
    assert!(g.play.anim.is_none(), "Enter typed, not pressed");

    // A Space after the Enter, in the same frame, is no longer in seed entry.
    let mut g = game();
    g.open_seed_entry();
    tick(
        &mut g,
        with_events(vec![
            typed_key(Key::Enter, Typed::Enter),
            typed_key(Key::Space, Typed::Char(' ')),
        ]),
    );
    assert_eq!(g.mode, Mode::Playing);
    assert!(
        g.play.anim.is_some(),
        "the Space fired in the run's first frame"
    );
}

#[test]
fn a_key_that_types_nothing_moves_the_keypad_focus() {
    let mut g = game();
    g.open_seed_entry();
    g.input.controller_active = true;
    tick(&mut g, with_events(vec![Event::key(Key::Right)]));
    assert_eq!(g.input.seed_focus.action(), Action::Type('B'));
    assert_eq!(g.seed_text, "");
}

#[test]
fn the_crash_context_sees_the_frame_after_its_events() {
    let mut g = game();
    g.open_seed_entry();
    let mut seen = None;
    g.tick_with(
        FRAME,
        &with_events(vec![typed_key(Key::Enter, Typed::Enter)]),
        |g| seen = Some(g.mode),
    );
    assert_eq!(seen, Some(Mode::Playing));
}

#[test]
fn touches_arrive_with_the_frame() {
    let mut g = playing(1);
    let fire = Button {
        rect: crate::touch::Rect::new(10, 10, 20, 20),
        action: Action::Fire,
    };
    g.set_buttons(&[fire]);
    tick(
        &mut g,
        with_events(vec![
            Event::FingerDown {
                index: 0,
                x: 15.0,
                y: 15.0,
            },
            Event::FingerUp { index: 0 },
        ]),
    );
    assert!(g.input.touch_active);
    assert!(g.play.anim.is_some(), "a tap inside one frame still fires");
}

#[test]
fn a_pause_queued_with_focus_loss_stays_paused() {
    let mut g = playing(1);
    g.set_buttons(&[Button {
        rect: crate::touch::Rect::new(0, 0, 20, 20),
        action: Action::Back,
    }]);
    g.focus_lost(&[Event::FingerDown {
        index: 0,
        x: 5.0,
        y: 5.0,
    }]);
    assert_eq!(g.mode, Mode::Paused);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Paused, "the pause tap must not resume");

    let mut g = playing(1);
    g.focus_lost(&[Event::key(Key::Escape)]);
    assert_eq!(g.mode, Mode::Paused);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Paused, "Escape must not resume");

    let mut g = playing(1);
    g.focus_lost(&[Event::Back]);
    assert_eq!(g.mode, Mode::Paused);
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Paused, "the back gesture must not resume");
}

#[test]
fn a_shot_queued_with_focus_loss_is_frozen_in_the_air() {
    let mut g = playing(1);
    g.set_buttons(&[Button {
        rect: crate::touch::Rect::new(0, 0, 20, 20),
        action: Action::Fire,
    }]);
    let shells = g.play.run.as_ref().unwrap().shells;
    g.focus_lost(&[Event::FingerDown {
        index: 0,
        x: 5.0,
        y: 5.0,
    }]);
    assert_eq!(g.mode, Mode::Paused);
    assert!(
        g.play.anim.is_some(),
        "the shot fired before the picture froze"
    );
    assert_eq!(g.play.run.as_ref().unwrap().shells, shells - 1);
    let t = g.play.anim.as_ref().unwrap().t;
    tick(&mut g, idle());
    assert_eq!(g.mode, Mode::Paused);
    assert_eq!(
        g.play.anim.as_ref().unwrap().t,
        t,
        "the shell does not advance"
    );
    assert_eq!(g.play.run.as_ref().unwrap().shells, shells - 1);
}

#[test]
fn pausing_the_app_lets_go_of_a_finger_still_held() {
    let mut g = playing(1);
    g.set_buttons(&[Button {
        rect: crate::touch::Rect::new(0, 0, 20, 20),
        action: Action::Left,
    }]);
    g.events(&[Event::FingerDown {
        index: 0,
        x: 5.0,
        y: 5.0,
    }]);
    tick(&mut g, idle());
    assert!(g.input.touch.held(Action::Left));
    g.app_paused(&[]);
    assert_eq!(g.mode, Mode::Paused);
    assert!(!g.input.touch.held(Action::Left));
    assert!(!g.input.touch.active());
}

#[test]
fn a_touch_queued_before_focus_is_lost_is_let_go_with_the_rest() {
    let mut g = playing(1);
    let fx = g.focus_lost(&[Event::FingerDown {
        index: 0,
        x: 200.0,
        y: 100.0,
    }]);
    assert!(fx.contains(&Effect::Redraw));
    assert!(g.input.touch_active);
    assert!(!g.input.touch.active(), "no finger left stuck down");
    assert_eq!(g.mode, Mode::Paused);
}

#[test]
fn every_sound_has_its_player_slot_and_its_file() {
    // The node finds a sound's player at `sound as usize`, so `ALL` must be
    // in declaration order; and a sound with no file would play silence.
    let audio = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../art/audio");
    for (i, sound) in Sound::ALL.into_iter().enumerate() {
        assert_eq!(sound as usize, i, "{sound:?} out of order in Sound::ALL");
        let wav = audio.join(format!("{}.wav", sound.file()));
        assert!(wav.is_file(), "{sound:?}: no {}", wav.display());
        let import = audio.join(format!("{}.wav.import", sound.file()));
        assert!(
            import.is_file(),
            "{sound:?}: not imported, no {}",
            import.display()
        );
    }
}

#[test]
fn credits_return_to_settings_and_pages_redraw() {
    let mut g = game();
    tick(&mut g, keys(&[Key::V]));
    tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(g.mode, Mode::Credits);
    let before = g.frame_state();
    tick(&mut g, keys(&[Key::Right]));
    assert_eq!(g.credits_page, 1);
    assert_ne!(before, g.frame_state());
    tick(&mut g, keys(&[Key::Left]));
    assert_eq!(g.credits_page, 0);
    tick(&mut g, keys(&[Key::Left]));
    assert_eq!(g.credits_page, crate::credits::pages().len() - 1);
    tick(&mut g, keys(&[Key::Escape]));
    assert_eq!(g.mode, Mode::Controls);
}

#[test]
fn controller_can_open_page_and_leave_credits() {
    let mut g = game();
    g.mode = Mode::Controls;
    tick(&mut g, pads(&[Pad::A]));
    assert_eq!(g.mode, Mode::Credits);
    tick(&mut g, pads(&[Pad::DpadRight]));
    assert_eq!(g.credits_page, 1);
    tick(&mut g, pads(&[Pad::B]));
    assert_eq!(g.mode, Mode::Controls);
}

// --------------------------------------------------------------- shareware

/// A run one screen short of the shareware cap, played by the autopilot.
fn one_short_of_the_cap(tier: crate::tier::Tier) -> Game {
    let mut g = playing(777);
    g.tier = tier;
    let last = crate::tier::SHAREWARE_SCREENS - 1;
    g.jump_to(last);
    g.play.run.as_mut().unwrap().screens_cleared = last;
    g.dev.auto = true;
    g.take_effects();
    g
}

#[test]
fn a_shareware_run_ends_and_is_scored_at_the_cap() {
    let mut g = one_short_of_the_cap(crate::tier::Tier::Shareware);
    let fx = run_until(&mut g, 20_000, |g| g.mode == Mode::GameOver);
    let run = g.play.run.as_ref().unwrap();
    assert_eq!(run.screens_cleared, crate::tier::SHAREWARE_SCREENS);
    assert!(!run.is_over(), "the cap ends the run, not the shells");
    assert_eq!(count(&fx, is_score), 1);
}

#[test]
fn a_full_run_plays_past_the_shareware_cap() {
    let mut g = one_short_of_the_cap(crate::tier::Tier::Full);
    run_until(&mut g, 20_000, |g| {
        g.play.run.as_ref().unwrap().screens_cleared > crate::tier::SHAREWARE_SCREENS
    });
    assert_ne!(g.mode, Mode::GameOver);
}

#[test]
fn shareware_leaves_challenges_and_the_editor_out() {
    let mut g = game();
    g.tier = crate::tier::Tier::Shareware;
    g.start_challenge(0);
    assert_eq!(g.mode, Mode::Title);
    assert!(g.play.challenge.is_none());
    assert_eq!(g.status, crate::tier::FULL_GAME_ONLY);
    g.open_editor();
    assert_eq!(g.mode, Mode::Title);
}

#[test]
fn the_shareware_flag_parses() {
    assert!(DevArgs::parse(&["--salt-shareware".into()]).shareware);
    assert!(!DevArgs::parse(&[]).shareware);
}

/// Confirm and Fire are both A, and on these screens they are one command
/// (ready, pause, or apply) asked under both names so Enter and Space both
/// work. Anywhere else, A belonging to two actions is a stolen press.
const SAME_PRESS: &[&[Action]] = &[&[Action::Confirm, Action::Fire]];

/// One idle frame, then the default pad buttons that frame asked for. Two
/// actions on one button fail unless `aliases` names them as one command.
/// A direct `pad_pressed` (MAKE MAP's X) is its own reader and aliases with
/// nothing.
fn audit(g: &mut Game, screen: &str, aliases: &[&[Action]]) {
    g.input.pad_audit = Some(Vec::new());
    g.tick(FRAME, &idle());
    let asked = g.input.pad_audit.take().unwrap();
    assert!(
        !asked.is_empty(),
        "{screen}: recorded no pad questions; the audit is not wired to this screen"
    );
    let clashes = pad_clashes(&asked, aliases);
    assert!(
        clashes.is_empty(),
        "{screen}: a default pad button is read by more than one action:\n{}",
        clashes.join("\n")
    );
}

fn pad_clashes(asked: &[PadAsk], aliases: &[&[Action]]) -> Vec<String> {
    let mut pads: Vec<(Pad, Vec<Action>, bool)> = Vec::new();
    let slot = |pads: &mut Vec<(Pad, Vec<Action>, bool)>, pad: Pad| -> usize {
        if let Some(i) = pads.iter().position(|(got, _, _)| *got == pad) {
            i
        } else {
            pads.push((pad, Vec::new(), false));
            pads.len() - 1
        }
    };
    for ask in asked {
        match *ask {
            PadAsk::Action(action) => {
                let Some(pad) = default_pad(action) else {
                    continue;
                };
                let i = slot(&mut pads, pad);
                if !pads[i].1.contains(&action) {
                    pads[i].1.push(action);
                }
            }
            PadAsk::Button(pad) => {
                let i = slot(&mut pads, pad);
                pads[i].2 = true;
            }
        }
    }
    let mut clashes = Vec::new();
    for (pad, actions, direct) in pads {
        let alias = aliases
            .iter()
            .any(|group| actions.iter().all(|action| group.contains(action)));
        let shared = actions.len() > 1 && !alias;
        if shared || (direct && !actions.is_empty()) {
            let mut names: Vec<_> = actions.iter().map(|action| format!("{action:?}")).collect();
            if direct {
                names.push("a direct button".into());
            }
            clashes.push(format!("{pad:?}: {}", names.join(", ")));
        }
    }
    clashes
}

fn default_pad(action: Action) -> Option<Pad> {
    Pad::from_token(crate::input::default_binding(action).1)
}

#[test]
fn each_screen_reads_distinct_default_pad_buttons() {
    audit(&mut game(), "title", &[]);
    let mut titled = game();
    titled.run_file.resumable = Some(Saved::of(&salt_line_sim::run::RunState::new(1, 320), false));
    audit(&mut titled, "title with continue", &[]);
    let mut crashed = game();
    crashed.crash.last_crash = Some("report".into());
    audit(&mut crashed, "title with a crash report", &[]);

    let mut controls = game();
    controls.mode = Mode::Controls;
    audit(&mut controls, "controls", &[]);
    let mut credits = game();
    credits.mode = Mode::Credits;
    audit(&mut credits, "credits", &[]);
    let mut seed = game();
    seed.open_seed_entry();
    audit(&mut seed, "seed entry", &[]);

    let mut firing = playing(1);
    audit(&mut firing, "firing", &[]);
    let mut held = playing(2);
    held.play.clear_hold = 1.0;
    audit(&mut held, "screen clear", &[]);
    let mut flying = playing(3);
    tick(&mut flying, keys(&[Key::Space]));
    assert!(flying.play.anim.is_some(), "a shot to audit in the air");
    audit(&mut flying, "shot in the air", &[]);
    audit(&mut at_draft(), "draft", &[]);
    let mut paused = playing(4);
    paused.mode = Mode::Paused;
    audit(&mut paused, "paused", &[]);

    let mut over = playing(5);
    // A run the history can rebuild. Finishing the frame's fresh run does
    // not: its unlogged aim is not in the record, and WATCH refuses it.
    over.play.run = Some(spent_run(5));
    over.finish_run();
    assert_eq!(over.mode, Mode::GameOver);
    audit(&mut over, "run over", &[]);
    tick(&mut over, pads(&[Pad::DpadUp]));
    assert!(over.watch.is_some(), "WATCH from the result screen");
    audit(&mut over, "watching a run", SAME_PRESS);
    over.watch.as_mut().unwrap().ended = true;
    audit(&mut over, "a watch that has ended", SAME_PRESS);

    let mut replays = game();
    replays.open_replays();
    audit(&mut replays, "replays, empty", &[]);
    let mut listed = playing(6);
    listed.play.run = Some(spent_run(6));
    listed.finish_run();
    listed.open_replays();
    audit(&mut listed, "replays, with a run", &[]);

    let mut course = game();
    course.mode = Mode::GameOver;
    course.play.challenge = Some(0);
    audit(&mut course, "challenge over", &[]);
    course.play.challenge = None;
    course.play.custom_challenge = Some(salt_line_sim::challenge::layout(
        salt_line_sim::challenge::get(0).unwrap(),
    ));
    audit(&mut course, "custom challenge over", &[]);

    let mut setup = game();
    setup.open_versus_setup();
    audit(&mut setup, "versus setup", &[]);
    let mut duel = game();
    duel.start_versus();
    duel.take_effects();
    assert!(duel.versus.live.is_some());
    audit(&mut duel, "versus handoff", SAME_PRESS);
    duel.versus.live.as_mut().unwrap().stage = VersusStage::Aiming;
    audit(&mut duel, "versus aiming", &[]);
    duel.versus.live.as_mut().unwrap().stage = VersusStage::Flight;
    audit(&mut duel, "versus flight", &[]);
    {
        let vs = duel.versus.live.as_mut().unwrap();
        vs.stage = VersusStage::Result;
        vs.paused = false;
        vs.ai = None;
        vs.kept = true;
        vs.duel.phase = crate::versus::Phase::RoundOver(crate::versus::Side::Left);
    }
    audit(&mut duel, "versus round over, human", &[]);
    {
        let vs = duel.versus.live.as_mut().unwrap();
        vs.ai = Some(crate::opponent::Level::Easy);
        vs.duel.phase = crate::versus::Phase::RoundOver(crate::versus::Side::Right);
    }
    audit(&mut duel, "versus round over, against the ai", &[]);
    {
        let vs = duel.versus.live.as_mut().unwrap();
        vs.ai = None;
        vs.duel.phase = crate::versus::Phase::MatchOver(crate::versus::Side::Left);
    }
    audit(&mut duel, "versus match over", &[]);
    duel.versus.live.as_mut().unwrap().paused = true;
    audit(&mut duel, "versus paused", &[]);

    let mut editor = game();
    editor.open_editor();
    audit(&mut editor, "editor start", &[]);
    editor.editor.page = EditorPage::Menu;
    audit(&mut editor, "editor menu", &[]);
    editor.start_draft(crate::editor::Draft::blank());
    audit(&mut editor, "editor", SAME_PRESS);
    editor.editor.page = EditorPage::Slots(EditorPurpose::Open);
    audit(&mut editor, "editor open slot", &[]);
    editor.editor.page = EditorPage::Slots(EditorPurpose::Save);
    audit(&mut editor, "editor save slot", &[]);
    editor.editor.page = EditorPage::Seed;
    audit(&mut editor, "editor seed keypad", &[]);
    editor.editor.page = EditorPage::Name;
    audit(&mut editor, "editor name keypad", &[]);
    let layout = editor.editor.ed.as_ref().unwrap().layout().clone();
    editor.editor.test = Some(TestFire::new(&layout));
    editor.editor.page = EditorPage::Test;
    audit(&mut editor, "editor test fire", &[]);

    let mut trial = game();
    trial.start_trial(1);
    audit(&mut trial, "drone trial", &[]);
    trial.trial.as_mut().unwrap().paused = true;
    audit(&mut trial, "drone trial paused", &[]);

    let mut demo = game();
    demo.start_demo(demo::Started::Menu);
    demo.input.pad_audit = Some(Vec::new());
    demo.tick(FRAME, &idle());
    let asked = demo.input.pad_audit.take().unwrap();
    assert!(
        asked.is_empty(),
        "the demo reads no actions; any pad press ends it, got {asked:?}"
    );

    let mut broken = game();
    broken.input.pad_audit = Some(Vec::new());
    broken.broken_tick(FRAME, &idle(), || None);
    let clashes = pad_clashes(broken.input.pad_audit.as_deref().unwrap(), &[]);
    assert!(
        clashes.is_empty(),
        "error screen: a default pad button is read by more than one action:\n{}",
        clashes.join("\n")
    );
}

fn prime_shake(g: &mut Game) {
    g.bug.default_on = true;
    for _ in 0..30 {
        g.set_accel([0.0, -9.81, 0.0]);
        tick(g, idle());
    }
}

fn shake_until_overlay(g: &mut Game) {
    for i in 0..30 {
        let x = if i % 2 == 0 { 22.0 } else { -22.0 };
        g.set_accel([x, -9.81, 0.0]);
        tick(g, idle());
        if g.bug_overlay_open() {
            return;
        }
    }
    panic!("shake did not open the overlay");
}

#[test]
fn shake_pauses_a_run_and_cancel_resumes_it() {
    let mut g = playing(1);
    assert_eq!(g.mode, Mode::Playing);
    let shells = g.play.run.as_ref().unwrap().shells;
    prime_shake(&mut g);
    shake_until_overlay(&mut g);
    assert!(g.bug_overlay_open());
    assert_eq!(g.mode, Mode::Playing, "the run stays under the overlay");
    assert!(!g.live_play());
    // A shot must not fire while the confirmation is up.
    tick(&mut g, keys(&[Key::Space]));
    assert_eq!(g.play.run.as_ref().unwrap().shells, shells);
    tick(&mut g, keys(&[Key::Escape]));
    assert!(!g.bug_overlay_open());
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.live_play());
}

#[test]
fn shake_is_ignored_while_the_overlay_is_open() {
    let mut g = playing(2);
    prime_shake(&mut g);
    shake_until_overlay(&mut g);
    // Cooldown would also block, but the overlay check is the one named.
    g.bug.detector = crate::shake::Detector::default();
    prime_shake(&mut g);
    for i in 0..30 {
        let x = if i % 2 == 0 { 22.0 } else { -22.0 };
        g.set_accel([x, -9.81, 0.0]);
        tick(&mut g, idle());
    }
    assert!(g.bug_overlay_open());
    tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Report)
    );
    let text = g.bug.ui.as_ref().unwrap().text.clone();
    assert!(text.contains("Nothing was sent anywhere."), "{text}");
    assert!(text.contains("screenshot: user://bug_report.png"), "{text}");
}

#[test]
fn shake_to_report_toggle_is_saved_and_settings_can_open_a_report() {
    let mut g = game();
    g.mode = Mode::Controls;
    g.bug.default_on = true;
    assert!(g.shake_to_report_on());
    tick(&mut g, keys(&[Key::G]));
    assert_eq!(g.save.shake_to_report, Some(false));
    assert!(!g.shake_to_report_on());
    tick(&mut g, keys(&[Key::J]));
    assert!(g.bug_overlay_open());
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Report)
    );
}

#[test]
fn shake_does_nothing_when_the_setting_is_off() {
    let mut g = playing(3);
    g.bug.default_on = false;
    g.save.shake_to_report = Some(false);
    prime_shake(&mut g);
    g.bug.default_on = false;
    for i in 0..30 {
        let x = if i % 2 == 0 { 22.0 } else { -22.0 };
        g.set_accel([x, -9.81, 0.0]);
        tick(&mut g, idle());
    }
    assert!(!g.bug_overlay_open());
}

#[test]
fn bug_overlay_blocks_typed_keys_on_seed_and_editor_keypads() {
    // Seed entry: Enter, C and Escape while the bug overlay is up must drive
    // the overlay rather than typing into the seed or starting/leaving it.
    let mut g = game();
    g.open_seed_entry();
    g.seed_text = "SALT".into();
    prime_shake(&mut g);
    shake_until_overlay(&mut g);
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Confirm)
    );

    let typed_event = |key, typed| Intents {
        events: vec![Event::Key {
            key: Some(key),
            typed: Some(typed),
        }],
        ..idle()
    };

    tick(&mut g, typed_event(Key::Enter, Typed::Enter));
    assert_eq!(
        g.mode,
        Mode::SeedEntry,
        "Enter on bug confirmation must not start a seeded run"
    );
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Report)
    );

    let fx = tick(&mut g, typed_event(Key::C, Typed::Char('c')));
    assert_eq!(g.seed_text, "SALT", "C must not type into seed_text");
    assert!(
        fx.iter().any(|e| matches!(e, Effect::Clipboard(_))),
        "C must copy the bug report"
    );

    tick(&mut g, typed_event(Key::Escape, Typed::Escape));
    assert!(!g.bug_overlay_open(), "Escape must close the bug overlay");
    assert_eq!(
        g.mode,
        Mode::SeedEntry,
        "Escape on bug overlay must not leave seed entry"
    );

    // Editor name keypad: Escape must close the overlay, not leave naming.
    let mut g = game();
    g.open_editor();
    g.start_draft(crate::editor::Draft::blank());
    g.editor.page = EditorPage::Name;
    g.editor.text = "DUNE".into();
    prime_shake(&mut g);
    shake_until_overlay(&mut g);
    tick(&mut g, typed_event(Key::Escape, Typed::Escape));
    assert!(!g.bug_overlay_open());
    assert_eq!(g.mode, Mode::Editor);
    assert_eq!(g.editor.page, EditorPage::Name);
    assert_eq!(g.editor.text, "DUNE");
}

#[test]
fn bug_overlay_blocks_queued_input_on_focus_loss_and_app_pause() {
    let mut g = playing(1);
    let shells = g.play.run.as_ref().unwrap().shells;
    prime_shake(&mut g);
    shake_until_overlay(&mut g);
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Confirm)
    );

    g.focus_lost(&[Event::key(Key::Space)]);
    assert_eq!(
        g.play.run.as_ref().unwrap().shells,
        shells,
        "queued Space on focus_lost must not fire a shell under the bug overlay"
    );
    assert!(g.play.anim.is_none());
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Confirm)
    );

    let mut g = playing(2);
    let shells = g.play.run.as_ref().unwrap().shells;
    prime_shake(&mut g);
    shake_until_overlay(&mut g);
    g.app_paused(&[Event::key(Key::Enter)]);
    assert_eq!(
        g.play.run.as_ref().unwrap().shells,
        shells,
        "queued Enter on app_paused must not fire a shell under the bug overlay"
    );
    assert!(g.play.anim.is_none());
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Report)
    );
}

#[test]
fn bug_overlay_prevents_idle_demo_from_starting_on_title() {
    let mut g = game();
    assert_eq!(g.mode, Mode::Title);
    assert!(g.idle_demo_on());
    prime_shake(&mut g);
    shake_until_overlay(&mut g);
    assert!(g.bug_overlay_open());
    // Sit past IDLE_DEMO_AFTER with no input while reading the confirmation.
    g.set_accel([0.0, -9.81, 0.0]);
    for _ in 0..400 {
        g.tick(0.1, &idle());
    }
    assert!(
        !g.in_demo(),
        "idle demo must not start behind the bug overlay"
    );
    assert_eq!(g.mode, Mode::Title);
    assert_eq!(g.title_idle, 0.0);
    tick(&mut g, keys(&[Key::Enter]));
    let text = &g.bug.ui.as_ref().unwrap().text;
    assert!(text.contains("mode: Title\n"), "{text}");
    assert!(text.contains("run: none\n"), "{text}");
}

#[test]
fn bug_overlay_freezes_editor_test_fire_flight() {
    let mut g = game();
    g.open_editor();
    g.start_draft(crate::editor::Draft::blank());
    tick(&mut g, keys(&[Key::T]));
    assert_eq!(g.editor.page, EditorPage::Test);
    // Prime gravity before firing so the shake opens while the shell is still aloft.
    prime_shake(&mut g);
    g.play.angle_ticks = 900;
    g.play.power_ticks = 900;
    tick(&mut g, keys(&[Key::Space]));
    assert!(g.editor.testing_in_flight());
    shake_until_overlay(&mut g);
    assert!(g.bug_overlay_open());
    let (t_before, settled_before) = {
        let anim = g
            .editor
            .test
            .as_ref()
            .and_then(|t| t.anim.as_ref())
            .expect("test shot should still be in flight when overlay opens");
        (anim.t, anim.settled)
    };
    assert!(
        !g.busy(),
        "editor test flight must not mark the game busy while frozen by the bug overlay"
    );
    g.set_accel([0.0, -9.81, 0.0]);
    for _ in 0..50 {
        let fx = g.tick(0.1, &idle());
        assert!(
            !fx.iter()
                .any(|e| matches!(e, Effect::Play(Sound::Terrain | Sound::Hit))),
            "frozen test shot must not land or play impact sounds under the bug overlay: {fx:?}"
        );
    }
    let anim = g
        .editor
        .test
        .as_ref()
        .and_then(|t| t.anim.as_ref())
        .expect("test shot must remain frozen while bug overlay is open");
    assert_eq!(anim.t, t_before);
    assert_eq!(anim.settled, settled_before);
}

/// Drive the shake detector up to the exact frame that triggers the overlay,
/// returning the accelerometer sample that fires on the next `tick`.
fn shake_to_trigger_frame(g: &mut Game) -> [f32; 3] {
    prime_shake(g);
    for i in 0..30 {
        let sample = [if i % 2 == 0 { 22.0 } else { -22.0 }, -9.81, 0.0];
        let mut probe = g.bug.detector.clone();
        if probe.feed(1.0 / 60.0, sample) {
            return sample;
        }
        g.set_accel(sample);
        tick(g, idle());
        assert!(
            !g.bug_overlay_open(),
            "probe missed the shake trigger frame"
        );
    }
    panic!("shake detector never reached trigger frame");
}

#[test]
fn bug_overlay_ignores_confirm_and_back_on_shake_opening_frame() {
    // Enter on the exact shake-opening frame must neither fire a shell nor
    // skip the Confirm prompt straight to Report.
    let mut g = playing(1);
    let shells = g.play.run.as_ref().unwrap().shells;
    let trigger = shake_to_trigger_frame(&mut g);
    g.set_accel(trigger);
    tick(&mut g, keys(&[Key::Enter]));
    assert!(g.bug_overlay_open());
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Confirm),
        "Enter on the shake opening frame must not skip the confirmation prompt"
    );
    assert_eq!(
        g.play.run.as_ref().unwrap().shells,
        shells,
        "Enter on the shake opening frame must not fire a shell"
    );
    assert!(g.play.anim.is_none());

    // The next frame's Enter works normally.
    g.set_accel([0.0, -9.81, 0.0]);
    tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Report)
    );

    // Escape on the exact shake-opening frame must neither pause the run nor
    // immediately cancel the overlay before the player sees it.
    let mut g = playing(2);
    let trigger = shake_to_trigger_frame(&mut g);
    g.set_accel(trigger);
    tick(&mut g, keys(&[Key::Escape]));
    assert!(
        g.bug_overlay_open(),
        "Escape on the shake opening frame must not cancel the overlay immediately"
    );
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Confirm)
    );
    assert_eq!(
        g.mode,
        Mode::Playing,
        "Escape on the shake opening frame must not pause Playing underneath"
    );

    // The next frame's Escape closes the overlay cleanly.
    g.set_accel([0.0, -9.81, 0.0]);
    tick(&mut g, keys(&[Key::Escape]));
    assert!(!g.bug_overlay_open());
    assert_eq!(g.mode, Mode::Playing);
}

#[test]
fn focus_loss_under_bug_overlay_keeps_playing_mode_for_report_and_resume() {
    let mut g = playing(1);
    prime_shake(&mut g);
    shake_until_overlay(&mut g);
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Confirm)
    );

    // Focus loss while Confirm is up (e.g. notification shade) must not flip
    // Playing to Paused underneath the already-frozen bug overlay.
    g.focus_lost(&[]);
    assert_eq!(
        g.mode,
        Mode::Playing,
        "auto_pause must not switch Playing to Paused behind the bug overlay"
    );
    g.focus_gained();

    // Accepting the report afterwards still records mode: Playing.
    g.set_accel([0.0, -9.81, 0.0]);
    tick(&mut g, keys(&[Key::Enter]));
    assert_eq!(
        g.bug.ui.as_ref().map(|u| u.phase),
        Some(crate::app::bug::BugPhase::Report)
    );
    let text = g.bug.ui.as_ref().unwrap().text.clone();
    assert!(
        text.contains("mode: Playing\n"),
        "bug report after focus loss should still report mode: Playing:\n{text}"
    );

    // Switching to the browser for OPEN GITHUB ISSUE (focus_lost + app_paused)
    // and returning to dismiss the overlay resumes Playing.
    g.focus_lost(&[]);
    g.app_paused(&[]);
    assert_eq!(g.mode, Mode::Playing);
    g.focus_gained();
    tick(&mut g, keys(&[Key::Escape]));
    assert!(!g.bug_overlay_open());
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.live_play());
}

#[test]
fn protected_save_does_not_record_trial_best_or_claim_new_best() {
    for (label, unreadable) in [("future", false), ("unreadable", true)] {
        let mut g = game();
        if unreadable {
            g.save.unreadable = true;
        } else {
            g.save.from_the_future = true;
        }
        g.take_effects();

        let line = g.trial_result_line(100);
        assert_eq!(
            line, "",
            "{label} save must not report NEW BEST for an unrecorded trial"
        );
        assert_eq!(
            g.save.trial_best, 0,
            "{label} save must not mutate trial_best in memory"
        );
        let fx = g.take_effects();
        assert!(
            !fx.iter().any(is_settings),
            "{label} save must not emit Store::Settings from trial_result_line: {fx:?}"
        );
    }
}

#[test]
fn protected_save_does_not_record_challenge_or_custom_challenge_clears() {
    let layout = salt_line_sim::challenge::layout(salt_line_sim::challenge::get(0).unwrap());
    let digest = layout.digest();

    for (label, unreadable) in [("future", false), ("unreadable", true)] {
        let mut g = game();
        if unreadable {
            g.save.unreadable = true;
        } else {
            g.save.from_the_future = true;
        }
        g.start_challenge(0);
        g.play.run.as_mut().unwrap().shells = 2;
        g.take_effects();

        g.record_challenge_clear();
        assert_eq!(
            g.save.challenge_best(0),
            None,
            "{label} save must not mutate bundled challenge best"
        );
        g.flush_settings();
        let fx = g.take_effects();
        assert!(
            !fx.iter().any(is_settings),
            "{label} save must not schedule Store::Settings for bundled challenge: {fx:?}"
        );

        g.start_custom_challenge(layout.clone());
        g.play.run.as_mut().unwrap().shells = 2;
        g.take_effects();

        g.record_challenge_clear();
        assert_eq!(
            g.save.custom_challenge_best(digest),
            None,
            "{label} save must not mutate custom challenge best"
        );
        g.flush_settings();
        let fx = g.take_effects();
        assert!(
            !fx.iter().any(is_settings),
            "{label} save must not schedule Store::Settings for custom challenge: {fx:?}"
        );
    }
}
