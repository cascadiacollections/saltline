use super::*;
use crate::frame::TickClock;
use salt_line_sim::ballistics::Shot;

pub(crate) struct TrialState {
    pub(crate) seed: u64,
    pub(crate) simulation: salt_line_sim::trial::Trial,
    pub(crate) paused: bool,
    /// Frame time not yet stepped as sim ticks.
    clock: TickClock,
    pub(crate) commands: Vec<salt_line_sim::trial::FireCommand>,
    pub(crate) angle_ticks: i32,
    pub(crate) power_ticks: i32,
    /// Seconds left on the hit plate. Zero hides it. It does not block fire.
    pub(crate) hit_left: f64,
    /// Points named on the plate, 25 per drone caught in this flash.
    /// Zero while the plate is a miss word.
    pub(crate) hit_points: u32,
    /// The miss word, when the plate is a miss rather than a hit.
    pub(crate) miss_word: Option<&'static str>,
    /// The result line, set once when the round ends. Empty when there is
    /// no best to name.
    pub(crate) result_line: String,
}

impl TrialState {
    fn new(seed: u64) -> Self {
        Self {
            seed,
            simulation: salt_line_sim::trial::Trial::new(seed),
            paused: false,
            clock: TickClock::default(),
            commands: Vec::new(),
            angle_ticks: 900,
            power_ticks: 600,
            hit_left: 0.0,
            hit_points: 0,
            miss_word: None,
            result_line: String::new(),
        }
    }
}

impl Game {
    pub(crate) fn start_trial(&mut self, seed: u64) {
        self.trial = Some(TrialState::new(seed));
        self.mode = Mode::Trial;
        self.apply_buffer_size();
        self.fx.push(Effect::Redraw);
    }

    pub(super) fn handle_trial_input(&mut self, delta: f64) {
        let finished = self.trial.as_ref().is_some_and(|t| t.simulation.finished());
        let paused = self.trial.as_ref().is_some_and(|t| t.paused);
        if self.action_pressed(Action::Back) {
            if paused || finished {
                self.trial = None;
                self.mode = Mode::Title;
                self.apply_buffer_size();
            } else if let Some(trial) = self.trial.as_mut() {
                trial.paused = true;
            }
            return;
        }
        // Confirm is A, and so is Fire. Asking Confirm during a live round
        // swallowed the shot: the press resumed a round that was not paused
        // and never reached Fire. Confirm is only the resume / restart key
        // while the round is not being played.
        if paused || finished {
            if self.action_pressed(Action::Confirm) || self.pressed(Key::KpEnter) {
                if finished {
                    let seed = self.trial.as_ref().unwrap().seed;
                    self.start_trial(seed);
                } else if let Some(trial) = self.trial.as_mut() {
                    trial.paused = false;
                }
            }
            return;
        }
        let left = self.action_repeated(0, Action::Left, delta) as i32;
        let right = self.action_repeated(1, Action::Right, delta) as i32;
        let down = self.action_repeated(2, Action::Down, delta) as i32;
        let up = self.action_repeated(3, Action::Up, delta) as i32;
        let multiplier = if self.shift_held() { 10 } else { 1 };
        let trial = self.trial.as_mut().unwrap();
        trial.angle_ticks = (trial.angle_ticks + (right - left) * 10 * multiplier).clamp(0, 1800);
        trial.power_ticks = (trial.power_ticks + (up - down) * 10 * multiplier).clamp(0, 1000);
        if self.action_pressed(Action::Fire) {
            self.fire_trial();
        }
    }

    fn fire_trial(&mut self) {
        let trial = self.trial.as_mut().unwrap();
        let shot = Shot::new(trial.angle_ticks, trial.power_ticks);
        let tick = trial.simulation.tick();
        match trial.simulation.fire(shot) {
            salt_line_sim::trial::FireResult::Fired => {
                trial
                    .commands
                    .push(salt_line_sim::trial::FireCommand { tick, shot });
                self.play(Sound::Fire);
            }
            salt_line_sim::trial::FireResult::Reloading => self.note("RELOADING".into()),
            salt_line_sim::trial::FireResult::Empty => self.note("OUT OF SHELLS".into()),
            salt_line_sim::trial::FireResult::Finished => {}
        }
    }

    /// What the result screen says, and the best it keeps. A zero round
    /// does not become a best. Beating the mark writes the save.
    pub(super) fn trial_result_line(&mut self, score: u32) -> String {
        if self.save.from_the_future || self.save.unreadable {
            return String::new();
        }
        let best = self.save.trial_best;
        if score > best {
            self.save.trial_best = score;
            self.write_settings();
            if score == 0 {
                String::new()
            } else {
                "NEW BEST".to_string()
            }
        } else if best > 0 {
            format!("BEST {best}")
        } else {
            String::new()
        }
    }

    pub(super) fn step_trial(&mut self, delta: f64) {
        if self.bug_overlay_open() {
            return;
        }
        let Some(trial) = self.trial.as_mut() else {
            return;
        };
        if trial.hit_left > 0.0 && !trial.paused {
            trial.hit_left = (trial.hit_left - delta).max(0.0);
        }
        if trial.paused || trial.simulation.finished() {
            return;
        }
        trial.clock.add(delta);
        for _ in 0..240 {
            let can_step = self
                .trial
                .as_mut()
                .is_some_and(|trial| !trial.simulation.finished() && trial.clock.take());
            if !can_step {
                break;
            }
            let auto_fire = self.dev.auto
                && self
                    .trial
                    .as_ref()
                    .is_some_and(|trial| trial.simulation.tick().is_multiple_of(180));
            if auto_fire {
                self.fire_trial();
            }
            let (hits, finished, replay, miss) = {
                let trial = self.trial.as_mut().unwrap();
                trial.simulation.step();
                let events = trial.simulation.take_events();
                let hits = events
                    .iter()
                    .filter(|e| matches!(e, salt_line_sim::trial::Event::Hit { .. }))
                    .count();
                let finished = events.contains(&salt_line_sim::trial::Event::Finished);
                let miss = events.iter().rev().find_map(|e| match e {
                    salt_line_sim::trial::Event::Missed { read, .. } => Some(read.word()),
                    _ => None,
                });
                let replay = finished.then(|| {
                    salt_line_sim::trial::Replay {
                        rules_version: salt_line_sim::trial::RULES_VERSION,
                        seed: trial.seed,
                        commands: trial.commands.clone(),
                    }
                    .encode()
                    .ok()
                });
                (hits, finished, replay.flatten(), miss)
            };
            if hits > 0 {
                let trial = self.trial.as_mut().unwrap();
                if trial.hit_left <= 0.0 {
                    trial.hit_points = 0;
                }
                trial.hit_points += salt_line_sim::trial::HIT_POINTS * hits as u32;
                trial.miss_word = None;
                trial.hit_left = 0.45;
                self.play(Sound::Structure);
            } else if let Some(word) = miss {
                let trial = self.trial.as_mut().unwrap();
                trial.hit_points = 0;
                trial.miss_word = Some(word);
                trial.hit_left = 0.45;
            }
            if finished {
                let score = self
                    .trial
                    .as_ref()
                    .map(|t| t.simulation.score())
                    .unwrap_or(0);
                let line = self.trial_result_line(score);
                if let Some(trial) = self.trial.as_mut() {
                    trial.result_line = line;
                }
                if let Some(text) = replay {
                    self.fx.push(Effect::TrialReplay(text));
                    self.note("TRIAL COMPLETE".into());
                } else {
                    self.note("REPLAY COULD NOT BE SAVED".into());
                }
                break;
            }
        }
    }
}
