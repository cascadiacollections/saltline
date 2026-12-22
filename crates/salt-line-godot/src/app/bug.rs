//! Shake-to-report overlay: confirmation, then the offline report.
//!
//! The detector lives in `shake.rs`. This module only decides when a shake
//! may open the overlay, pauses whatever was in play, and handles REPORT /
//! CANCEL and the report screen's COPY / OPEN GITHUB ISSUE. Nothing here
//! writes a replay or touches the simulation.

use super::*;
use crate::bug_report::{self, IssueOpen, SCREENSHOT_PATH};
use crate::shake::Detector;

/// Confirmation, or the report itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BugPhase {
    Confirm,
    Report,
}

/// Overlay state. `None` on [`Game::bug`] means the overlay is closed.
#[derive(Clone, Debug)]
pub(crate) struct BugUi {
    pub(crate) phase: BugPhase,
    /// Versus pause flag to restore on CANCEL, if a match was live.
    pub(crate) versus_was_paused: Option<bool>,
    /// Trial pause flag to restore on CANCEL.
    pub(crate) trial_was_paused: Option<bool>,
    /// Mode to restore: Playing is frozen without switching to Paused, so
    /// the pause plate does not sit under the confirmation.
    pub(crate) frozen_playing: bool,
    /// Built when REPORT is chosen, or when Settings opens the report.
    pub(crate) text: String,
}

/// Host facts, shake detector, and overlay. Grouped so `Game` grows by one
/// field rather than a handful.
pub(crate) struct BugState {
    pub(crate) host: bug_report::HostInfo,
    /// Debug or TestFlight: the default before the player toggles.
    pub(crate) default_on: bool,
    pub(crate) detector: Detector,
    /// Latest accelerometer sample, m/s². Zeros on a desktop.
    pub(crate) accel: [f32; 3],
    pub(crate) ui: Option<BugUi>,
}

impl Default for BugState {
    fn default() -> Self {
        Self {
            host: bug_report::HostInfo {
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                os_version: String::new(),
                model: String::new(),
            },
            default_on: false,
            detector: Detector::default(),
            accel: [0.0; 3],
            ui: None,
        }
    }
}

impl Game {
    /// Adapter: host facts and the default for SHAKE TO REPORT.
    pub fn set_host(&mut self, host: bug_report::HostInfo, debug_build: bool) {
        self.bug.host = host;
        self.bug.default_on = crate::channel::shake_default_on(debug_build);
    }

    /// Adapter: this frame's accelerometer sample, m/s².
    pub fn set_accel(&mut self, sample: [f32; 3]) {
        self.bug.accel = sample;
    }

    /// SHAKE TO REPORT. On in Debug / TestFlight until the player chooses.
    pub(crate) fn shake_to_report_on(&self) -> bool {
        self.save.shake_to_report.unwrap_or(self.bug.default_on)
    }

    /// Overlay is up: confirmation or the report screen.
    pub(crate) fn bug_overlay_open(&self) -> bool {
        self.bug.ui.is_some()
    }

    /// Feed the detector and maybe open the confirmation. Called once a
    /// frame from `tick_with`, never from the crash screen (`broken_tick`).
    pub(super) fn poll_shake(&mut self, delta: f64) {
        let fired = self.bug.detector.feed(delta as f32, self.bug.accel);
        if !fired {
            return;
        }
        if !self.shake_to_report_on() {
            return;
        }
        if self.bug_overlay_open() || self.crash.broken {
            return;
        }
        // The demo and a watch write nothing; a screenshot would.
        if self.spectating() {
            return;
        }
        self.open_bug_confirm();
    }

    fn open_bug_confirm(&mut self) {
        self.freeze_for_bug();
        self.bug.ui = Some(BugUi {
            phase: BugPhase::Confirm,
            versus_was_paused: self.versus.live.as_ref().map(|v| v.paused),
            trial_was_paused: self.trial.as_ref().map(|t| t.paused),
            frozen_playing: self.mode == Mode::Playing,
            text: String::new(),
        });
        // Pause versus / trial so their steppers stop. Playing is frozen by
        // the overlay itself (`step` returns while it is open).
        if let Some(vs) = self.versus.live.as_mut() {
            vs.paused = true;
        }
        if let Some(trial) = self.trial.as_mut() {
            trial.paused = true;
        }
        self.fx.push(Effect::CaptureBugScreenshot);
        self.fx.push(Effect::Redraw);
        self.play(Sound::Ui);
    }

    /// Settings' REPORT A PROBLEM: skip the accidental-shake confirmation.
    pub(super) fn open_bug_report_from_settings(&mut self) {
        self.freeze_for_bug();
        let text = self.build_bug_report();
        self.bug.ui = Some(BugUi {
            phase: BugPhase::Report,
            versus_was_paused: None,
            trial_was_paused: None,
            frozen_playing: false,
            text,
        });
        self.fx.push(Effect::CaptureBugScreenshot);
        self.fx.push(Effect::Redraw);
        self.play(Sound::Ui);
    }

    fn freeze_for_bug(&mut self) {
        self.settle_touch();
        if let Some(ed) = self.editor.ed.as_mut() {
            ed.end_stroke();
        }
    }

    fn build_bug_report(&self) -> String {
        let ctx = crate::crash::Context {
            mode: self.mode_name(),
            run: self.play.run.as_ref().map(|run| crate::crash::RunContext {
                seed: run.run_seed,
                width: run.width,
                wind_bias: run.wind_bias,
                screen_index: run.screen_index,
                angle_ticks: self.play.angle_ticks,
                power_ticks: self.play.power_ticks,
                log: run.log.clone(),
                resumed: self.run_file.resumed && !self.spectating(),
            }),
        };
        bug_report::format_report(&bug_report::Report {
            version: env!("CARGO_PKG_VERSION"),
            host: &self.bug.host,
            mode: self.mode_name(),
            context: Some(&ctx),
        })
    }

    /// Overlay input. Confirm / Back / Copy, plus the report screen's
    /// OPEN GITHUB ISSUE.
    pub(super) fn handle_bug_input(&mut self) {
        let Some(phase) = self.bug.ui.as_ref().map(|u| u.phase) else {
            return;
        };
        match phase {
            BugPhase::Confirm => {
                if self.action_pressed(Action::Confirm)
                    || self.input.touch.pressed(Action::ReportProblem)
                {
                    self.accept_bug_report();
                } else if self.action_pressed(Action::Back) {
                    self.cancel_bug_overlay();
                }
            }
            BugPhase::Report => {
                if self.action_pressed(Action::Copy) {
                    let text = self
                        .bug
                        .ui
                        .as_ref()
                        .map(|u| u.text.clone())
                        .unwrap_or_default();
                    self.fx.push(Effect::Clipboard(text));
                    self.note("REPORT COPIED".into());
                    self.play(Sound::Ui);
                } else if self.action_pressed(Action::Confirm)
                    || self.input.touch.pressed(Action::OpenIssue)
                    || self.pressed(Key::J)
                {
                    self.open_github_issue();
                } else if self.action_pressed(Action::Back) {
                    self.cancel_bug_overlay();
                }
            }
        }
    }

    fn accept_bug_report(&mut self) {
        let text = self.build_bug_report();
        if let Some(ui) = self.bug.ui.as_mut() {
            ui.phase = BugPhase::Report;
            ui.text = text;
        }
        self.fx.push(Effect::Redraw);
        self.play(Sound::Ui);
    }

    fn open_github_issue(&mut self) {
        let text = self
            .bug
            .ui
            .as_ref()
            .map(|u| u.text.clone())
            .unwrap_or_default();
        match bug_report::github_issue(&text) {
            IssueOpen::Prefill { url } => {
                self.fx.push(Effect::OpenUrl(url));
                self.note("OPENING GITHUB ISSUE".into());
            }
            IssueOpen::CopyThenOpen { url, report } => {
                self.fx.push(Effect::Clipboard(report));
                self.fx.push(Effect::OpenUrl(url));
                self.note("REPORT COPIED - PASTE IT IN THE ISSUE".into());
            }
        }
        self.play(Sound::Ui);
    }

    /// CANCEL, or leaving the report: resume whatever the overlay froze.
    pub(super) fn cancel_bug_overlay(&mut self) {
        let Some(ui) = self.bug.ui.take() else {
            return;
        };
        if let (Some(was), Some(vs)) = (ui.versus_was_paused, self.versus.live.as_mut()) {
            vs.paused = was;
        }
        if let (Some(was), Some(trial)) = (ui.trial_was_paused, self.trial.as_mut()) {
            trial.paused = was;
        }
        let _ = ui.frozen_playing;
        self.play(Sound::Ui);
        self.fx.push(Effect::Redraw);
    }

    /// Screenshot path shown on the report screen.
    pub(crate) fn bug_screenshot_path(&self) -> &'static str {
        SCREENSHOT_PATH
    }
}
