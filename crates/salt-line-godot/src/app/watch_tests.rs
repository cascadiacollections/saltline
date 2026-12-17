//! Watching a finished run or match again (`app/watch.rs`), stepped as the
//! node steps it: what is recorded and when, that a watch replays exactly
//! what was played and changes nothing the player keeps, its controls, and
//! the REPLAYS list.

use super::*;
use pretty_assertions::assert_eq;

use crate::app::versus::Stage;
use crate::app::watch::{
    CODE_COPIED, KEPT, KEPT_FOR_NOW, LIST_FULL, STARRED_FOR_NOW, STAR_OFF_FOR_NOW,
};
use crate::history::tests::{finished_gusted_run, finished_match, finished_run};
use crate::history::{Ground, Kind, Record};
use crate::input::{Event, Intents, Key, Wb};
use crate::match_log::SavedMatch;
use crate::opponent::Level;
use crate::versus::{self as rules, Side};
use salt_line_sim::replay::state_hash;

const FRAME: f64 = 1.0 / 60.0;
const WINDOW: (i32, i32) = (1280, 720);
const TODAY: u64 = 20_734;

fn idle() -> Intents {
    Intents {
        window: WINDOW,
        today: TODAY,
        ..Intents::default()
    }
}

fn keys(keys: &[Key]) -> Intents {
    Intents {
        events: keys.iter().map(|k| Event::key(*k)).collect(),
        keys_held: keys.to_vec(),
        ..idle()
    }
}

/// A key pressed for a frame and let go for one.
fn press(g: &mut Game, key: Key) -> Vec<Effect> {
    let mut fx = g.tick(FRAME, &keys(&[key]));
    fx.extend(g.tick(FRAME, &idle()));
    fx
}

fn game() -> Game {
    let mut g = Game::new(false, Save::default());
    g.fit_display(WINDOW, (0, 0));
    g.tick(FRAME, &idle());
    g.take_effects();
    g
}

/// Idle frames until `done`, or panic after `seconds`. Every effect.
fn until(g: &mut Game, seconds: f64, done: impl Fn(&Game) -> bool) -> Vec<Effect> {
    let mut fx = Vec::new();
    for _ in 0..(seconds / FRAME) as usize {
        if done(g) {
            return fx;
        }
        fx.extend(g.tick(FRAME, &idle()));
    }
    assert!(done(g), "not done after {seconds} s");
    fx
}

fn ended(g: &Game) -> bool {
    g.watch.as_ref().is_some_and(|w| w.ended)
}

/// A run kept on disk, played to its end by the sim's solver on `seed`
/// and finished in the game: on its result screen, recorded. Returns the
/// game, the run as it ended, and the effects of its end.
fn finished(seed: u64) -> (Game, RunState, Vec<Effect>) {
    let mut g = game();
    g.start_run(seed, false);
    g.tick(FRAME, &idle());
    g.take_effects();
    let run = finished_run(seed, g.display.buffer_w as usize, 5);
    g.play.run = Some(run.clone());
    g.finish_run();
    let fx = g.take_effects();
    assert_eq!(g.mode, Mode::GameOver);
    (g, run, fx)
}

fn history_writes(fx: &[Effect]) -> Vec<String> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::History(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// A won match against the AI, resumed onto its result plate as a kept
/// match: the plate's WATCH is on screen.
fn on_won_plate() -> (Game, SavedMatch, rules::Match) {
    let mut g = game();
    let (saved, duel) = finished_match(31, Some(Level::Easy));
    g.saved_match = Some(saved.clone());
    g.resume_match();
    g.tick(FRAME, &idle());
    g.take_effects();
    assert_eq!(g.mode, Mode::Versus);
    let vs = g.versus.live.as_ref().unwrap();
    assert_eq!(vs.stage, Stage::Result);
    assert!(matches!(vs.duel.phase, rules::Phase::MatchOver(_)));
    (g, saved, duel)
}

// ------------------------------------------------------------- recording

#[test]
fn a_finished_run_is_recorded_after_its_score() {
    let (g, run, fx) = finished(9);
    let score = fx
        .iter()
        .position(|e| matches!(e, Effect::Store(Store::Score { .. })))
        .unwrap();
    let write = fx
        .iter()
        .position(|e| matches!(e, Effect::History(_)))
        .expect("recorded");
    assert!(write > score, "the score goes first: {fx:?}");
    let text = &history_writes(&fx)[0];
    let read = crate::history::History::parse(text);
    assert_eq!(read.records.len(), 1);
    assert_eq!(read.records[0].day, TODAY);
    match &read.records[0].kind {
        Kind::Run(r) => {
            assert_eq!((r.seed, r.score), (9, run.score()));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(g.history.last_run.as_ref(), Some(&read.records[0]));
}

#[test]
fn a_run_its_log_cannot_rebuild_is_not_recorded_or_offered() {
    let mut g = game();
    g.start_run(9, false);
    g.jump_to(4);
    g.finish_run();
    let fx = g.take_effects();
    assert!(history_writes(&fx).is_empty());
    assert!(g.history.last_run.is_none());
    // So the result screen offers no WATCH, and W does nothing.
    press(&mut g, Key::W);
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::GameOver);
}

#[test]
fn a_won_match_is_recorded_as_its_plate_is_left_and_a_quit_one_is_not() {
    let (mut g, saved, duel) = on_won_plate();
    let fx = press(&mut g, Key::Enter);
    assert_eq!(g.mode, Mode::VersusSetup);
    let writes = history_writes(&fx);
    assert_eq!(writes.len(), 1);
    // Recorded where the match file is cleared.
    let clear = fx
        .iter()
        .position(|e| *e == Effect::MatchFile(MatchFile::Discard))
        .unwrap();
    let write = fx.iter().position(|e| matches!(e, Effect::History(_)));
    assert_eq!(write, Some(clear + 1));
    let read = crate::history::History::parse(&writes[0]);
    let want = Record::duel(TODAY, &saved, &duel, Ground::Generated).unwrap();
    assert_eq!(read.records, [want]);

    // A match quit before it is won: cleared, never recorded.
    press(&mut g, Key::Enter);
    assert_eq!(g.mode, Mode::Versus);
    press(&mut g, Key::Escape);
    let mut fx = press(&mut g, Key::R);
    fx.extend(press(&mut g, Key::R));
    assert_eq!(g.mode, Mode::Title);
    assert!(fx.contains(&Effect::MatchFile(MatchFile::Discard)));
    assert!(history_writes(&fx).is_empty());
    assert_eq!(g.history.file.records.len(), 1);
}

#[test]
fn a_finished_run_a_launch_scores_is_not_recorded() {
    // The app died on the run's last shot: launch scores it, and leaves
    // the history alone (DESIGN §9.1).
    let mut g = game();
    let run = finished_run(9, 320, 5);
    let line = crate::resume::Saved::of(&run, false).to_line();
    let fx = g.saved_run(SavedRun::Found(line));
    assert!(fx
        .iter()
        .any(|e| matches!(e, Effect::Store(Store::Score { .. }))));
    assert!(history_writes(&fx).is_empty());
    assert!(g.history.file.records.is_empty());
}

// ------------------------------------------------------------------ watch

#[test]
fn watching_a_run_replays_it_exactly_and_writes_nothing() {
    let (mut g, run, _) = finished(9);
    let before = g.play.run.as_ref().map(state_hash);
    let fx = press(&mut g, Key::W);
    assert!(g.watching());
    assert_eq!(g.mode, Mode::Playing);
    // From the start: the first screen, a full reserve, nothing logged.
    assert!(g.play.run.as_ref().unwrap().log.len() <= 1);
    let mut all = fx;
    all.extend(until(&mut g, 600.0, ended));
    assert!(!all.iter().any(Effect::touches_disk), "{all:?}");
    // Not muted: the shots are heard at the player's volume.
    assert!(all.contains(&Effect::Play(Sound::Fire)));
    assert!(!all.iter().any(|e| matches!(e, Effect::Volume(_))));
    // The same run, bit for bit, as it ended.
    let watched = g.play.run.as_ref().unwrap();
    assert_eq!(state_hash(watched), state_hash(&run));
    assert_eq!(watched.log, run.log);
    // Exit: back on the result screen, the run there untouched.
    let fx = press(&mut g, Key::Escape);
    assert!(!fx.iter().any(Effect::touches_disk));
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::GameOver);
    assert_eq!(g.play.run.as_ref().map(state_hash), before);
}

#[test]
fn watching_a_match_replays_it_and_goes_back_to_its_plate() {
    let (mut g, saved, duel) = on_won_plate();
    let plate_before = rules_hash(&g);
    press(&mut g, Key::W);
    assert!(g.watching());
    let vs = g.versus.live.as_ref().unwrap();
    assert_eq!(vs.duel.round, 0);
    assert_eq!(vs.stage, Stage::Handoff);
    assert_eq!(vs.ai, Some(Level::Easy), "YOU and AI on the plates");
    assert!(!vs.kept);
    let fx = until(&mut g, 900.0, ended);
    assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
    assert!(fx.contains(&Effect::Play(Sound::Win)));
    let vs = g.versus.live.as_ref().unwrap();
    assert_eq!(
        crate::match_log::state_hash(&vs.duel),
        crate::match_log::state_hash(&duel)
    );
    assert_eq!(vs.log, saved.log);
    // Back, on the very plate it was started from: WATCH again, REMATCH.
    press(&mut g, Key::Escape);
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::Versus);
    assert_eq!(rules_hash(&g), plate_before);
    assert!(g.versus.live.as_ref().unwrap().kept);
}

/// A watch keeps the width the run or match was played at, letterboxed on
/// a wider window, however the window changes (DESIGN §9.2); the result
/// screen it goes back to follows the window again.
#[test]
fn a_watch_keeps_its_width_on_a_wider_window_and_the_result_screen_follows_it() {
    let wide = |i: Intents| Intents {
        window: (1600, 720),
        ..i
    };
    let (mut g, run, _) = finished(9);
    press(&mut g, Key::W);
    assert!(g.watching());
    while !ended(&g) {
        g.tick(FRAME, &wide(idle()));
        assert_eq!(g.mode, Mode::Playing);
        assert_eq!(g.display.buffer_w as usize, run.width, "the run's width");
        assert!(g.play.run.as_ref().unwrap().log.len() <= run.log.len());
    }
    g.tick(FRAME, &wide(keys(&[Key::Escape])));
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::GameOver);
    g.tick(FRAME, &wide(idle()));
    assert_eq!(
        g.display.buffer_w, 400,
        "the result screen follows the window"
    );

    let (mut g, _, duel) = on_won_plate();
    press(&mut g, Key::W);
    assert!(g.watching());
    while !ended(&g) {
        g.tick(FRAME, &wide(idle()));
        assert_eq!(g.mode, Mode::Versus);
        assert_eq!(
            g.display.buffer_w as usize,
            duel.width(),
            "the match's width"
        );
    }
}

fn rules_hash(g: &Game) -> u64 {
    crate::match_log::state_hash(&g.versus.live.as_ref().unwrap().duel)
}

#[test]
fn a_watch_set_over_a_suspended_run_leaves_it_and_continue_alone() {
    // A run quit to the title, kept for CONTINUE, then another watched
    // from the list: everything kept is as it was.
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::Enter);
    assert_eq!(g.mode, Mode::Title);
    g.start_run(5, false);
    g.tick(FRAME, &idle());
    g.play.angle_ticks = 1400;
    g.play.power_ticks = 0;
    press(&mut g, Key::Space);
    until(&mut g, 10.0, |g| g.play.anim.is_none());
    press(&mut g, Key::Escape);
    press(&mut g, Key::R);
    assert!(g.run_file.resumable.is_some());
    let kept = (
        g.run_file.resumable.clone(),
        g.play.run.as_ref().map(state_hash),
        g.save.serialize(),
        g.display.buffer_w,
    );
    g.take_effects();
    press(&mut g, Key::W);
    assert_eq!(g.mode, Mode::Replays);
    let mut fx = press(&mut g, Key::Enter);
    assert!(g.watching());
    fx.extend(until(&mut g, 600.0, ended));
    fx.extend(press(&mut g, Key::Escape));
    assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
    assert_eq!(g.mode, Mode::Replays);
    assert_eq!(
        kept,
        (
            g.run_file.resumable.clone(),
            g.play.run.as_ref().map(state_hash),
            g.save.serialize(),
            g.display.buffer_w,
        )
    );
}

/// Seconds of play a watch of `g`'s last run takes to end at `speed`
/// (an index into `SPEEDS`).
fn seconds_to_end(speed: usize) -> f64 {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    for _ in 0..speed {
        press(&mut g, Key::Up);
    }
    assert_eq!(
        g.watch.as_ref().unwrap().rate(),
        super::watch::SPEEDS[speed]
    );
    let mut frames = 0;
    while !ended(&g) {
        g.tick(FRAME, &idle());
        frames += 1;
        assert!(frames < 60 * 900, "never ended");
    }
    frames as f64 * FRAME
}

/// A replay pasted into the shareware edition may be a full game's run
/// past the shareware cap. Watching it plays every screen as the full game
/// does: the cap ends a run being played, not one being watched. It used
/// to treat each clear past the cap as the run's end, which a watch
/// ignores, and so skipped the next screen's buffer fit and draft sound.
#[test]
fn shareware_watches_a_full_games_run_past_the_cap_as_the_full_game_does() {
    let watch = |tier: crate::tier::Tier| {
        let mut g = game();
        g.start_run(4, false);
        g.tick(FRAME, &idle());
        g.take_effects();
        let run = finished_run(4, g.display.buffer_w as usize, 60);
        assert!(run.screens_cleared > crate::tier::SHAREWARE_SCREENS + 1);
        g.play.run = Some(run.clone());
        g.finish_run();
        g.take_effects();
        g.tier = tier;
        let mut fx = press(&mut g, Key::W);
        assert!(g.watching());
        // At 4x.
        press(&mut g, Key::Up);
        press(&mut g, Key::Up);
        let mut frames = 0;
        while !ended(&g) {
            fx.extend(g.tick(FRAME, &idle()));
            frames += 1;
            assert!(frames < 60 * 1800, "never ended");
        }
        assert_eq!(state_hash(g.play.run.as_ref().unwrap()), state_hash(&run));
        fx.iter()
            .filter(|e| **e == Effect::Play(Sound::Draft))
            .count()
    };
    let full = watch(crate::tier::Tier::Full);
    assert!(full > crate::tier::SHAREWARE_SCREENS as usize, "{full}");
    assert_eq!(watch(crate::tier::Tier::Shareware), full);
}

#[test]
fn the_speeds_play_it_two_and_four_times_as_fast() {
    let one = seconds_to_end(0);
    let two = seconds_to_end(1);
    let four = seconds_to_end(2);
    // Each stage of each shot ends on a whole frame, at any speed: within
    // that much.
    assert!((1.85..2.15).contains(&(one / two)), "{one} {two}");
    assert!((3.5..4.5).contains(&(one / four)), "{one} {four}");
    // And it wraps back to 1x.
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    for _ in 0..3 {
        press(&mut g, Key::Up);
    }
    assert_eq!(g.watch.as_ref().unwrap().rate(), 1);
}

#[test]
fn pause_holds_everything_and_lets_the_screen_sleep() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    until(&mut g, 30.0, |g| g.play.anim.is_some());
    assert!(g.screen_awake_wanted(), "watched: the screen is held");
    press(&mut g, Key::Enter);
    assert!(g.watch.as_ref().unwrap().paused);
    assert!(!g.screen_awake_wanted());
    let t = g.play.anim.as_ref().unwrap().t;
    let cursor = g.watch.as_ref().unwrap().cursor;
    for _ in 0..300 {
        g.tick(FRAME, &idle());
    }
    assert_eq!(g.play.anim.as_ref().unwrap().t, t);
    assert_eq!(g.watch.as_ref().unwrap().cursor, cursor);
    press(&mut g, Key::Space);
    assert!(!g.watch.as_ref().unwrap().paused);
    assert!(g.screen_awake_wanted());
}

#[test]
fn focus_lost_pauses_a_watch_instead_of_the_run() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    g.focus_lost(&[]);
    assert!(g.watching());
    assert_eq!(g.mode, Mode::Playing, "not the run's pause plate");
    assert!(g.watch.as_ref().unwrap().paused);
    g.focus_gained();
}

#[test]
fn next_shot_fires_the_next_shot_at_once_and_silently() {
    let (mut g, run, _) = finished(9);
    press(&mut g, Key::W);
    let shots = |g: &Game| g.watch.as_ref().unwrap().fired;
    assert_eq!(shots(&g), 0);
    let fx = press(&mut g, Key::Right);
    assert_eq!(shots(&g), 1);
    assert!(g.play.anim.is_some(), "the shot skipped to is shown flying");
    assert!(!fx.iter().any(|e| matches!(e, Effect::Play(Sound::Fire))));
    press(&mut g, Key::Right);
    assert_eq!(shots(&g), 2);
    // Skipping all the way still ends on the run as it was played.
    let total = run.log.iter().filter(|e| e.angle_ticks >= 0).count();
    for _ in 0..total + 2 {
        press(&mut g, Key::Right);
    }
    until(&mut g, 30.0, ended);
    assert_eq!(state_hash(g.play.run.as_ref().unwrap()), state_hash(&run));
}

#[test]
fn next_round_moves_on_to_the_next_screen_or_round() {
    let (mut g, run, _) = finished(9);
    assert!(run.screens_cleared >= 1, "the test run clears a screen");
    press(&mut g, Key::W);
    press(&mut g, Key::Down);
    let r = g.play.run.as_ref().unwrap();
    assert_eq!(r.screen_index, 1);
    assert!(g.play.anim.is_none() && g.play.clear_hold <= 0.0);

    let (mut g, _, duel) = on_won_plate();
    assert!(duel.round >= 1);
    press(&mut g, Key::W);
    press(&mut g, Key::Down);
    let vs = g.versus.live.as_ref().unwrap();
    assert_eq!((vs.duel.round, vs.stage), (1, Stage::Handoff));
    // Past the last round: the end, the match won as it was.
    for _ in 0..4 {
        press(&mut g, Key::Down);
    }
    until(&mut g, 60.0, ended);
    let vs = g.versus.live.as_ref().unwrap();
    assert_eq!(vs.duel.phase, duel.phase);
}

#[test]
fn again_plays_it_from_the_start() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    for _ in 0..200 {
        press(&mut g, Key::Right);
        if ended(&g) {
            break;
        }
    }
    until(&mut g, 30.0, ended);
    press(&mut g, Key::Enter);
    let w = g.watch.as_ref().unwrap();
    assert!(!w.ended && w.cursor == 0 && w.fired == 0);
    assert!(g.play.run.as_ref().unwrap().log.is_empty());
}

#[test]
fn a_replay_that_does_not_match_is_never_shown() {
    let (mut g, _, _) = finished(9);
    if let Some(Record {
        kind: Kind::Run(r), ..
    }) = g.history.last_run.as_mut()
    {
        r.score.0 += 1;
    }
    press(&mut g, Key::W);
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::GameOver);
    assert_eq!(g.status, crate::history::Refused::Mismatch.note());
}

// ------------------------------------------------------------------- list

#[test]
fn the_list_shows_newest_first_and_watches_the_chosen_row() {
    let (mut g, _, _) = finished(9);
    let (mut other, _, _) = finished(11);
    let newer = other.history.last_run.take().unwrap();
    g.history.file.push(Record {
        day: TODAY + 1,
        ..newer
    });
    press(&mut g, Key::Enter);
    press(&mut g, Key::W);
    assert_eq!(g.mode, Mode::Replays);
    assert_eq!(g.history.focus, 0);
    press(&mut g, Key::Down);
    assert_eq!(g.history.focus, 1);
    press(&mut g, Key::Down);
    assert_eq!(g.history.focus, 1, "stops at the last row");
    press(&mut g, Key::Up);
    press(&mut g, Key::Enter);
    assert!(g.watching());
    assert_eq!(g.play.run.as_ref().unwrap().run_seed, 11, "newest first");
    press(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::Replays);
    press(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::Title);
}

#[test]
fn an_older_versions_row_is_listed_but_says_why_it_cannot_be_watched() {
    let mut g = game();
    let line = format!(
        "history 1\nrun 1 20000 {} 42 320 0 3 0 41 v9 @0 Q7 900:600\n",
        salt_line_sim::SIM_EPOCH - 1
    );
    g.set_history(Some(&line));
    press(&mut g, Key::W);
    assert_eq!(g.history.file.records.len(), 1);
    let fx = press(&mut g, Key::Enter);
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::Replays);
    assert_eq!(
        g.status,
        crate::history::Refused::OlderVersion.note(),
        "said, not shown"
    );
    assert!(!fx.iter().any(Effect::touches_disk));
}

#[test]
fn a_touchscreen_watches_by_tapping_a_row_and_drives_the_bar() {
    let mut g = Game::new(true, Save::default());
    g.fit_display(WINDOW, (0, 0));
    let (_, run, _) = finished(9);
    g.history.file.push(Record::run(TODAY, &run, false));
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Watch);
    assert_eq!(g.mode, Mode::Replays);
    tap(&mut g, Action::Wb(Wb::Row(0)));
    assert!(g.watching());
    // The bar: pause, speed, next shot (a step, still paused), exit.
    tap(&mut g, Action::Wb(Wb::Pause));
    assert!(g.watch.as_ref().unwrap().paused);
    let fired = g.watch.as_ref().unwrap().fired;
    tap(&mut g, Action::Wb(Wb::Speed));
    assert_eq!(g.watch.as_ref().unwrap().rate(), 2);
    tap(&mut g, Action::Wb(Wb::NextShot));
    assert_eq!(g.watch.as_ref().unwrap().fired, fired + 1);
    assert!(g.watch.as_ref().unwrap().paused);
    tap(&mut g, Action::Wb(Wb::Exit));
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::Replays);
}

fn touch_frame(g: &mut Game, events: Vec<Event>) -> Vec<Effect> {
    let fx = g.tick(FRAME, &Intents { events, ..idle() });
    let mut canvas = crate::raster::Canvas::new(g.display.buffer_w, g.display.buffer_h);
    let mut buttons = Vec::new();
    crate::render::frame(
        g,
        &crate::render::Art::default(),
        &mut canvas,
        &mut buttons,
        &mut crate::render::Cache::default(),
    );
    g.set_buttons(&buttons);
    fx
}

/// A finger tapping `action`'s button, held as a phone's tap is. Every
/// effect.
fn tap(g: &mut Game, action: Action) -> Vec<Effect> {
    let b = g
        .input
        .buttons
        .iter()
        .find(|b| b.action == action)
        .unwrap_or_else(|| panic!("no {action:?} button on screen"));
    let (x, y) = (
        b.rect.x as f32 + b.rect.w as f32 / 2.0,
        b.rect.y as f32 + b.rect.h as f32 / 2.0,
    );
    let mut fx = touch_frame(g, vec![Event::FingerDown { index: 0, x, y }]);
    for _ in 0..7 {
        fx.extend(touch_frame(g, Vec::new()));
    }
    fx.extend(touch_frame(g, vec![Event::FingerUp { index: 0 }]));
    for _ in 0..20 {
        fx.extend(touch_frame(g, Vec::new()));
    }
    fx
}

#[test]
fn the_won_plates_watch_needs_the_match_won() {
    // A round's plate has no WATCH: W does nothing there.
    let (saved, _) = finished_match(31, None);
    let mut g = game();
    let mut first_round = saved.clone();
    let cut = first_round
        .log
        .iter()
        .position(|e| *e == crate::match_log::Entry::NextRound)
        .unwrap();
    first_round.log.truncate(cut);
    g.saved_match = Some(first_round);
    g.resume_match();
    g.tick(FRAME, &idle());
    assert_eq!(g.versus.live.as_ref().unwrap().stage, Stage::Result);
    press(&mut g, Key::W);
    assert!(!g.watching());
    let _ = Side::Left;
}

#[test]
fn a_watch_is_shown_not_played_and_idles_when_paused_or_done() {
    let (mut g, _, _) = finished(9);
    // A run in play is active play: GameMode on desktop, the full rate.
    let mut playing = game();
    playing.start_run(3, false);
    assert!(playing.active_play() && !playing.idle());

    press(&mut g, Key::W);
    assert!(g.watching());
    // Playing: the full frame rate, but never GameMode.
    assert!(!g.active_play());
    assert!(!g.idle());
    press(&mut g, Key::Enter);
    assert!(g.watch.as_ref().unwrap().paused);
    assert!(g.idle(), "paused: the idle frame rate");
    assert!(!g.active_play());
    press(&mut g, Key::Enter);
    for _ in 0..200 {
        press(&mut g, Key::Right);
        if ended(&g) {
            break;
        }
    }
    until(&mut g, 30.0, ended);
    assert!(g.idle(), "at its end: the idle frame rate");
    assert!(!g.active_play());
}

#[test]
fn mute_and_the_overlay_work_while_watching_and_mute_is_saved_after() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    let mut fx = press(&mut g, Key::M);
    assert!(g.save.muted);
    assert!(fx
        .iter()
        .any(|e| matches!(e, Effect::Volume(v) if *v <= -80.0)));
    fx.extend(press(&mut g, Key::F1));
    assert!(g.debug);
    // Still watching, and nothing written while it plays.
    for _ in 0..120 {
        fx.extend(g.tick(FRAME, &idle()));
    }
    assert!(g.watching());
    assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
    // Once the watch is over, the setting goes to disk as any does.
    assert!(g.settings.dirty(), "kept pending through the watch");
    let mut fx = press(&mut g, Key::Escape);
    fx.extend(until(&mut g, 3.0, |g| !g.settings.dirty()));
    assert!(
        fx.contains(&Effect::Store(Store::Settings)),
        "the mute was written after the watch"
    );
}

#[test]
fn recording_the_same_match_twice_keeps_one() {
    let (mut g, saved, duel) = on_won_plate();
    let record = Record::duel(TODAY, &saved, &duel, Ground::Generated).unwrap();
    g.history.file.push(record);
    // Leaving the plate would record it again: it is already listed.
    let fx = press(&mut g, Key::Enter);
    assert!(history_writes(&fx).is_empty());
    assert_eq!(g.history.file.records.len(), 1);
}

#[test]
fn a_mute_during_a_watch_survives_the_app_being_paused() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    press(&mut g, Key::M);
    assert!(g.watching() && g.save.muted);
    // A phone may kill the app once it is paused, watch or no watch.
    let fx = g.app_paused(&[]);
    assert!(
        fx.contains(&Effect::Store(Store::Settings)),
        "the mute was written as the app paused: {fx:?}"
    );
    assert!(!g.settings.dirty());
}

// ------------------------------------------------------------------ stars

/// A game on the REPLAYS list with runs of seeds 9, 11 and 13 recorded
/// (13 the newest), with keys.
fn listed_three() -> Game {
    let (mut g, _, _) = finished(9);
    for (seed, day) in [(11, TODAY + 1), (13, TODAY + 2)] {
        let (mut other, _, _) = finished(seed);
        let r = other.history.last_run.take().unwrap();
        g.history.file.push(Record { day, ..r });
    }
    press(&mut g, Key::Enter);
    press(&mut g, Key::W);
    assert_eq!(g.mode, Mode::Replays);
    g.take_effects();
    g
}

fn listed_seeds(g: &Game) -> Vec<u64> {
    g.history
        .file
        .listed()
        .map(|r| match &r.kind {
            Kind::Run(r) => r.seed,
            Kind::Duel(_) => 0,
        })
        .collect()
}

#[test]
fn the_star_key_stars_the_chosen_row_and_writes_the_file() {
    let mut g = listed_three();
    assert_eq!(listed_seeds(&g), [13, 11, 9]);
    press(&mut g, Key::Down);
    press(&mut g, Key::Down);
    let fx = press(&mut g, Key::S);
    // Starred, written at once, and listed first with the focus on it.
    let writes = history_writes(&fx);
    assert_eq!(writes.len(), 1);
    let read = crate::history::History::parse(&writes[0]);
    assert_eq!(read.stars(), 1);
    assert_eq!(listed_seeds(&g), [9, 13, 11]);
    assert_eq!(g.history.focus, 0, "the chosen row followed it");
    assert_eq!(g.status, "STARRED - THIS ONE STAYS");
    // Enter watches the starred one.
    press(&mut g, Key::Enter);
    assert_eq!(g.play.run.as_ref().unwrap().run_seed, 9);
    press(&mut g, Key::Escape);
    // S again takes the star off: it counts as just added, so it stays at
    // the top, the first of the rest, and the chosen row with it.
    let fx = press(&mut g, Key::S);
    assert_eq!(history_writes(&fx).len(), 1);
    assert_eq!(g.history.file.stars(), 0);
    assert_eq!(listed_seeds(&g), [9, 13, 11]);
    assert_eq!(g.history.focus, 0);
    assert_eq!(g.status, "STAR TAKEN OFF");
}

#[test]
fn a_sixth_star_is_refused_plainly() {
    let mut g = listed_three();
    for seed in 20..20 + crate::history::MAX_STARS as u64 {
        let (mut other, _, _) = finished(seed);
        let r = other.history.last_run.take().unwrap();
        g.history.file.push(r.clone());
        g.history.file.set_star(&r, true).unwrap();
    }
    g.history.focus = g.history.file.records.len() - 1;
    let fx = press(&mut g, Key::S);
    assert!(history_writes(&fx).is_empty());
    assert_eq!(g.status, "5 STARS - TAKE ONE OFF FIRST");
    assert_eq!(g.history.file.stars(), crate::history::MAX_STARS);
}

#[test]
fn a_touchscreen_stars_by_the_rows_own_star_and_watches_by_the_row() {
    let mut g = Game::new(true, Save::default());
    g.fit_display(WINDOW, (0, 0));
    for (seed, day) in [(9, TODAY), (11, TODAY + 1)] {
        let (mut other, _, _) = finished(seed);
        let r = other.history.last_run.take().unwrap();
        g.history.file.push(Record { day, ..r });
    }
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Watch);
    assert_eq!(g.mode, Mode::Replays);
    // The second row's star: starred and written, not watched.
    let fx = tap(&mut g, Action::Wb(Wb::RowStar(1)));
    assert!(!g.watching());
    assert_eq!(history_writes(&fx).len(), 1);
    assert!(g.history.file.listed().next().unwrap().starred);
    // The star button stands apart from its row.
    let rect = |a: Wb| {
        g.input
            .buttons
            .iter()
            .find(|b| b.action == Action::Wb(a))
            .unwrap()
            .rect
    };
    let (row, star) = (rect(Wb::Row(0)), rect(Wb::RowStar(0)));
    assert!(star.x - (row.x + row.w) >= 12, "{row:?} {star:?}");
    assert!(star.w >= 22 && star.h >= 13);
    // A tap on the row still watches it: the starred one, now on top.
    tap(&mut g, Action::Wb(Wb::Row(0)));
    assert!(g.watching());
    assert_eq!(g.play.run.as_ref().unwrap().run_seed, 9);
}

/// `g`, watching, played on to its end.
fn to_the_end(g: &mut Game) {
    for _ in 0..400 {
        press(g, Key::Right);
        if ended(g) {
            break;
        }
    }
    until(g, 60.0, ended);
}

#[test]
fn star_at_a_replays_end_is_written_once_the_watch_is_over() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    // Not before its end: S does nothing mid-replay.
    press(&mut g, Key::S);
    assert_eq!(g.history.file.stars(), 0);
    to_the_end(&mut g);
    let mut fx = press(&mut g, Key::S);
    let starred = g.history.last_run.clone().unwrap();
    assert!(g.history.file.is_starred(&starred), "set in memory");
    for _ in 0..60 {
        fx.extend(g.tick(FRAME, &idle()));
    }
    assert!(g.watching());
    assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
    assert!(g.history.unsaved);
    // EXIT: written now.
    let fx = press(&mut g, Key::Escape);
    let writes = history_writes(&fx);
    assert_eq!(writes.len(), 1, "{fx:?}");
    assert!(crate::history::History::parse(&writes[0]).is_starred(&starred));
    assert!(!g.history.unsaved);
    assert_eq!(g.mode, Mode::GameOver);
}

#[test]
fn star_at_a_replays_end_survives_the_app_being_paused() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    to_the_end(&mut g);
    press(&mut g, Key::S);
    // Starred, then unstarred and starred again: one write, of the last.
    press(&mut g, Key::S);
    press(&mut g, Key::S);
    let fx = g.app_paused(&[]);
    let writes = history_writes(&fx);
    assert_eq!(writes.len(), 1, "{fx:?}");
    let read = crate::history::History::parse(&writes[0]);
    assert_eq!(read.stars(), 1);
    assert!(!g.history.unsaved);
    // Still watching; leaving writes nothing more.
    assert!(g.watching());
    g.focus_gained();
    let fx = press(&mut g, Key::Escape);
    assert!(history_writes(&fx).is_empty());
    // And on a close the same.
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    to_the_end(&mut g);
    press(&mut g, Key::S);
    let fx = g.closing(&[]);
    assert_eq!(history_writes(&fx).len(), 1);
}

#[test]
fn star_at_the_end_of_a_won_match_replay_keeps_it() {
    let (mut g, saved, duel) = on_won_plate();
    assert!(g.history.file.records.is_empty(), "not recorded until left");
    press(&mut g, Key::W);
    for _ in 0..8 {
        press(&mut g, Key::Down);
    }
    until(&mut g, 60.0, ended);
    press(&mut g, Key::S);
    let fx = press(&mut g, Key::Escape);
    assert_eq!(history_writes(&fx).len(), 1);
    let want = Record::duel(TODAY, &saved, &duel, Ground::Generated).unwrap();
    assert!(g.history.file.is_starred(&want));
    // Leaving the plate records it as ever: already there, still starred.
    let fx = press(&mut g, Key::Enter);
    assert!(history_writes(&fx).is_empty());
    assert_eq!(g.history.file.records.len(), 1);
    assert!(g.history.file.is_starred(&want));
}

#[test]
fn a_starred_run_outlasts_more_than_twenty_newer_ones() {
    let (mut g, _, _) = finished(9);
    let first = g.history.last_run.clone().unwrap();
    press(&mut g, Key::Enter);
    press(&mut g, Key::W);
    press(&mut g, Key::S);
    let mut text = String::new();
    // Twenty-five newer runs finished in the game.
    for seed in 100..125 {
        g.start_run(seed, false);
        g.tick(FRAME, &idle());
        g.play.run = Some(finished_run(seed, g.display.buffer_w as usize, 1));
        g.finish_run();
        text = history_writes(&g.take_effects()).pop().expect("recorded");
    }
    let read = crate::history::History::parse(&text);
    assert!(read.is_starred(&first));
    assert_eq!(read.records.len(), crate::history::MAX_RUNS + 1);
    assert_eq!(read.listed().next().unwrap().same_game(&first), true);
}

#[test]
fn the_list_opens_on_the_game_just_played_not_a_favourite() {
    let mut g = listed_three();
    // Seed 9, the oldest, starred: listed first.
    let nine = g.history.file.listed().nth(2).unwrap().clone();
    g.history.file.set_star(&nine, true).unwrap();
    press(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::Title);
    press(&mut g, Key::W);
    assert_eq!(listed_seeds(&g), [9, 13, 11]);
    assert_eq!(g.history.focus, 1, "the newest not starred: 13");
    press(&mut g, Key::Enter);
    assert_eq!(g.play.run.as_ref().unwrap().run_seed, 13);
    // All starred: the top row.
    press(&mut g, Key::Escape);
    press(&mut g, Key::Escape);
    for r in g.history.file.records.clone() {
        g.history.file.set_star(&r, true).unwrap();
    }
    press(&mut g, Key::W);
    assert_eq!(g.history.focus, 0);
}

#[test]
fn a_tap_on_a_rows_star_keeps_the_page() {
    let mut g = Game::new(true, Save::default());
    g.fit_display(WINDOW, (0, 0));
    // Eight runs: two pages of six on a phone.
    let (_, run, _) = finished(9);
    for day in 1..=8 {
        let mut r = Record::run(day, &run, false);
        if let Kind::Run(k) = &mut r.kind {
            k.seed = day;
        }
        g.history.file.push(r);
    }
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Watch);
    tap(&mut g, Action::Wb(Wb::PageNext));
    let rows = g.replay_rows();
    assert_eq!(g.history.focus / rows, 1, "on the second page");
    // Star the second page's first row: it moves to page one, the page
    // under the finger does not.
    let fx = tap(&mut g, Action::Wb(Wb::RowStar(0)));
    assert_eq!(history_writes(&fx).len(), 1);
    assert_eq!(g.history.file.stars(), 1);
    assert_eq!(g.history.focus / rows, 1, "still the second page");
    assert!(g.history.file.listed().next().unwrap().starred);
}

#[test]
fn a_star_in_a_newer_builds_file_says_it_lasts_this_session() {
    let mut g = game();
    let line = run_line(9);
    g.set_history(Some(&format!("history 9\n{line}")));
    assert!(g.history.file.from_the_future);
    press(&mut g, Key::W);
    let fx = press(&mut g, Key::S);
    assert!(history_writes(&fx).is_empty());
    assert_eq!(g.history.file.stars(), 1);
    assert_eq!(g.status, "STARRED UNTIL THE GAME CLOSES");
}

#[test]
fn a_star_in_an_unreadable_history_says_it_lasts_this_session() {
    // The history file was there at launch and could not be read: nothing
    // is written over it. A run finished this session is listed in memory,
    // and its star cannot reach the disk.
    let mut g = game();
    g.mark_history_unreadable();
    g.status.clear();
    let line = run_line(9);
    g.set_history(Some(&format!("history {}\n{line}", crate::history::FORMAT)));
    g.history.file.unreadable = true; // set_history rebuilt the file
    assert!(!g.history.file.records.is_empty());
    press(&mut g, Key::W);
    let fx = press(&mut g, Key::S);
    assert!(history_writes(&fx).is_empty(), "nothing is written");
    assert_eq!(g.history.file.stars(), 1);
    assert_eq!(g.status, "STARRED UNTIL THE GAME CLOSES");
}

/// STAR at a replay's end over a file never written (unreadable, or a
/// newer build's) says on the bar that the star lasts this session.
#[test]
fn star_at_a_replays_end_in_a_read_only_history_says_it_lasts_this_session() {
    for unreadable in [true, false] {
        let (mut g, _, _) = finished(9);
        if unreadable {
            g.history.file.unreadable = true;
        } else {
            g.history.file.from_the_future = true;
        }
        press(&mut g, Key::W);
        to_the_end(&mut g);
        let fx = press(&mut g, Key::S);
        let run = g.history.last_run.clone().unwrap();
        assert!(g.history.file.is_starred(&run), "set in memory");
        assert_eq!(g.watch.as_ref().unwrap().notice, Some(STARRED_FOR_NOW));
        press(&mut g, Key::S);
        assert_eq!(g.watch.as_ref().unwrap().notice, Some(STAR_OFF_FOR_NOW));
        let mut fx = [fx, press(&mut g, Key::Escape)].concat();
        fx.extend(g.tick(FRAME, &idle()));
        assert!(history_writes(&fx).is_empty(), "nothing is written");
    }
    // A written file says nothing extra: STARRED is on the bar.
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    to_the_end(&mut g);
    press(&mut g, Key::S);
    assert_eq!(g.watch.as_ref().unwrap().notice, None);
}

/// The line of a run on `seed`, finished and recorded.
fn run_line(seed: u64) -> String {
    let (g, _, _) = finished(seed);
    g.history.last_run.unwrap().to_line()
}

#[test]
fn star_at_the_end_says_why_a_run_too_long_to_keep_cannot_be_starred() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    to_the_end(&mut g);
    // As if its line were too long to keep: never listed.
    g.history.file.records.clear();
    if let Some(w) = g.watch.as_mut() {
        if let Kind::Run(r) = &mut w.record.kind {
            while r.log.len() <= crate::history::MAX_LINE_CHARS {
                r.log.push_str(" 1:100:100");
            }
        }
    }
    press(&mut g, Key::S);
    assert_eq!(
        g.watch.as_ref().unwrap().star_refused,
        Some(crate::history::StarError::NotKept)
    );
    assert!(!g.history.unsaved);
    let fx = press(&mut g, Key::Escape);
    assert!(history_writes(&fx).is_empty());
}

#[test]
fn a_match_not_kept_on_disk_offers_no_watch_and_so_no_star() {
    // A dev `--layout` match: on screen, never kept, never recorded.
    let (mut g, saved, _) = on_won_plate();
    g.versus.live.as_mut().unwrap().kept = false;
    let _ = saved;
    press(&mut g, Key::W);
    assert!(!g.watching());
    g.watch_live_match();
    assert!(!g.watching());
    assert!(g.history.file.records.is_empty());
}

// ------------------------------------------------------------- codes

fn clipboard(fx: &[Effect]) -> Vec<String> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::Clipboard(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The code of a finished run on `seed`, as another player's game copies
/// it, and that record.
fn friends_code(seed: u64) -> (String, Record) {
    let (g, _, _) = finished(seed);
    let record = g.history.last_run.unwrap();
    (record.to_code().unwrap(), record)
}

/// PASTE CODE as the node does it: the list asks for the clipboard, and
/// its text comes back through `pasted`.
fn paste(g: &mut Game, text: &str) -> Vec<Effect> {
    let mut fx = press(g, Key::P);
    assert!(fx.contains(&Effect::ReadClipboard), "{fx:?}");
    fx.extend(g.pasted(text));
    fx
}

#[test]
fn copy_code_on_the_list_puts_the_chosen_rows_code_on_the_clipboard() {
    let (mut g, _, _) = finished(9);
    let record = g.history.last_run.clone().unwrap();
    press(&mut g, Key::Enter);
    press(&mut g, Key::W);
    let fx = press(&mut g, Key::C);
    let copied = clipboard(&fx);
    assert_eq!(copied.len(), 1);
    assert_eq!(Record::from_code(&copied[0]), Ok(record));
    assert_eq!(g.status, CODE_COPIED);
    assert!(!fx.iter().any(Effect::touches_disk));
}

#[test]
fn an_older_versions_row_has_no_code_to_copy() {
    let mut g = game();
    g.set_history(Some(&format!(
        "history 1\nrun 1 20000 {} 42 320 0 3 0 41 v9 @0 Q7 900:600\n",
        salt_line_sim::SIM_EPOCH - 1
    )));
    press(&mut g, Key::W);
    let fx = press(&mut g, Key::C);
    assert!(clipboard(&fx).is_empty());
    assert_eq!(g.status, "MADE BY AN OLDER VERSION - CANNOT SHARE");
}

#[test]
fn a_pasted_code_is_watched_at_once_and_kept_only_when_asked() {
    let (code, record) = friends_code(9);
    let mut g = game();
    press(&mut g, Key::W);
    assert_eq!(g.mode, Mode::Replays);
    let fx = paste(&mut g, &code);
    assert!(g.watching());
    assert!(g.watch.as_ref().unwrap().pasted);
    assert!(!fx.iter().any(Effect::touches_disk));
    assert!(!g.watched_kept());
    // Left without KEEP: nothing is added.
    let fx = press(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::Replays);
    assert!(history_writes(&fx).is_empty());
    assert!(g.history.file.records.is_empty());

    // KEEP: in memory now, written once the watch is over.
    paste(&mut g, &code);
    let fx = press(&mut g, Key::K);
    assert!(g.watched_kept());
    assert!(
        history_writes(&fx).is_empty(),
        "nothing written while watching"
    );
    assert_eq!(g.watch.as_ref().unwrap().notice, Some(KEPT));
    let fx = until(&mut g, 600.0, ended);
    assert!(!fx.iter().any(Effect::touches_disk));
    let fx = press(&mut g, Key::Escape);
    let writes = history_writes(&fx);
    assert_eq!(writes.len(), 1);
    let file = crate::history::History::parse(&writes[0]);
    assert_eq!(file.records, vec![record.clone()], "unstarred, as finished");

    // Pasted again: already listed, KEPT from the start, never twice.
    paste(&mut g, &code);
    assert!(g.watched_kept());
    let mut fx = press(&mut g, Key::K);
    fx.extend(press(&mut g, Key::Escape));
    assert!(history_writes(&fx).is_empty());
    assert_eq!(g.history.file.records.len(), 1);
}

#[test]
fn a_kept_paste_is_written_if_the_app_is_paused_mid_watch() {
    let (code, record) = friends_code(9);
    let mut g = game();
    press(&mut g, Key::W);
    paste(&mut g, &code);
    press(&mut g, Key::K);
    let fx = g.app_paused(&[]);
    let writes = history_writes(&fx);
    assert_eq!(writes.len(), 1);
    assert_eq!(
        crate::history::History::parse(&writes[0]).records,
        vec![record]
    );
}

/// A pasted replay shows one "keep" at a time: STAR is not offered (nor
/// taken) until KEEP has put it in the list.
#[test]
fn a_pasted_replay_is_starred_only_once_kept() {
    let (code, _) = friends_code(9);
    let mut g = game();
    press(&mut g, Key::W);
    paste(&mut g, &code);
    to_the_end(&mut g);
    press(&mut g, Key::S);
    assert!(!g.watched_kept(), "STAR before KEEP does nothing");
    assert_eq!(g.history.file.stars(), 0);
    press(&mut g, Key::K);
    press(&mut g, Key::S);
    assert!(g.watched_kept());
    let fx = press(&mut g, Key::Escape);
    let writes = history_writes(&fx);
    assert_eq!(writes.len(), 1);
    assert_eq!(crate::history::History::parse(&writes[0]).stars(), 1);
}

/// Back on the list after KEEP or STAR, the chosen row is the replay just
/// watched, wherever it now sits.
#[test]
fn the_list_comes_back_on_the_replay_just_kept_or_starred() {
    let (code, kept) = friends_code(9);
    let mut g = game();
    // Three older runs listed; the chosen row the last of them.
    for seed in [11, 12, 13] {
        let (other, _, _) = finished(seed);
        g.history.file.push(other.history.last_run.unwrap());
    }
    press(&mut g, Key::W);
    press(&mut g, Key::Down);
    press(&mut g, Key::Down);
    assert_eq!(g.history.focus, 2);
    paste(&mut g, &code);
    press(&mut g, Key::K);
    press(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::Replays);
    let at = g.history.file.listed().position(|r| r.same_game(&kept));
    assert_eq!(at, Some(0), "the newest");
    assert_eq!(g.history.focus, 0);
    // Starred from the end of a watch of the last row: it moves to the top.
    press(&mut g, Key::Down);
    press(&mut g, Key::Down);
    press(&mut g, Key::Down);
    let last = g.history.file.listed().nth(3).unwrap().clone();
    press(&mut g, Key::Enter);
    to_the_end(&mut g);
    press(&mut g, Key::S);
    press(&mut g, Key::Escape);
    assert_eq!(
        g.history.file.listed().next().unwrap().same_game(&last),
        true
    );
    assert_eq!(g.history.focus, 0);
    // A pasted replay left unkept: the list's own row, clamped.
    g.history.focus = 3;
    paste(&mut g, &friends_code(21).0);
    press(&mut g, Key::Escape);
    assert_eq!(g.history.focus, 3);
}

/// KEEP when every other replay is starred and the file is past its
/// limit: the one kept is trimmed straight back out, and the bar says the
/// list is full, not that it is too long.
#[test]
fn keep_in_a_full_list_says_so() {
    let (code, _) = friends_code(9);
    let mut g = game();
    // Five starred runs that fill the file past its limit: longer than a
    // line may be read back, so only a hand could have made them, which is
    // the only way the trim reaches a record just kept.
    let (base, _, _) = finished(11);
    let base = base.history.last_run.unwrap();
    let pad = crate::history::MAX_FILE_CHARS / 5;
    for seed in 0..5u64 {
        let mut r = base.clone();
        if let Kind::Run(k) = &mut r.kind {
            k.seed = 100 + seed;
            k.epoch = salt_line_sim::SIM_EPOCH - 1;
            k.log = format!("v9 {}", "9".repeat(pad));
        }
        let mut r = Record::new(r.day, r.kind);
        r.starred = true;
        g.history.file.records.push(r);
    }
    press(&mut g, Key::W);
    paste(&mut g, &code);
    press(&mut g, Key::K);
    assert!(!g.watched_kept());
    assert_eq!(g.watch.as_ref().unwrap().notice, Some(LIST_FULL));
}

/// KEEP over a history file that could not be read lists the replay for
/// this session only, and says so.
#[test]
fn keep_in_an_unreadable_history_says_it_lasts_this_session() {
    let (code, _) = friends_code(9);
    let mut g = game();
    g.mark_history_unreadable();
    press(&mut g, Key::W);
    paste(&mut g, &code);
    let fx = press(&mut g, Key::K);
    assert!(history_writes(&fx).is_empty(), "nothing is written");
    assert_eq!(g.watch.as_ref().unwrap().notice, Some(KEPT_FOR_NOW));
}

#[test]
fn copy_code_at_a_replays_end_copies_it() {
    let (mut g, _, _) = finished(9);
    let record = g.history.last_run.clone().unwrap();
    press(&mut g, Key::W);
    // Not before the end: C is not on the bar.
    assert!(clipboard(&press(&mut g, Key::C)).is_empty());
    to_the_end(&mut g);
    let fx = press(&mut g, Key::C);
    let copied = clipboard(&fx);
    assert_eq!(copied.len(), 1);
    assert_eq!(Record::from_code(&copied[0]), Ok(record));
    assert_eq!(g.watch.as_ref().unwrap().notice, Some(CODE_COPIED));
    assert!(!fx.iter().any(Effect::touches_disk));
}

/// Whatever is on the clipboard, PASTE CODE says what it is in words a
/// child can read out, and starts nothing it cannot show.
#[test]
fn a_paste_that_is_not_a_replay_says_why() {
    let (code, _) = friends_code(9);
    let mut cut = code.clone();
    cut.pop();
    let map = crate::custom::fork_duel(3, 0).to_code().unwrap();
    let cases = [
        ("", crate::history::code::ReadError::NotACode.note()),
        ("hello", crate::history::code::ReadError::NotACode.note()),
        (
            map.as_str(),
            crate::history::code::ReadError::MapCode.note(),
        ),
        (
            cut.as_str(),
            crate::history::code::ReadError::Damaged.note(),
        ),
    ];
    for (text, note) in cases {
        let mut g = game();
        press(&mut g, Key::W);
        let fx = paste(&mut g, text);
        assert!(!g.watching(), "{text}");
        assert_eq!(g.status, note);
        assert!(!fx.iter().any(Effect::touches_disk));
    }
    // A code in a chat message: words round it, wrapped, a zero-width
    // space and a byte order mark in it.
    let (a, b) = code.split_at(code.len() / 2);
    let message = format!("\u{FEFF}watch this one!\n{a}\u{200B}\n{b}\nso good");
    let mut g = game();
    press(&mut g, Key::W);
    paste(&mut g, &message);
    assert!(g.watching(), "{}", g.status);
    // A paste that arrives anywhere but the list starts nothing.
    let mut g = game();
    g.pasted(&code);
    assert!(!g.watching());
}

#[test]
fn a_touchscreen_copies_a_row_and_pastes_from_its_corner() {
    let mut g = Game::new(true, Save::default());
    g.fit_display(WINDOW, (0, 0));
    let (_, run, _) = finished(9);
    let record = Record::run(TODAY, &run, false);
    g.history.file.push(record.clone());
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Watch);
    let fx = tap(&mut g, Action::Wb(Wb::RowCopy(0)));
    let copied = clipboard(&fx);
    assert_eq!(copied.len(), 1);
    assert!(!g.watching(), "a tap on COPY does not watch the row");
    let fx = tap(&mut g, Action::Wb(Wb::Paste));
    assert!(fx.contains(&Effect::ReadClipboard));
    g.pasted(&copied[0]);
    assert!(g.watching());
    // Already listed: KEEP says KEPT and writes nothing.
    touch_frame(&mut g, Vec::new());
    let fx = tap(&mut g, Action::Wb(Wb::Keep));
    assert!(history_writes(&fx).is_empty());
    tap(&mut g, Action::Wb(Wb::Exit));
    assert_eq!(g.mode, Mode::Replays);
}

#[test]
fn a_pasted_match_on_a_map_plays_through_to_its_recorded_end() {
    let layout = crate::custom::fork_duel(12, 0);
    let (saved, duel) =
        crate::history::tests::finished_match_on(12, Some(Level::Hard), Some(&layout));
    let record = Record::duel(
        TODAY,
        &saved,
        &duel,
        Ground::Map(layout.name.as_str().to_string()),
    )
    .unwrap();
    let mut g = game();
    press(&mut g, Key::W);
    paste(&mut g, &record.to_code().unwrap());
    assert!(g.watching());
    assert_eq!(g.mode, Mode::Versus);
    until(&mut g, 900.0, ended);
    let vs = g.versus.live.as_ref().unwrap();
    assert_eq!(
        crate::match_log::state_hash(&vs.duel),
        crate::match_log::state_hash(&duel)
    );
    press(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::Replays);
}

/// A paused watch is a still picture, a shell in the air or not.
#[test]
fn a_paused_watch_with_a_shell_in_the_air_is_still() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    let mut n = 0;
    while g.play.anim.is_none() && n < 5000 {
        g.tick(1.0 / 60.0, &idle());
        n += 1;
    }
    assert!(g.play.anim.is_some());
    press(&mut g, Key::Enter);
    assert!(g.watch.as_ref().unwrap().paused);
    let t = g.play.anim.as_ref().unwrap().t;
    for _ in 0..60 {
        g.tick(0.1, &idle());
    }
    assert_eq!(g.play.anim.as_ref().unwrap().t, t);
    assert_eq!(g.status_time, 0.0);
    assert!(!g.busy(), "a paused watch still draws every frame");
}

// ------------------------------------------------------- play this seed

/// A game whose list holds `run` alone (finished on `day`, the daily or
/// not), watched from the list to its end.
fn watched_to_the_end(run: &RunState, day: u64, daily: bool) -> Game {
    let mut g = game();
    g.history.file.push(Record::run(day, run, daily));
    press(&mut g, Key::W);
    assert_eq!(g.mode, Mode::Replays);
    press(&mut g, Key::Enter);
    assert!(g.watching());
    to_the_end(&mut g);
    g
}

fn run_file_writes(fx: &[Effect]) -> usize {
    fx.iter()
        .filter(|e| matches!(e, Effect::RunFile(RunFile::Write(_))))
        .count()
}

/// The fresh world PLAY THIS SEED should start: `seed` at `width` under
/// `bias`, nothing fired.
fn fresh(seed: u64, width: usize, bias: i8) -> u64 {
    state_hash(&RunState::with_wind_bias(seed, width, bias))
}

/// PLAY THIS SEED (N, pad RB) at a run replay's end ends the watch and
/// starts a new run on the world just watched: its seed at its own width,
/// letterboxed on a narrower device, kept on disk for CONTINUE from the
/// first frame. Not before the end.
#[test]
fn play_this_seed_starts_a_new_run_on_the_world_just_watched() {
    let run = finished_run(9, 400, 5);
    let mut g = game();
    assert_eq!(g.display.buffer_w, 320, "a device narrower than the run");
    g.history.file.push(Record::run(TODAY - 1, &run, false));
    press(&mut g, Key::W);
    press(&mut g, Key::Enter);
    let fx = press(&mut g, Key::N);
    assert!(g.watching(), "not before the end");
    assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
    to_the_end(&mut g);

    let fx = press(&mut g, Key::N);
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::Playing);
    let now = g.play.run.as_ref().unwrap();
    assert_eq!((now.run_seed, now.width, now.log.len()), (9, 400, 0));
    assert_eq!(state_hash(now), fresh(9, 400, 0));
    assert!(!g.play.daily);
    assert_eq!(g.display.buffer_w, 400, "the run's width");
    assert!(g.display.kept_width, "letterboxed, as CONTINUE is");
    assert_eq!(run_file_writes(&fx), 1, "kept for CONTINUE: {fx:?}");
    assert!(g.run_file.run_persist);
    // A shot later it is an ordinary run: quit to the title keeps it.
    g.tick(FRAME, &idle());
    press(&mut g, Key::Escape);
    press(&mut g, Key::R);
    assert_eq!(g.mode, Mode::Title);
    let kept = g.run_file.resumable.as_ref().unwrap();
    assert_eq!((kept.seed, kept.width), (9, 400));
}

/// Over a run kept for CONTINUE the first press only asks (in the title's
/// words) and writes nothing; the second replaces the kept run. Asking is
/// forgotten by AGAIN and by leaving the watch.
#[test]
fn play_this_seed_over_a_kept_run_asks_first() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::Enter);
    assert_eq!(g.mode, Mode::Title);
    g.start_run(5, false);
    g.tick(FRAME, &idle());
    g.play.angle_ticks = 1400;
    g.play.power_ticks = 0;
    press(&mut g, Key::Space);
    until(&mut g, 10.0, |g| g.play.anim.is_none());
    press(&mut g, Key::Escape);
    press(&mut g, Key::R);
    assert_eq!(g.run_file.resumable.as_ref().map(|r| r.seed), Some(5));
    g.take_effects();

    let watch = |g: &mut Game| {
        press(g, Key::W);
        assert_eq!(g.mode, Mode::Replays);
        press(g, Key::Enter);
        assert!(g.watching());
        to_the_end(g);
    };
    watch(&mut g);
    let fx = press(&mut g, Key::N);
    assert!(g.watching(), "asks first");
    assert!(g.watch.as_ref().unwrap().play_armed);
    assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
    assert_eq!(g.run_file.resumable.as_ref().map(|r| r.seed), Some(5));
    // AGAIN forgets it, and so does leaving.
    press(&mut g, Key::Enter);
    assert!(!g.watch.as_ref().unwrap().play_armed);
    to_the_end(&mut g);
    press(&mut g, Key::N);
    assert!(g.watch.as_ref().unwrap().play_armed);
    press(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::Replays);
    press(&mut g, Key::Escape);
    assert_eq!(g.mode, Mode::Title);
    assert_eq!(g.run_file.resumable.as_ref().map(|r| r.seed), Some(5));
    watch(&mut g);
    press(&mut g, Key::N);
    assert!(g.watching(), "asks again after leaving");

    let fx = press(&mut g, Key::N);
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(g.play.run.as_ref().unwrap().run_seed, 9);
    assert!(g.run_file.resumable.is_none(), "the kept run is replaced");
    assert_eq!(run_file_writes(&fx), 1, "{fx:?}");
}

/// Today's daily played again is the daily; an older day's is played as a
/// seed with that day's gust kept, so its screens are the ones watched
/// (today's gust would be another world).
#[test]
fn play_this_seed_keeps_the_gust_and_names_only_todays_daily() {
    use salt_line_sim::run::{daily_seed, daily_wind_bias};
    let (seed, bias) = (daily_seed(TODAY), daily_wind_bias(TODAY));
    let run = finished_gusted_run(seed, 320, 5, bias);
    let mut g = watched_to_the_end(&run, TODAY, true);
    press(&mut g, Key::N);
    let now = g.play.run.as_ref().unwrap();
    assert_eq!((now.run_seed, now.wind_bias), (seed, bias));
    assert!(g.play.daily, "today's daily");

    let old = (TODAY - 3..TODAY)
        .find(|&d| daily_wind_bias(d) != bias)
        .unwrap();
    let (seed, bias) = (daily_seed(old), daily_wind_bias(old));
    let run = finished_gusted_run(seed, 320, 5, bias);
    let mut g = watched_to_the_end(&run, old, true);
    press(&mut g, Key::N);
    let now = g.play.run.as_ref().unwrap();
    assert_eq!(state_hash(now), fresh(seed, 320, bias), "that day's gust");
    assert!(!g.play.daily, "another day's daily is a seed now");
    assert!(!g.display.kept_width);
    // Its own result's SAME SEED AGAIN is that world again, gust and all.
    g.play.run = Some(finished_gusted_run(seed, 320, 5, bias));
    g.finish_run();
    assert_eq!(g.mode, Mode::GameOver);
    press(&mut g, Key::R);
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(
        state_hash(g.play.run.as_ref().unwrap()),
        fresh(seed, 320, bias)
    );
    assert!(!g.play.daily);
}

/// SAME SEED AGAIN on a run's own result plays its gust. Today's daily is
/// still the daily; one finished after midnight is yesterday's world, no
/// longer the daily, and keeps yesterday's gust (it took today's).
#[test]
fn same_seed_again_keeps_the_runs_gust() {
    use salt_line_sim::run::{daily_seed, daily_wind_bias};
    let mut g = game();
    g.start_run(daily_seed(TODAY), true);
    g.tick(FRAME, &idle());
    let bias = daily_wind_bias(TODAY);
    g.play.run = Some(finished_gusted_run(daily_seed(TODAY), 320, 5, bias));
    g.finish_run();
    press(&mut g, Key::R);
    assert!(g.play.daily);
    assert_eq!(g.play.run.as_ref().unwrap().wind_bias, bias);

    let yesterday = (TODAY - 3..TODAY)
        .rev()
        .find(|&d| daily_wind_bias(d) != bias)
        .unwrap();
    let (seed, old) = (daily_seed(yesterday), daily_wind_bias(yesterday));
    g.play.run = Some(finished_gusted_run(seed, 320, 5, old));
    g.play.last_seed = seed;
    g.play.daily = true;
    g.finish_run();
    assert_eq!(g.mode, Mode::GameOver);
    press(&mut g, Key::R);
    assert_eq!(
        state_hash(g.play.run.as_ref().unwrap()),
        fresh(seed, 320, old)
    );
    assert!(!g.play.daily, "not today's daily");
}

/// A cup is not recorded, and its result has no WATCH: W there does not
/// play the last endless run instead.
#[test]
fn a_cups_result_watches_nothing() {
    let (mut g, _, _) = finished(9);
    assert!(g.history.last_run.is_some());
    g.play.cup = true;
    press(&mut g, Key::W);
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::GameOver);
}

/// A friend's pasted code, not kept: PLAY THIS SEED starts its world (its
/// width and gust) and the replay is still not added to the list.
#[test]
fn play_this_seed_on_a_pasted_code_keeps_nothing_of_the_replay() {
    let run = finished_gusted_run(11, 400, 5, 1);
    let code = Record::run(TODAY - 5, &run, false).to_code().unwrap();
    let mut g = game();
    press(&mut g, Key::W);
    let mut fx = paste(&mut g, &code);
    assert!(g.watching());
    assert!(g.watch.as_ref().unwrap().pasted);
    to_the_end(&mut g);
    fx.extend(press(&mut g, Key::N));
    assert_eq!(g.mode, Mode::Playing);
    assert_eq!(state_hash(g.play.run.as_ref().unwrap()), fresh(11, 400, 1));
    assert!(history_writes(&fx).is_empty(), "{fx:?}");
    assert!(g.history.file.records.is_empty());
}

/// From WATCH on a run's own result: the new run starts fresh, and the run
/// just finished is recorded once.
#[test]
fn play_this_seed_from_a_runs_result_starts_fresh() {
    let (mut g, run, _) = finished(9);
    assert_eq!(g.history.file.records.len(), 1);
    press(&mut g, Key::W);
    to_the_end(&mut g);
    let fx = press(&mut g, Key::N);
    assert_eq!(g.mode, Mode::Playing);
    let now = g.play.run.as_ref().unwrap();
    assert_eq!(state_hash(now), fresh(9, run.width, 0));
    assert!(g.play.anim.is_none() && g.play.clear_hold == 0.0);
    assert!(history_writes(&fx).is_empty(), "{fx:?}");
    assert_eq!(g.history.file.records.len(), 1);
}

/// The controller's button for it is RB, and another control in between
/// (STAR) means it asks again.
#[test]
fn rb_plays_the_seed_and_another_control_asks_again() {
    let (mut g, _, _) = finished(9);
    g.run_file.resumable = Some(crate::resume::Saved::of(&RunState::new(1, 320), false));
    press(&mut g, Key::W);
    to_the_end(&mut g);
    let rb = |g: &mut Game| {
        let held = Intents {
            pads: vec![crate::input::Pad::RightShoulder],
            pads_held: vec![crate::input::Pad::RightShoulder],
            ..idle()
        };
        g.tick(FRAME, &held);
        g.tick(FRAME, &idle());
    };
    rb(&mut g);
    assert!(g.watch.as_ref().unwrap().play_armed);
    press(&mut g, Key::S);
    assert!(!g.watch.as_ref().unwrap().play_armed, "STAR forgets it");
    rb(&mut g);
    assert!(g.watching());
    rb(&mut g);
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::Playing);
    assert!(g.run_file.resumable.is_none());
}

/// A star set at the end is written as PLAY THIS SEED leaves the watch,
/// as it is by EXIT.
#[test]
fn a_star_set_at_the_end_is_written_when_play_this_seed_leaves() {
    let mut g = watched_to_the_end(&finished_run(9, 320, 5), TODAY, false);
    press(&mut g, Key::S);
    assert!(g.history.unsaved);
    let fx = press(&mut g, Key::N);
    assert_eq!(g.mode, Mode::Playing);
    let writes = history_writes(&fx);
    assert_eq!(writes.len(), 1, "{fx:?}");
    assert_eq!(crate::history::History::parse(&writes[0]).stars(), 1);
    assert!(!g.history.unsaved);
}

/// A match's end has no seed to play: N does nothing there.
#[test]
fn a_match_replay_has_no_seed_to_play() {
    let (mut g, _, _) = on_won_plate();
    press(&mut g, Key::W);
    to_the_end(&mut g);
    assert!(g.watched_seed().is_none());
    let fx = press(&mut g, Key::N);
    assert!(g.watching());
    assert_eq!(g.mode, Mode::Versus);
    assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
}

/// On a phone, the button under the result: the tap that starts the run
/// fires nothing in it.
#[test]
fn a_touchscreen_plays_the_seed_by_its_button_and_the_tap_fires_nothing() {
    let mut g = Game::new(true, Save::default());
    g.fit_display(WINDOW, (0, 0));
    g.history
        .file
        .push(Record::run(TODAY, &finished_run(9, 320, 5), false));
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Watch);
    tap(&mut g, Action::Wb(Wb::Row(0)));
    assert!(g.watching());
    to_the_end(&mut g);
    // Played on by keys; the finger is back.
    g.input.touch_active = true;
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Wb(Wb::Play));
    assert!(!g.watching());
    assert_eq!(g.mode, Mode::Playing);
    let now = g.play.run.as_ref().unwrap();
    assert_eq!((now.run_seed, now.log.len()), (9, 0));
    assert!(g.play.anim.is_none());

    // Over a kept run: the first tap asks, the second plays.
    let mut g = Game::new(true, Save::default());
    g.fit_display(WINDOW, (0, 0));
    g.history
        .file
        .push(Record::run(TODAY, &finished_run(9, 320, 5), false));
    g.run_file.resumable = Some(crate::resume::Saved::of(&RunState::new(1, 320), false));
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Watch);
    tap(&mut g, Action::Wb(Wb::Row(0)));
    to_the_end(&mut g);
    g.input.touch_active = true;
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Wb(Wb::Play));
    assert!(g.watching(), "asks first");
    assert!(g.watch.as_ref().unwrap().play_armed);
    tap(&mut g, Action::Wb(Wb::Play));
    assert!(!g.watching());
    assert_eq!(g.play.run.as_ref().unwrap().log.len(), 0);
    assert!(g.run_file.resumable.is_none());
}

// ------------------------------------------------------------ QR CODE

/// The QR symbol is up over the replay's end.
fn qr_up(g: &Game) -> bool {
    g.watch.as_ref().is_some_and(|w| w.qr.is_some())
}

/// QR CODE at a replay's end (`Q`): the code COPY CODE copies, as a
/// symbol, with nothing written or copied. Not before the end. While it is
/// up nothing else is read, and Back, Confirm or `Q` again only puts the
/// bar back: the replay's end is still there, not left and not played again.
#[test]
fn qr_code_at_a_replays_end_shows_its_code_and_back_only_closes_it() {
    // Read as a key, like K: no `bind` line can take it first.
    assert_eq!(Key::from_token("Q"), None);
    let (mut g, _, _) = finished(9);
    let record = g.history.last_run.clone().unwrap();
    press(&mut g, Key::W);
    press(&mut g, Key::Q);
    assert!(!qr_up(&g), "not before the end");
    to_the_end(&mut g);
    let fx = press(&mut g, Key::Q);
    assert!(qr_up(&g));
    assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
    assert!(clipboard(&fx).is_empty());
    let code = record.to_code().unwrap();
    assert_eq!(
        g.watch.as_ref().unwrap().qr,
        crate::qr::Qr::encode(&code),
        "the symbol is the code COPY CODE copies"
    );
    // Up, it swallows STAR and PLAY THIS SEED.
    press(&mut g, Key::S);
    press(&mut g, Key::N);
    assert!(g.watching() && qr_up(&g));
    assert_eq!(g.history.file.stars(), 0);
    for close in [Key::Escape, Key::Enter, Key::Q] {
        if !qr_up(&g) {
            press(&mut g, Key::Q);
        }
        assert!(qr_up(&g));
        let fx = press(&mut g, close);
        assert!(!qr_up(&g), "{close:?}");
        assert!(g.watching() && ended(&g), "{close:?} stays on the end");
        assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
    }
}

/// QR CODE is another control: PLAY THIS SEED asking again is forgotten,
/// as COPY CODE forgets it.
#[test]
fn qr_code_forgets_play_this_seed_asking_again() {
    let (mut g, _, _) = finished(9);
    g.run_file.resumable = Some(crate::resume::Saved::of(&RunState::new(1, 320), false));
    press(&mut g, Key::W);
    to_the_end(&mut g);
    press(&mut g, Key::N);
    assert!(g.watch.as_ref().unwrap().play_armed);
    press(&mut g, Key::Q);
    assert!(!g.watch.as_ref().unwrap().play_armed);
    press(&mut g, Key::Q);
    press(&mut g, Key::N);
    assert!(g.watching(), "asks again");
}

/// A pasted replay offers it too, kept or not, and a match's end as a
/// run's: whatever COPY CODE would copy.
#[test]
fn a_pasted_replay_and_a_match_offer_qr_code() {
    let (code, _) = friends_code(9);
    let mut g = game();
    press(&mut g, Key::W);
    paste(&mut g, &code);
    to_the_end(&mut g);
    press(&mut g, Key::Q);
    assert_eq!(g.watch.as_ref().unwrap().qr, crate::qr::Qr::encode(&code));

    let (mut g, _, _) = on_won_plate();
    press(&mut g, Key::W);
    to_the_end(&mut g);
    press(&mut g, Key::Q);
    let record = g.watch.as_ref().unwrap().record.clone();
    let shown = g.watch.as_ref().unwrap().qr.clone();
    assert_eq!(shown, crate::qr::Qr::encode(&record.to_code().unwrap()));
}

/// On a phone: QR CODE on the bar, the whole screen the one button while
/// it is up, and a tap anywhere puts the bar back, firing nothing.
#[test]
fn a_touchscreen_shows_the_qr_code_and_a_tap_closes_it() {
    let mut g = Game::new(true, Save::default());
    g.fit_display(WINDOW, (0, 0));
    g.history
        .file
        .push(Record::run(TODAY, &finished_run(9, 320, 5), false));
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Watch);
    tap(&mut g, Action::Wb(Wb::Row(0)));
    to_the_end(&mut g);
    g.input.touch_active = true;
    touch_frame(&mut g, Vec::new());
    tap(&mut g, Action::Wb(Wb::Qr));
    assert!(qr_up(&g));
    let actions: Vec<Action> = g.input.buttons.iter().map(|b| b.action).collect();
    assert_eq!(actions, [Action::Wb(Wb::QrClose)]);
    let all = g.input.buttons[0].rect;
    assert_eq!(
        (all.x, all.y, all.w, all.h),
        (0, 0, g.display.buffer_w, g.display.buffer_h)
    );
    let fx = tap(&mut g, Action::Wb(Wb::QrClose));
    assert!(!qr_up(&g));
    assert!(g.watching() && ended(&g));
    assert!(!fx.iter().any(Effect::touches_disk), "{fx:?}");
    let actions: Vec<Action> = g.input.buttons.iter().map(|b| b.action).collect();
    assert!(actions.contains(&Action::Wb(Wb::Qr)), "{actions:?}");
}

/// Up, it holds the screen on, even once the app is back from the
/// background, where a watch pauses itself; the end without it lets the
/// screen go as a paused watch does.
#[test]
fn the_qr_code_holds_the_screen_on_after_the_background() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    to_the_end(&mut g);
    press(&mut g, Key::Q);
    g.auto_pause();
    assert!(g.watch.as_ref().unwrap().paused);
    assert!(g.screen_awake_wanted());
    press(&mut g, Key::Q);
    assert!(!qr_up(&g));
    g.auto_pause();
    assert!(!g.screen_awake_wanted());
}

/// A code too long for one pixel a module on this screen is not drawn:
/// the bar says so, and COPY CODE still copies it.
#[test]
fn a_code_too_long_for_the_screen_says_so() {
    let (mut g, _, _) = finished(9);
    press(&mut g, Key::W);
    to_the_end(&mut g);
    // A screen too short for even this run's symbol.
    g.display.buffer_h = crate::qr::TOP + crate::qr::BOTTOM + 40;
    press(&mut g, Key::Q);
    assert!(!qr_up(&g));
    assert_eq!(
        g.watch.as_ref().unwrap().notice,
        Some(crate::app::QR_TOO_LONG)
    );
    let fx = press(&mut g, Key::C);
    assert_eq!(clipboard(&fx).len(), 1);
}
