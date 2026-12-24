//! A run in play: starting one, firing, replaying the shot, clearing the
//! screen and scoring the end. The rules are the sim's; this is the pacing.
//!
//! # Resolve first, show afterwards
//!
//! `fire` hands the shot to the sim, which resolves it completely at once:
//! craters dug, structures toppled, the screen cleared or the run over.
//! What follows is presentation. [`Anim`] keeps the recorded paths and a
//! copy of the screen from before the shot, `step` walks the paths at the
//! frame's pace, and the renderer shows the old screen until the shell lands.
//! Frame rate, pausing, or an app killed mid-flight cannot change a result,
//! and the run's shot log is complete the moment the trigger is pulled: the
//! log is the run (event sourcing), so `persist_run` can write it on the
//! same frame and a resumed run replays to the same state (DESIGN §9.6).
//!
//! # Timeline of one shot
//!
//! ```text
//!  fire ─► anim.t runs to `longest` ─► shells down: impact and collapse sounds
//!        ─► `settled` passes TOPPLE_TIME + 0.12 s ─► anim ends
//!        ─► cleared?  clear_hold = CLEAR_HOLD, the grade and its shells are
//!                     said, the camera pans, then next screen. A supply
//!                     screen walked on the way gets a plate; the gun is
//!                     already live
//!           over?     finish_run: run file discarded, score stored, GameOver
//! ```

use super::*;

impl Game {
    /// A new run on `seed`, generated for the device's width, with the aim
    /// reset and the run file taken over (`begin_persisting`): the next
    /// frame writes it, replacing any saved run.
    pub(crate) fn start_run(&mut self, seed: u64, daily: bool) {
        let bias = if daily {
            salt_line_sim::run::daily_wind_bias(self.today)
        } else {
            0
        };
        // A new run is generated for the device, whatever a resumed one used.
        self.start_world(seed, daily, None, bias);
    }

    /// [`start_run`](Self::start_run) for a world already played: `seed` at
    /// `width` (the device's for `None`, letterboxed when it is another)
    /// with a gust of `bias`, so the screens are the ones that run met
    /// (DESIGN §9.2): a replay's PLAY THIS SEED, and SAME SEED AGAIN (its gust,
    /// at the window's width).
    pub(crate) fn start_world(&mut self, seed: u64, daily: bool, width: Option<usize>, bias: i8) {
        self.set_run_width(width);
        // The world is as wide as the buffer, so the run is generated for it.
        let width = self.display.buffer_w as usize;
        let state = RunState::with_wind_bias(seed, width, bias);
        self.play.angle_ticks = 900;
        self.play.power_ticks = 600;
        self.play.anim = None;
        self.play.last_arc.clear();
        self.new_preview();
        self.play.clear_hold = 0.0;
        self.play.supply_cheer = 0.0;
        self.play.supply_shells = 0;
        self.play.miss = None;
        self.play.cup = false;
        self.play.endless_result = None;
        self.play.sky_time = 0.0;
        self.play.cam_x = 0;
        self.play.cam_target = 0.0;
        self.play.daily = daily;
        self.play.low_shell_warned = false;
        self.play.last_seed = seed;
        self.retire_last_crash();
        self.play.challenge = None;
        self.play.custom_challenge = None;
        self.play.hint_arc.clear();
        self.play.run = Some(state);
        self.mode = Mode::Playing;
        self.apply_buffer_size();
        self.begin_persisting();
        if bias != 0 {
            let sign = if bias > 0 {
                format!("+{bias}")
            } else {
                bias.to_string()
            };
            self.note(format!("WIND {sign}   SEED {}", format_seed(seed)));
        } else {
            self.note(format!("SEED {}", format_seed(seed)));
        }
    }

    /// Four screens of `seed`, then a grade. The run kept for CONTINUE is
    /// left where it was: a cup is not written over it and is not resumed.
    pub(crate) fn start_cup(&mut self, seed: u64) {
        let saved = self.run_file.resumable.take();
        let saved_len = self.run_file.run_saved_len;
        self.start_run(seed, false);
        self.run_file.resumable = saved;
        self.run_file.run_saved_len = saved_len;
        self.run_file.run_persist = false;
        self.play.cup = true;
        self.play.cup_new_best = false;
        self.note("CUP  4 SCREENS".into());
    }

    /// Start the bundled one-gun course without touching the saved run.
    pub(crate) fn start_challenge(&mut self, index: usize) {
        if self.tier.is_shareware() {
            self.note(crate::tier::FULL_GAME_ONLY.into());
            return;
        }
        let Some(challenge) = salt_line_sim::challenge::get(index) else {
            self.note("NO MORE CHALLENGES".into());
            return;
        };
        let layout = salt_line_sim::challenge::layout(challenge);
        self.set_run_width(Some(layout.width()));
        let run = RunState::from_challenge(&challenge, &layout);
        self.play.challenge = Some(index);
        self.play.custom_challenge = None;
        self.play.cup = false;
        self.play.hint_arc = salt_line_sim::challenge::hint_path(challenge);
        self.play.angle_ticks = 900;
        self.play.power_ticks = 600;
        self.play.anim = None;
        self.play.last_arc.clear();
        self.play.clear_hold = 0.0;
        self.play.supply_cheer = 0.0;
        self.play.supply_shells = 0;
        self.play.miss = None;
        self.play.sky_time = 0.0;
        self.play.cam_x = 0;
        self.play.cam_target = 0.0;
        self.play.daily = false;
        self.play.low_shell_warned = false;
        self.play.last_seed = run.run_seed;
        self.play.run = Some(run);
        self.run_file.run_persist = false;
        self.retire_last_crash();
        self.new_preview();
        self.mode = Mode::Playing;
        self.apply_buffer_size();
        self.note(format!("{}  {} SHOTS", challenge.name, challenge.shots));
    }

    /// Start a checked one-gun layout as a standalone, unscored challenge.
    pub(crate) fn start_custom_challenge(&mut self, layout: salt_line_sim::layout::Layout) {
        if layout.width() != salt_line_sim::layout::LAYOUT_WIDTH
            || layout.guns.len() != 1
            || crate::custom::validate(&layout).is_err()
        {
            self.note("LAYOUT IS NOT A PLAYABLE CHALLENGE".into());
            return;
        }
        let challenge = salt_line_sim::challenge::Challenge {
            name: "CUSTOM",
            seed: layout.digest(),
            screen: 0,
            shots: crate::custom::challenge_shots(&layout),
        };
        let run = RunState::from_challenge(&challenge, &layout);
        self.set_run_width(Some(layout.width()));
        self.play.challenge = None;
        self.play.custom_challenge = Some(layout.clone());
        self.play.cup = false;
        self.play.hint_arc = crate::custom::challenge_hint_path(&layout);
        self.play.angle_ticks = 900;
        self.play.power_ticks = 600;
        self.play.anim = None;
        self.play.last_arc.clear();
        self.play.clear_hold = 0.0;
        self.play.supply_cheer = 0.0;
        self.play.supply_shells = 0;
        self.play.miss = None;
        self.play.sky_time = 0.0;
        self.play.cam_x = 0;
        self.play.cam_target = 0.0;
        self.play.daily = false;
        self.play.low_shell_warned = false;
        self.play.last_seed = run.run_seed;
        self.play.run = Some(run);
        self.run_file.run_persist = false;
        self.retire_last_crash();
        self.new_preview();
        self.mode = Mode::Playing;
        self.apply_buffer_size();
        self.note(format!("CUSTOM  {} SHOTS", challenge.shots));
    }

    /// The title row for today's run. The gust is the wind a daily adds,
    /// so the button names it before the first shot.
    pub(crate) fn daily_menu_label(&self, new_run: bool) -> String {
        let bias = salt_line_sim::run::daily_wind_bias(self.today);
        let wind = if bias > 0 {
            format!("+{bias}")
        } else {
            bias.to_string()
        };
        if new_run {
            format!("NEW DAILY {wind}")
        } else {
            format!("DAILY {wind}")
        }
    }

    /// Level inspector: drop straight onto a screen index without playing the
    /// ones before it. DESIGN §2.2 is what makes this possible — each screen
    /// generates from its own seed, so screen 400 costs the same as screen 1.
    pub(crate) fn jump_to(&mut self, index: u32) {
        let Some(run) = self.play.run.as_mut() else {
            return;
        };
        run.screen_index = index;
        // The log cannot rebuild a jump, so the run is not kept for resume.
        self.run_file.run_persist = false;
        run.screen = run::generate_screen(run.run_seed, index, run.width, &run.loadout);
        run.apply_wind_bias();
        self.new_preview();
        self.note(format!("SCREEN {}", index + 1));
    }

    /// Fire the current aim, if the sim takes it (the firing phase, a shell
    /// left). The sim resolves the shot and logs it now; this starts its
    /// replay.
    pub(super) fn fire(&mut self) {
        // Onboarding advances one lesson per shot: wind is learned by firing
        // with wind showing once craters are, shells by firing while the
        // shells prompt shows (after wind, with the reserve below its start;
        // see `onboarding_prompt`).
        let learned = self.save.learned;
        if learned & LEARN_WIND != 0
            && self
                .play
                .run
                .as_ref()
                .is_some_and(|r| r.shells < salt_line_sim::START_SHELLS)
        {
            self.learn(LEARN_SHELLS);
        } else if learned & LEARN_CRATER != 0
            && self
                .play
                .run
                .as_ref()
                .and_then(|r| r.displayed_wind())
                .is_some_and(|w| w.abs() > 0.01)
        {
            self.learn(LEARN_WIND);
        }
        // The previous miss is about the previous hole. It is gone the frame
        // the next shell leaves, not after the next one lands.
        self.play.miss = None;
        let shot = Shot::new(self.play.angle_ticks, self.play.power_ticks);
        let Some(run) = self.play.run.as_mut() else {
            return;
        };
        if run.shells <= 0 {
            return;
        }
        // Kept for the replay: the renderer draws this until the shell lands.
        let before = run.screen.clone();
        let Some(report) = run.fire(shot, true) else {
            return;
        };
        self.learn(LEARN_FIRE);
        self.play(Sound::Fire);
        self.play(Sound::Flight);
        let longest = report
            .traces
            .iter()
            .map(|t| t.flight_time)
            .fold(0.0f64, f64::max);
        let collapsed = report.collapsed.clone();
        self.play.last_arc = report
            .traces
            .first()
            .map(|t| t.path.clone())
            .unwrap_or_default();
        self.play.anim = Some(Anim {
            traces: report.traces,
            before,
            t: 0.0,
            longest,
            collapsed,
            settled: 0.0,
            impact_played: false,
            collapse_played: false,
        });
        let shells = self.play.run.as_ref().map(|r| r.shells).unwrap_or(99);
        if shells < 10 && !self.play.low_shell_warned {
            self.play.low_shell_warned = true;
            self.play(Sound::LowShell);
            self.note("SHELLS ARE YOUR RUN CLOCK".into());
        }
    }

    /// Advance the presentation by `delta` seconds (already capped): the
    /// shot replay, the clear hold and its pan, the end of the run, and the
    /// camera.
    pub(super) fn step(&mut self, delta: f64) {
        if self.mode != Mode::Playing || self.bug_overlay_open() {
            return;
        }
        if self.play.supply_cheer > 0.0 {
            self.play.supply_cheer = (self.play.supply_cheer - delta).max(0.0);
        }

        // Star changes need a redraw only five times a second. Daylight
        // remains fully static, preserving the idle texture-upload saving.
        if let Some(run) = self.play.run.as_ref() {
            let old_step = (self.play.sky_time * 5.0).floor() as u64;
            self.play.sky_time += delta;
            if crate::sky::Phase::for_screen(run.screen_index).has_stars()
                && (self.play.sky_time * 5.0).floor() as u64 != old_step
            {
                self.fx.push(Effect::Redraw);
            }
        }

        // Advance the shot replay. The sim ran at a fixed 1/120; this only
        // walks the recorded path, so playback speed cannot affect anything.
        let mut sounds = Vec::new();
        let mut learned_impact = false;
        if let Some(anim) = self.play.anim.as_mut() {
            anim.t += delta;
            if anim.done() {
                anim.settled += delta;
                if !anim.impact_played {
                    anim.impact_played = true;
                    learned_impact = true;
                    if let Some(sound) = anim.traces.first().map(|trace| {
                        if trace.bounces > 0 {
                            Sound::Ricochet
                        } else {
                            match trace.end {
                                End::Fuse { .. } => Sound::Airburst,
                                End::Structure { .. } => Sound::Structure,
                                _ => Sound::Terrain,
                            }
                        }
                    }) {
                        sounds.push(sound);
                    }
                }
                if !anim.collapse_played && !anim.collapsed.is_empty() {
                    anim.collapse_played = true;
                    sounds.push(Sound::Collapse);
                }
            }
            // A beat after the topple, so the rubble is seen before the
            // screen moves on.
            let settled = anim.settled;
            let finished = anim.done() && settled > TOPPLE_TIME + 0.12;
            if finished {
                self.play.anim = None;
                let cleared = self.play.run.as_ref().map(|r| r.phase) == Some(Phase::Cleared);
                if cleared {
                    self.begin_clear_hold();
                    self.record_challenge_clear();
                } else if self.play.run.as_ref().map(|r| r.is_over()) == Some(true) {
                    self.finish_run();
                }
            }
        } else if self.play.clear_hold > 0.0 {
            // Hold on the cleared screen and pan forward, then move on.
            self.play.clear_hold -= delta;
            let span = (self.world_width() - self.display.buffer_w).max(0) as f64;
            let t = 1.0 - (self.play.clear_hold / CLEAR_HOLD).clamp(0.0, 1.0);
            self.play.cam_target = span * t;
            if self.play.clear_hold <= 0.0 {
                self.play.clear_hold = 0.0;
                self.play.cam_target = 0.0;
                self.play.cam_x = 0;
                if let Some(index) = self.play.challenge {
                    if let Some(next) = salt_line_sim::challenge::get(index + 1) {
                        let layout = salt_line_sim::challenge::layout(next);
                        self.play.run = Some(RunState::from_challenge(&next, &layout));
                        self.play.challenge = Some(index + 1);
                        self.play.hint_arc = salt_line_sim::challenge::hint_path(next);
                        self.play.angle_ticks = 900;
                        self.play.power_ticks = 600;
                        self.play.last_arc.clear();
                        // A new course warns of low shells again, as one
                        // started from the title does.
                        self.play.low_shell_warned = false;
                        self.play.last_seed =
                            self.play.run.as_ref().map(|r| r.run_seed).unwrap_or(0);
                        self.new_preview();
                        self.note(format!("{}  NEXT CHALLENGE", next.name));
                    } else {
                        // Left cleared, not resolved: see the custom case.
                        self.finish_run();
                    }
                } else if self.play.custom_challenge.is_some() {
                    // The course ends on its cleared screen. Resolving the
                    // clear would pay a run's refund on top of the shells
                    // the best was kept from, and walk on into a generated
                    // screen that, with no shell left, ends the run as if
                    // it had failed.
                    self.finish_run();
                } else {
                    let (index, shells) = self
                        .play
                        .run
                        .as_ref()
                        .map(|r| (r.screen_index, r.shells))
                        .unwrap_or((0, 0));
                    // The clear's own refund, read while the clear is still
                    // unpaid. The supply grant is whatever the reserve takes
                    // on top of this.
                    let banked = self.clear_callout().and_then(|c| c.shells).unwrap_or(0);
                    let advanced = self.play.run.as_mut().map(|r| r.resolve_clear()) == Some(true);
                    // Not a run watched or the demo's: `finish_run` ends
                    // neither, so taking the cap here only skipped the next
                    // screen's `after_screen_change`. A full game's run
                    // pasted into the shareware edition plays on past it.
                    let capped = !self.spectating()
                        && self
                            .play
                            .run
                            .as_ref()
                            .is_some_and(|r| self.tier.run_capped(r.screens_cleared));
                    if capped {
                        // The shareware edition ends here (`tier.rs`), scored
                        // like any other run.
                        self.finish_run();
                    } else if advanced {
                        self.note_supply_walk(index, shells, banked);
                        if self.cup_over() {
                            self.finish_cup();
                        } else {
                            self.after_screen_change();
                        }
                    }
                }
            }
        } else if let Some(run) = self.play.run.as_ref() {
            // Over with nothing left to show: score it now.
            if run.is_over() {
                self.finish_run();
            }
        }
        if learned_impact {
            self.learn(LEARN_CRATER);
            // Same frame the crater is shown and the impact is heard. Waiting
            // out the settle (a third of a second) would put the correction
            // on screen after the player has already started judging the hole.
            self.note_miss();
        }
        for sound in sounds {
            self.play(sound);
        }

        // Follow the shell when the world is wider than the buffer.
        if self.play.anim.is_some() {
            let head = self.shell_head();
            if let Some(p) = head {
                let span = (self.world_width() - self.display.buffer_w).max(0) as f64;
                if span > 0.0 {
                    self.play.cam_target =
                        (p.x - self.display.buffer_w as f64 * 0.5).clamp(0.0, span);
                }
            }
        }

        // The camera is quantized to a whole pixel every frame. Panning with a
        // fractional camera is what makes low-res terrain shimmer.
        let span = (self.world_width() - self.display.buffer_w).max(0) as f64;
        self.play.cam_x = self.play.cam_target.round().clamp(0.0, span) as i32;
    }

    /// The run moved to a new screen or a draft: the loadout may have changed
    /// the buffer (Long Lens), and a draft announces itself.
    pub(super) fn after_screen_change(&mut self) {
        self.apply_buffer_size();
        if self.play.run.as_ref().map(|r| r.phase) == Some(Phase::Drafting) {
            self.play(Sound::Draft);
        }
    }

    /// The run is over: score it, keep it to watch again, and show the
    /// result.
    /// Where CHALLENGES begins: the first course not yet cleared, or the
    /// first again once all are.
    pub(crate) fn next_challenge(&self) -> usize {
        (0..salt_line_sim::challenge::ALL.len())
            .find(|&i| self.save.challenge_best(i).is_none())
            .unwrap_or(0)
    }

    /// The current challenge's layout as a share code on the clipboard.
    pub(super) fn copy_challenge_code(&mut self) {
        let code = self
            .play
            .custom_challenge
            .as_ref()
            .and_then(|layout| layout.to_code().ok())
            .or_else(|| {
                self.play
                    .challenge
                    .and_then(salt_line_sim::challenge::get)
                    .and_then(|c| salt_line_sim::challenge::layout(c).to_code().ok())
            });
        if let Some(code) = code {
            self.fx.push(Effect::Clipboard(code));
            self.note("CODE COPIED".into());
        }
    }

    /// Save the custom challenge's layout into the first open map slot.
    pub(super) fn save_custom_challenge_layout(&mut self) {
        let Some(layout) = self.play.custom_challenge.as_ref() else {
            return;
        };
        if self.layouts.slots.from_the_future {
            self.note("MAPS FILE IS FROM A NEWER VERSION".into());
            return;
        }
        if self.layouts.slots.damaged {
            self.note("MAPS FILE IS DAMAGED - NOT WRITTEN".into());
            return;
        }
        let Some(code) = layout.to_code().ok() else {
            self.note("CHALLENGE MAP CANNOT BE SAVED".into());
            return;
        };
        let held = (1..=crate::layouts_file::MAX_SLOTS)
            .find(|s| self.layouts.slots.get(*s).is_some_and(|e| e.code == code));
        if let Some(slot) = held {
            self.note(format!("ALREADY SAVED IN SLOT {slot}"));
            return;
        }
        let Some(slot) = self.layouts.slots.free() else {
            self.note("NO OPEN MAP SLOTS".into());
            return;
        };
        let mut slots = self.layouts.slots.clone();
        slots.put(crate::layouts_file::SlotEntry {
            slot,
            code,
            origin: None,
            tail: None,
        });
        self.write_slots(&slots, SlotWrite::SaveCustom { slot });
    }

    /// Keep the shells left over from a cleared challenge if they beat the
    /// last time.
    pub(super) fn record_challenge_clear(&mut self) {
        if self.save.from_the_future || self.save.unreadable {
            return;
        }
        if let (Some(layout), Some(run)) =
            (self.play.custom_challenge.as_ref(), self.play.run.as_ref())
        {
            let left = run.shells.clamp(0, i32::from(u8::MAX)) as u8;
            if self.save.record_custom_challenge(layout.digest(), left) {
                self.settings.touch();
            }
            return;
        }
        let (Some(index), Some(run)) = (self.play.challenge, self.play.run.as_ref()) else {
            return;
        };
        let left = run.shells.clamp(0, i32::from(u8::MAX)) as u8;
        if self.save.record_challenge(index as u8, left) {
            self.settings.touch();
        }
    }

    /// Whether a challenge ended out of shells rather than cleared: what
    /// its result screen and its note say, and what RETRY replays.
    pub(crate) fn challenge_failed(&self) -> bool {
        self.play.run.as_ref().is_some_and(|r| r.is_over())
    }

    pub(crate) fn finish_run(&mut self) {
        // A demo run that ends is not scored, and its result screen is not
        // shown: the demo moves on to its next leg (`demo_step`).
        if self.spectating() {
            return;
        }
        if self.play.cup {
            self.finish_cup();
            return;
        }
        if self.play.challenge.is_some() || self.play.custom_challenge.is_some() {
            self.run_file.run_persist = false;
            self.mode = Mode::GameOver;
            // Out of shells, the note agrees with the heading over it.
            self.note(if self.challenge_failed() {
                "CHALLENGE FAILED".into()
            } else if self.play.custom_challenge.is_some() {
                "CHALLENGE COMPLETE".into()
            } else {
                "CHALLENGE COURSE COMPLETE".into()
            });
            return;
        }
        // The run file goes before the score is recorded, never after, and
        // the score only if it is confirmed gone (`Store::Score`'s `clear`):
        // a crash in between costs this score, where the other order would
        // record it twice (the next launch scores a finished log).
        let persisted = self.stop_persisting();
        let daily = self.play.daily;
        let scored = self.play.run.as_ref().map(|run| {
            let (screens, shells, shots) = run.score();
            let line = persisted.then(|| resume::Saved::of(run, daily).to_line());
            (run.run_seed, screens, shells, shots, line)
        });
        let Some((seed, screens, shells, shots, line)) = scored else {
            if persisted {
                self.fx.push(Effect::RunFile(RunFile::Discard));
            }
            self.mode = Mode::GameOver;
            return;
        };
        self.note_endless_result(screens, seed);
        let entry = Entry {
            seed,
            screens,
            shells,
            shots,
            daily,
        };
        self.history.last_run = None;
        if let Some(line) = line {
            // Scored with any earlier runs still waiting in the run file.
            self.run_file.unscored.push(Unscored { entry, line });
            self.score_unscored(false);
            // Kept to watch again (DESIGN §9), after the score: a crash in
            // between costs the replay, never a score.
            self.record_run();
        } else {
            // Never in the run file (a `--salt-screen` jump): nothing to
            // clear, and nothing kept if the board cannot be written.
            self.fx.push(Effect::Store(Store::Score {
                entries: vec![entry],
                clear: None,
                announce: false,
            }));
        }
        self.mode = Mode::GameOver;
    }

    /// Ask for every run in `RunFileState::unscored` to go on the board,
    /// once the run file holds only the run kept for CONTINUE, if any. The
    /// entries are only placed in memory once they are on disk (`stored`):
    /// placed first, a later settings write would carry them to disk while
    /// their kept lines scored them again at the next launch.
    ///
    /// Over a save from a newer build, which this one never writes
    /// (`save::store`), there is no attempt: the run file is not cleared
    /// only to be written back, and the runs simply stay in it.
    pub(super) fn score_unscored(&mut self, announce: bool) {
        if self.save.from_the_future || self.save.unreadable {
            self.keep_unscored();
            return;
        }
        self.fx.push(Effect::Store(Store::Score {
            entries: self.run_file.unscored.iter().map(|u| u.entry).collect(),
            clear: Some(self.kept_line().unwrap_or_default()),
            announce,
        }));
    }

    /// The waiting runs did not reach the board (a save from a newer build,
    /// a full disk, a finished log that would not go): keep their lines in
    /// the run file, so a later score or launch can get them there, and say
    /// so.
    pub(super) fn keep_unscored(&mut self) {
        if !self.run_file.unscored.is_empty() {
            self.fx
                .push(Effect::RunFile(RunFile::Write(self.run_file_text())));
        }
        self.note_not_saved("SCORE NOT SAVED");
    }

    /// The coarse read of the shot that just landed, if it was a miss.
    ///
    /// A clear, a shell that struck a structure, and a shot that brought
    /// something down already have their own feedback. Anything else gets
    /// SHORT, LONG, or CLOSE against the nearest standing target. The read
    /// is dropped when it does not apply, so a clear does not keep the
    /// previous miss on screen.
    fn note_miss(&mut self) {
        self.play.miss = self.miss_read_now();
    }

    fn miss_read_now(&self) -> Option<crate::presentation::MissRead> {
        if self.play.run.as_ref().map(|r| r.phase) != Some(Phase::Firing) {
            return None;
        }
        let trace = self.play.anim.as_ref()?.traces.first()?;
        if trace.struck().is_some()
            || self
                .play
                .anim
                .as_ref()
                .is_some_and(|a| !a.collapsed.is_empty())
        {
            return None;
        }
        let x = trace.end.pos().x;
        let run = self.play.run.as_ref()?;
        let target = run
            .screen
            .structures
            .iter()
            .filter(|s| !s.is_down())
            .min_by(|a, b| {
                (a.centre_x() - x)
                    .abs()
                    .total_cmp(&(b.centre_x() - x).abs())
            })?;
        Some(crate::presentation::miss_read(x, target.centre_x()))
    }

    /// The cup has cleared its four screens. The draft that would open
    /// there belongs to an endless run, so the cup stops instead.
    fn cup_over(&self) -> bool {
        self.play.cup
            && self
                .play
                .run
                .as_ref()
                .is_some_and(|r| r.screens_cleared >= salt_line_sim::BAND_LEN && !r.is_over())
    }

    /// End a cup. Not scored on the endless board, and not kept to continue.
    ///
    /// The mark for this seed updates when the result beats the one kept:
    /// more screens, then more aces, then more shells left.
    pub(super) fn finish_cup(&mut self) {
        self.run_file.run_persist = false;
        self.play.miss = None;
        self.status_time = 0.0;
        let result = self.cup_result();
        let shells = self.play.run.as_ref().map(|r| r.shells).unwrap_or(0);
        let seed = self.play.last_seed;
        self.play.cup_new_best = false;
        if !self.save.from_the_future && !self.save.unreadable {
            self.play.cup_new_best = self.save.record_cup(
                seed,
                result.aces.min(u32::from(u8::MAX)) as u8,
                result.screens.min(u32::from(u8::MAX)) as u8,
                shells,
            );
            if self.play.cup_new_best {
                self.settings.touch();
            }
        }
        self.mode = Mode::GameOver;
    }

    /// Shots fired on each screen index, draft marks left out.
    fn screen_shot_counts(&self) -> Vec<u32> {
        let mut counts = Vec::new();
        let Some(run) = self.play.run.as_ref() else {
            return counts;
        };
        for shot in &run.log {
            if shot.angle_ticks == salt_line_sim::replay::DRAFT_MARK {
                continue;
            }
            let i = shot.screen_index as usize;
            if counts.len() <= i {
                counts.resize(i + 1, 0);
            }
            counts[i] = counts[i].saturating_add(1);
        }
        counts
    }

    /// Freeze the out-of-shells line before this run is placed on the board.
    fn note_endless_result(&mut self, screens: u32, seed: u64) {
        let peak = crate::presentation::one_shot_peak(screens, &self.screen_shot_counts());
        let prior = self.save.best_on(seed).map(|e| e.screens);
        let mut streak_best = self.save.streak_best;
        let mut streak_new = false;
        if peak > streak_best && peak > 0 && !self.save.from_the_future && !self.save.unreadable {
            self.save.streak_best = peak;
            streak_best = peak;
            streak_new = true;
        }
        self.play.endless_result = Some(crate::presentation::EndlessMark {
            prior_screens: prior,
            new_best: screens > 0 && prior.map(|n| screens > n).unwrap_or(true),
            streak: peak,
            streak_best,
            streak_new,
        });
    }

    /// Aces and the word for the cup on screen.
    pub(crate) fn cup_result(&self) -> crate::presentation::CupResult {
        let screens = self
            .play
            .run
            .as_ref()
            .map(|run| run.screens_cleared)
            .unwrap_or(0);
        crate::presentation::cup_result(&self.screen_shot_counts(), screens)
    }

    /// What the clear plate says for the run on screen.
    ///
    /// Reads the unpaid clear: shots on this screen, the streak a one-shot
    /// would leave, and how many shells the reserve can still take. A
    /// challenge pays none of them.
    pub(crate) fn clear_callout(&self) -> Option<crate::presentation::ClearCallout> {
        let run = self.play.run.as_ref()?;
        let pays = self.play.challenge.is_none() && self.play.custom_challenge.is_none();
        let (gain, streak) =
            salt_line_sim::run::clear_gain(run.shots_on_screen, run.one_shot_streak, &run.loadout);
        let banked = salt_line_sim::run::shells_banked(run.shells, gain, run.loadout.cap());
        Some(crate::presentation::clear_callout(
            run.shots_on_screen,
            streak,
            banked,
            pays,
        ))
    }

    /// Hold a cleared screen, and the first time, mark the clear.
    ///
    /// A second call while the hold is already running does nothing, so the
    /// driver and the shot replay can both ask and the fanfare plays once.
    /// The demo is silent and a replay is not felt; both still go through
    /// [`Game::play`](crate::app::Game::play), which already handles that.
    pub(super) fn begin_clear_hold(&mut self) {
        if self.play.clear_hold > 0.0 {
            return;
        }
        self.play.clear_hold = CLEAR_HOLD;
        let Some(call) = self.clear_callout() else {
            return;
        };
        let sound = match call.sting() {
            Some(crate::presentation::ClearSting::Fanfare) => Some(Sound::Win),
            Some(crate::presentation::ClearSting::Ding) => Some(Sound::Hit),
            None => None,
        };
        if let Some(sound) = sound {
            self.play(sound);
        }
    }

    /// A supply screen the sim just walked through: name the shells it
    /// actually added. The sim does not stop on the gift, so this is a plate
    /// over the screen the run already moved to, and aiming is not held.
    ///
    /// `other` is shells granted in the same step that are not the gift: the
    /// clear's refund, or a draft card's instant shells. `before_index` and
    /// `before_shells` are the run before that step.
    pub(super) fn note_supply_walk(&mut self, before_index: u32, before_shells: i32, other: i32) {
        let Some(run) = self.play.run.as_ref() else {
            return;
        };
        if !run.loadout.scavenger_rites() {
            return;
        }
        let after = run.screen_index;
        let mut crossed = 0u32;
        let mut i = before_index.saturating_add(1);
        while i < after {
            if i.is_multiple_of(5) {
                crossed += 1;
            }
            i += 1;
        }
        // Stopped on the gift itself: a draft opened on the far side of it,
        // or the reserve was empty after the grant.
        if run.screen.supply && after > before_index {
            crossed += 1;
        }
        if crossed == 0 {
            return;
        }
        let cap = run.loadout.cap();
        let mut shells = before_shells.saturating_add(other).min(cap);
        let mut paid = 0i32;
        for _ in 0..crossed {
            let add = cap.saturating_sub(shells).min(6);
            paid += add;
            shells += add;
        }
        self.play.supply_shells = paid;
        self.play.supply_cheer = CLEAR_HOLD;
        if paid > 0 {
            // The same ding as a two-shot. A gift is a small reward, and it
            // already has a pulse.
            self.play(Sound::Hit);
        }
    }

    /// A shot the solver says brings down the first standing target, and
    /// that target's index: the autopilot's aim, and the demo's.
    pub(super) fn solver_shot(&self) -> Option<(Shot, usize)> {
        let run = self.play.run.as_ref()?;
        let target = run.screen.structures.iter().position(|s| !s.is_down())?;
        // Only the first solution is used, so only the first is looked for.
        salt_line_sim::solver::first_solution(&run.screen, &run.loadout, target)
            .map(|c| (c.shot, target))
    }

    /// Play the game for the camera: aim with the solver, take offer 1.
    pub(super) fn autopilot(&mut self, delta: f64) {
        self.dev.auto_cooldown -= delta;
        if self.mode == Mode::Title {
            let seed = self.dev.auto_seed.unwrap_or_else(|| daily_seed(self.today));
            self.start_run(seed, false);
            return;
        }
        if self.mode != Mode::Playing || self.play.anim.is_some() || self.play.clear_hold > 0.0 {
            return;
        }
        if self.dev.auto_cooldown > 0.0 {
            return;
        }
        let phase = self.play.run.as_ref().map(|r| r.phase);
        match phase {
            Some(Phase::Drafting) => {
                if self.dev.auto_hold_draft {
                    return;
                }
                let before = self.play.run.as_ref().map(|r| (r.screen_index, r.shells));
                if let Some(m) = self.play.run.as_mut().and_then(|r| r.take_offer(0)) {
                    if let Some((index, shells)) = before {
                        self.note_supply_walk(index, shells, m.entry().effect.instant_shells);
                    }
                }
                self.apply_buffer_size();
                self.dev.auto_cooldown = 0.4;
            }
            Some(Phase::Cleared) => self.begin_clear_hold(),
            Some(Phase::Firing) => {
                let first = self.play.run.as_ref().map(|r| r.shots_on_screen) == Some(0);
                if self.dev.auto_miss && first {
                    // A high lob that lands short, well clear of any target.
                    self.play.angle_ticks = 1400;
                    self.play.power_ticks = 330;
                    self.fire();
                    self.dev.auto_cooldown = 0.35;
                    return;
                }
                if let Some((shot, target)) = self.solver_shot() {
                    self.play.angle_ticks = shot.angle_ticks;
                    self.play.power_ticks = shot.power_ticks;
                    if let Some(run) = self.play.run.as_mut() {
                        if let Some(f) = run.screen.default_fuse(target) {
                            run.set_fuse(f);
                        }
                    }
                    self.fire();
                    self.dev.auto_cooldown = 0.35;
                }
            }
            _ => {}
        }
    }
}
