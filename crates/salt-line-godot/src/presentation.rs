//! Engine-free helpers for presentation timing, held-input repeat,
//! onboarding bits and the clear plate.
//!
//! Everything here runs on wall-clock seconds from Godot's frame `delta` and
//! only changes what is drawn or how input is paced. None of it feeds back
//! into `salt-line-sim`, whose outcomes depend only on seed and shots; a
//! screen shake that read sim state, or randomness, would make two replays of
//! the same run look different for no reason. Kept free of Godot types so it
//! can be unit-tested.
//!
//! # Onboarding lessons
//!
//! The `LEARN_*` constants are one bit each in the save file's `learned`
//! field ([`Save::learned`](crate::save_format::Save::learned)). A bit is set
//! the first time the player demonstrates the thing.
//! `app::Game::onboarding_prompt` shows the first unset of angle, power, fire, crater,
//! wind, shells; the draft lesson is prompted whenever a draft is open, until
//! learned. Bits are persisted, so they must never be renumbered; new lessons
//! take the next free bit.

/// Changed the angle.
pub const LEARN_ANGLE: u32 = 1 << 0;
/// Changed the power.
pub const LEARN_POWER: u32 = 1 << 1;
/// Fired a shot.
pub const LEARN_FIRE: u32 = 1 << 2;
/// Saw a shot land. The prompt shown until then is that craters persist
/// (DESIGN §2.6).
pub const LEARN_CRATER: u32 = 1 << 3;
/// Fired with a non-zero wind showing, after learning craters.
pub const LEARN_WIND: u32 = 1 << 4;
/// Fired after learning wind with the reserve below its starting value,
/// which is when the shells-are-the-run-clock prompt shows.
pub const LEARN_SHELLS: u32 = 1 << 5;
/// Picked a draft card.
pub const LEARN_DRAFT: u32 = 1 << 6;

/// Seconds the muzzle flash stays drawn after firing.
pub const MUZZLE_TIME: f64 = 0.075;
/// Seconds an impact's flash, dust and screen shake last after detonation.
pub const IMPACT_TIME: f64 = 0.24;
/// Seconds the alert border flashes after a structure collapses.
pub const COLLAPSE_TIME: f64 = 0.34;

/// The most activations [`RepeatState::tick`] returns for one frame, however
/// long the frame was.
pub const MAX_REPEATS: u32 = 20;

/// Hold-to-repeat for one input: fires once on the press, again
/// `delay + rate` later, then every `rate` while held — the same behaviour as
/// a desktop keyboard's auto-repeat.
///
/// Used by the keyboard, the gamepad and on-screen buttons
/// (`input::Controls`, `touch`), all with the core's `REPEAT_DELAY` and
/// `REPEAT_RATE`. `Default` is the released state.
#[derive(Default, Clone, Copy, Debug)]
pub struct RepeatState {
    down: bool,
    /// Seconds accumulated towards the next repeat. Starts at `-delay` on the
    /// press, so the delay is simply a debt paid off before the first repeat.
    clock: f64,
}

impl RepeatState {
    /// Advance by `delta` seconds with the input `down` or not, and return how
    /// many activations to apply this frame.
    ///
    /// Returns 1 on the frame the input goes down, 0 while released, and
    /// otherwise the number of whole `rate` intervals accumulated. The first
    /// repeat therefore lands `delay + rate` seconds after the press. A long
    /// frame can return several, capped at [`MAX_REPEATS`] per call. Every
    /// whole interval is taken off the clock either way, so the excess past
    /// the cap is dropped: after a stall the repeat carries on at its rate
    /// instead of firing a burst on each of the following frames. Only the
    /// part-interval left over carries.
    ///
    /// `rate` must be positive.
    pub fn tick(&mut self, down: bool, delta: f64, delay: f64, rate: f64) -> u32 {
        if !down {
            *self = Self::default();
            return 0;
        }
        if !self.down {
            self.down = true;
            self.clock = -delay;
            return 1;
        }
        self.clock += delta;
        if self.clock < rate {
            return 0;
        }
        // Every whole interval at once, not one at a time: a delta of any
        // size costs the same.
        let whole = (self.clock / rate).floor();
        self.clock -= whole * rate;
        if !(0.0..rate).contains(&self.clock) {
            // A clock too large to subtract from exactly.
            self.clock = 0.0;
        }
        (whole as u64).min(u64::from(MAX_REPEATS)) as u32
    }

    /// `tick` for an input that also reports presses as events. A press seen
    /// this frame always counts once and restarts the delay, even when the key
    /// was let go again before the frame polled it, or was already held.
    pub fn tick_pressed(
        &mut self,
        pressed: bool,
        down: bool,
        delta: f64,
        delay: f64,
        rate: f64,
    ) -> u32 {
        if pressed {
            *self = Self {
                down,
                clock: -delay,
            };
            return 1;
        }
        self.tick(down, delta, delay, rate)
    }
}

/// Linear fade for a flash that started at `at` and lasts `duration` seconds:
/// 1.0 at the start, falling to 0.0 at `at + duration` and staying there.
/// Before `at` it reads 1.0. Clamped to `0.0..=1.0`. `duration` must be
/// positive.
pub fn flash_strength(now: f64, at: f64, duration: f64) -> f64 {
    (1.0 - ((now - at) / duration).max(0.0)).clamp(0.0, 1.0)
}

/// How a cleared screen reads, from the shots it took.
///
/// The words are the refund tiers (DESIGN §1): one shot is the best, four
/// or more still cleared the screen. `shots` of 0 is treated as a one-shot,
/// matching [`base_refund`](salt_line_sim::run::base_refund), though a shot
/// that clears has always been fired.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClearGrade {
    /// One shot.
    Ace,
    /// Two shots.
    Nice,
    /// Three shots.
    Okay,
    /// Four or more.
    Clear,
}

impl ClearGrade {
    /// The tier for a screen cleared in `shots`.
    pub fn of(shots: u32) -> Self {
        match shots {
            0 | 1 => Self::Ace,
            2 => Self::Nice,
            3 => Self::Okay,
            _ => Self::Clear,
        }
    }

    /// The word on the plate. Capitals, and short enough for the 3×5 face.
    pub fn word(self) -> &'static str {
        match self {
            Self::Ace => "ACE",
            Self::Nice => "NICE",
            Self::Okay => "OK",
            Self::Clear => "CLEAR",
        }
    }
}

/// A sound that marks a clear above a scrape. Menus and the collapse
/// already have their own; these two are the reward.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClearSting {
    /// A one-shot: the short rising fanfare.
    Fanfare,
    /// Two shots: the two-note ding.
    Ding,
}

/// What the clear plate says, and whether it earns a sting.
///
/// Built from numbers the sim already has while a clear is unpaid
/// (`shots` on the screen, the streak a one-shot would leave, and how many
/// shells the reserve can still take). Nothing here decides a payout.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClearCallout {
    /// The refund tier.
    pub grade: ClearGrade,
    /// One-shot streak after this clear. Zero unless the clear was a one-shot.
    pub streak: u32,
    /// Shells the reserve gains when the clear resolves. `None` when this
    /// clear does not pay: a challenge keeps its own shell budget.
    pub shells: Option<i32>,
}

impl ClearCallout {
    /// The top line. A one-shot streak of two or more is named, so a run of
    /// them reads as a run. The first is just ACE.
    pub fn headline(&self) -> String {
        if self.grade == ClearGrade::Ace && self.streak >= 2 {
            format!("ACE {}", self.streak)
        } else {
            self.grade.word().to_string()
        }
    }

    /// The shell line, or nothing when the clear pays no shells. One shell
    /// is singular.
    pub fn detail(&self) -> Option<String> {
        match self.shells {
            Some(1) => Some("+1 SHELL".to_string()),
            Some(n) if n > 1 => Some(format!("+{n} SHELLS")),
            _ => None,
        }
    }

    /// The sting for a clear worth marking. A scrape, and a three-shot, are
    /// the collapse the player already heard.
    pub fn sting(&self) -> Option<ClearSting> {
        match self.grade {
            ClearGrade::Ace => Some(ClearSting::Fanfare),
            ClearGrade::Nice => Some(ClearSting::Ding),
            ClearGrade::Okay | ClearGrade::Clear => None,
        }
    }
}

/// The supply plate. `shells` is what the reserve actually took from the
/// gift, after the clear's own refund and the cap. Zero means the reserve
/// was already full, so the plate says so instead of cheering a gain that
/// did not happen.
pub fn supply_line(shells: i32) -> String {
    match shells {
        1 => "SUPPLY  +1 SHELL".to_string(),
        n if n > 1 => format!("SUPPLY  +{n} SHELLS"),
        _ => "SUPPLY  FULL".to_string(),
    }
}

/// How far a miss landed from the nearest standing target, horizontally.
///
/// Coarse on purpose. Salvage refunds a miss inside 30 units, and Chalk
/// Marks paints the exact landing. This read is wider than that refund and
/// has no distance on it, so neither pick is spent by showing it to everyone.
/// [`MISS_CLOSE`] is the minimum gap between targets: inside it the hole is
/// already next to the structure, and the word is CLOSE. Outside it the word
/// is the correction, SHORT or LONG.
pub const MISS_CLOSE: f64 = 40.0;

/// The coarse read of one miss. Presentation only: it is not simulated,
/// logged, or hashed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MissRead {
    /// Landed short of the target.
    Short,
    /// Landed past the target.
    Long,
    /// Inside [`MISS_CLOSE`] of the target, either side.
    Close,
}

impl MissRead {
    /// The word on the plate. Capitals, one line, the 3×5 face.
    pub fn word(self) -> &'static str {
        match self {
            Self::Short => "SHORT",
            Self::Long => "LONG",
            Self::Close => "CLOSE",
        }
    }
}

/// Classify a miss by where it detonated.
///
/// `landing_x` and `target_x` are world units, positive to the right. A
/// landing left of the target is short. The close band is inclusive.
pub fn miss_read(landing_x: f64, target_x: f64) -> MissRead {
    let dx = landing_x - target_x;
    if dx.abs() <= MISS_CLOSE {
        MissRead::Close
    } else if dx < 0.0 {
        MissRead::Short
    } else {
        MissRead::Long
    }
}

/// How a finished or abandoned cup reads.
///
/// Four screens, every one a one-shot, is ACE. Two or more one-shots is
/// NICE. One is OK. None is CLEAR. The per-shot plates already said this
/// one screen at a time; the word is the session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CupResult {
    /// ACE, NICE, OK, or CLEAR.
    pub word: &'static str,
    /// Screens cleared in one shot.
    pub aces: u32,
    /// Screens cleared, including a supply screen, which is not an ace.
    pub screens: u32,
}

/// Longest run of one-shot clears in the first `screens` cleared screens.
///
/// A screen with no shots is a supply screen. `shots` of 0 or 1 advances
/// the streak, the same rule as [`salt_line_sim::run::clear_gain`]. A later
/// screen that was not cleared is not in `screens`.
pub fn one_shot_peak(screens: u32, shot_counts: &[u32]) -> u32 {
    let mut streak = 0u32;
    let mut peak = 0u32;
    for i in 0..screens {
        let shots = shot_counts.get(i as usize).copied().unwrap_or(0);
        if shots <= 1 {
            streak = streak.saturating_add(1);
            peak = peak.max(streak);
        } else {
            streak = 0;
        }
    }
    peak
}

/// The out-of-shells comparison, frozen when the run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndlessMark {
    /// Best screens still on the board for this seed, before this run.
    pub prior_screens: Option<u32>,
    /// This run cleared more screens than that, and cleared at least one.
    pub new_best: bool,
    /// Longest one-shot streak in this run.
    pub streak: u32,
    /// Longest one-shot streak kept on this device, after this run.
    pub streak_best: u32,
    /// This run set `streak_best`.
    pub streak_new: bool,
}

/// What the out-of-shells screen says under the seed.
///
/// `prior_screens` is the best still on the board for this seed, not
/// counting the run that just ended. A first clear of one or more screens
/// is a new best. The streak is the longest one-shot run this device has
/// kept; `streak_new` means this run set it.
pub fn endless_result_line(
    screens: u32,
    prior_screens: Option<u32>,
    streak: u32,
    streak_best: u32,
    streak_new: bool,
) -> Option<String> {
    let here = if screens > 0 && prior_screens.map(|n| screens > n).unwrap_or(true) {
        Some("NEW BEST HERE".to_string())
    } else {
        prior_screens
            .filter(|&n| n > 0)
            .map(|n| format!("BEST HERE {n}"))
    };
    let streak_line = if streak_new && streak > 0 {
        Some(format!("NEW STREAK {streak}"))
    } else if streak_best > 0 {
        Some(format!("STREAK {streak_best}"))
    } else {
        None
    };
    match (here, streak_line) {
        (Some(a), Some(b)) => Some(format!("{a}   {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// `shot_counts[i]` is how many shots screen `i` took. A cleared screen
/// with a count of 1 is an ace. Shots on a screen that was not cleared
/// (the shell that ended the cup) are past `screens` and do not count.
/// `screens` can be higher than the counts when a supply screen took none.
pub fn cup_result(shot_counts: &[u32], screens: u32) -> CupResult {
    let aces = shot_counts
        .iter()
        .take(screens as usize)
        .filter(|&&n| n == 1)
        .count() as u32;
    let word = if screens >= 4 && aces == screens {
        "ACE"
    } else if aces >= 2 {
        "NICE"
    } else if aces == 1 {
        "OK"
    } else {
        "CLEAR"
    };
    CupResult {
        word,
        aces,
        screens,
    }
}

/// The plate for a screen cleared in `shots`, leaving `streak_after` as the
/// one-shot streak, banking `banked` shells.
///
/// `pays` is false for a challenge: the grade and the sting still happen,
/// and the shell line does not, because those shells are not granted.
pub fn clear_callout(shots: u32, streak_after: u32, banked: i32, pays: bool) -> ClearCallout {
    let grade = ClearGrade::of(shots);
    ClearCallout {
        grade,
        streak: if grade == ClearGrade::Ace {
            streak_after
        } else {
            0
        },
        shells: if pays { Some(banked.max(0)) } else { None },
    }
}

/// A tiny deterministic shake pattern. It uses animation time only, never
/// randomness or simulation state.
///
/// `age` is seconds since the impact; the shake lasts [`IMPACT_TIME`].
/// `strength` scales the offset, in whole buffer pixels, so the camera stays
/// on the pixel grid (DESIGN §5.1). Returns `(dx, dy)`, or `(0, 0)` outside
/// the window or for a non-positive strength.
pub fn shake_offset(age: f64, strength: i32) -> (i32, i32) {
    if !(0.0..IMPACT_TIME).contains(&age) || strength <= 0 {
        return (0, 0);
    }
    const PATTERN: [(i32, i32); 8] = [
        (1, 0),
        (-1, 1),
        (0, -1),
        (1, 1),
        (-1, 0),
        (0, 1),
        (1, -1),
        (0, 0),
    ];
    // One pattern step per 1/60 s, so the shake looks the same whatever the
    // display's refresh rate.
    let i = (age * 60.0).floor() as usize % PATTERN.len();
    (PATTERN[i].0 * strength, PATTERN[i].1 * strength)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_one_shot_peak_counts_supply_screens_and_stops_at_cleared() {
        // Screen 2 took two shots, so the streak breaks. A supply screen
        // (no shots) in the middle keeps it. Shots past `screens` do not.
        assert_eq!(one_shot_peak(4, &[1, 0, 2, 1, 1]), 2);
        assert_eq!(one_shot_peak(4, &[1, 1, 1, 1]), 4);
        assert_eq!(one_shot_peak(0, &[1]), 0);
    }

    #[test]
    fn the_out_of_shells_line_names_the_record_or_says_it_is_new() {
        assert_eq!(
            endless_result_line(8, Some(12), 2, 4, false).as_deref(),
            Some("BEST HERE 12   STREAK 4")
        );
        assert_eq!(
            endless_result_line(13, Some(12), 5, 5, true).as_deref(),
            Some("NEW BEST HERE   NEW STREAK 5")
        );
        assert_eq!(endless_result_line(0, None, 0, 0, false), None);
        assert_eq!(
            endless_result_line(3, None, 0, 0, false).as_deref(),
            Some("NEW BEST HERE")
        );
    }

    #[test]
    fn repeat_has_edge_delay_and_regular_ticks() {
        let mut r = RepeatState::default();
        assert_eq!(r.tick(true, 0.0, 0.28, 0.05), 1);
        assert_eq!(r.tick(true, 0.27, 0.28, 0.05), 0);
        assert_eq!(r.tick(true, 0.07, 0.28, 0.05), 1);
        assert_eq!(r.tick(false, 1.0, 0.28, 0.05), 0);
        assert_eq!(r.tick(true, 0.0, 0.28, 0.05), 1);
    }

    #[test]
    fn a_stall_repeats_at_most_the_cap_once_and_then_carries_on_at_the_rate() {
        let mut r = RepeatState::default();
        assert_eq!(r.tick(true, 0.0, 0.28, 0.05), 1);
        // A five-second hitch is a hundred intervals: capped, and the rest
        // thrown away rather than paid out over the next frames.
        assert_eq!(r.tick(true, 5.0 + 0.28, 0.28, 0.05), MAX_REPEATS);
        assert_eq!(r.tick(true, 0.016, 0.28, 0.05), 0);
        assert_eq!(r.tick(true, 0.016, 0.28, 0.05), 0);
        assert_eq!(r.tick(true, 0.02, 0.28, 0.05), 1);
    }

    #[test]
    fn any_delta_returns_at_once() {
        let mut r = RepeatState::default();
        r.tick(true, 0.0, 0.28, 0.05);
        assert_eq!(r.tick(true, 1e15, 0.28, 0.05), MAX_REPEATS);
        assert_eq!(r.tick(true, 0.016, 0.28, 0.05), 0);
        assert_eq!(r.tick(true, f64::MAX, 0.28, 1e-300), MAX_REPEATS);
    }

    #[test]
    fn a_press_between_polls_still_counts_once() {
        let mut r = RepeatState::default();
        // Down and up again inside one frame: never seen held.
        assert_eq!(r.tick_pressed(true, false, 0.016, 0.28, 0.05), 1);
        assert_eq!(r.tick_pressed(false, false, 0.016, 0.28, 0.05), 0);
        // A normal press, then held into repeat.
        assert_eq!(r.tick_pressed(true, true, 0.016, 0.28, 0.05), 1);
        assert_eq!(r.tick_pressed(false, true, 0.27, 0.28, 0.05), 0);
        assert_eq!(r.tick_pressed(false, true, 0.07, 0.28, 0.05), 1);
        // Released and pressed again within a frame restarts the delay.
        assert_eq!(r.tick_pressed(true, true, 0.016, 0.28, 0.05), 1);
        assert_eq!(r.tick_pressed(false, true, 0.2, 0.28, 0.05), 0);
    }

    #[test]
    fn effects_expire_and_shake_is_stable() {
        assert_eq!(flash_strength(2.0, 1.0, 0.2), 0.0);
        assert!(flash_strength(1.05, 1.0, 0.2) > 0.0);
        assert_eq!(shake_offset(0.01, 1), shake_offset(0.01, 1));
        assert_eq!(shake_offset(1.0, 2), (0, 0));
    }

    #[test]
    fn a_clear_plate_names_the_tier_and_the_shells_it_paid() {
        let ace = clear_callout(1, 1, 3, true);
        assert_eq!(ace.grade, ClearGrade::Ace);
        assert_eq!(ace.headline(), "ACE");
        assert_eq!(ace.detail().as_deref(), Some("+3 SHELLS"));
        assert_eq!(ace.sting(), Some(ClearSting::Fanfare));

        let streak = clear_callout(1, 4, 7, true);
        assert_eq!(streak.headline(), "ACE 4");
        assert_eq!(streak.detail().as_deref(), Some("+7 SHELLS"));

        let nice = clear_callout(2, 0, 2, true);
        assert_eq!(nice.headline(), "NICE");
        assert_eq!(nice.detail().as_deref(), Some("+2 SHELLS"));
        assert_eq!(nice.sting(), Some(ClearSting::Ding));

        let okay = clear_callout(3, 0, 1, true);
        assert_eq!(okay.headline(), "OK");
        assert_eq!(okay.detail().as_deref(), Some("+1 SHELL"));
        assert_eq!(okay.sting(), None);

        let scrape = clear_callout(6, 0, 0, true);
        assert_eq!(scrape.headline(), "CLEAR");
        assert_eq!(scrape.detail(), None);
        assert_eq!(scrape.sting(), None);
    }

    #[test]
    fn a_miss_read_is_coarse_and_names_the_side_only_when_it_is_not_close() {
        assert_eq!(miss_read(100.0, 200.0), MissRead::Short);
        assert_eq!(miss_read(300.0, 200.0), MissRead::Long);
        assert_eq!(miss_read(200.0, 200.0), MissRead::Close);
        assert_eq!(miss_read(160.0, 200.0), MissRead::Close);
        assert_eq!(miss_read(240.0, 200.0), MissRead::Close);
        // One unit past the band is a direction, not a cheer.
        assert_eq!(miss_read(159.0, 200.0), MissRead::Short);
        assert_eq!(miss_read(241.0, 200.0), MissRead::Long);
        assert_eq!(MissRead::Short.word(), "SHORT");
        assert_eq!(MissRead::Long.word(), "LONG");
        assert_eq!(MissRead::Close.word(), "CLOSE");
    }

    #[test]
    fn a_cup_of_four_aces_is_an_ace_and_a_short_one_is_not() {
        let four = cup_result(&[1, 1, 1, 1], 4);
        assert_eq!(four.word, "ACE");
        assert_eq!(four.aces, 4);
        assert_eq!(cup_result(&[1, 1, 2, 1], 4).word, "NICE");
        assert_eq!(cup_result(&[1, 3, 4, 2], 4).word, "OK");
        assert_eq!(cup_result(&[2, 2, 2, 5], 4).word, "CLEAR");
        // Ran out before the four. Two one-shots is still NICE, not ACE.
        assert_eq!(cup_result(&[1, 1], 2).word, "NICE");
        assert_eq!(cup_result(&[4], 1).word, "CLEAR");
        // The shot that ends the cup is logged and did not clear.
        assert_eq!(cup_result(&[1], 0).word, "CLEAR");
        assert_eq!(cup_result(&[1], 0).aces, 0);
        // A supply screen adds a clear and no shot, so it is not an ace.
        assert_eq!(cup_result(&[1, 1, 1], 4).word, "NICE");
    }

    #[test]
    fn a_challenge_clear_keeps_the_grade_and_drops_the_shell_line() {
        let ace = clear_callout(1, 1, 3, false);
        assert_eq!(ace.headline(), "ACE");
        assert_eq!(ace.detail(), None);
        assert_eq!(ace.sting(), Some(ClearSting::Fanfare));
        assert_eq!(clear_callout(4, 0, 2, false).detail(), None);
    }

    #[test]
    fn a_supply_plate_names_the_shells_the_reserve_took() {
        assert_eq!(supply_line(6), "SUPPLY  +6 SHELLS");
        assert_eq!(supply_line(1), "SUPPLY  +1 SHELL");
        assert_eq!(supply_line(0), "SUPPLY  FULL");
        assert_eq!(supply_line(-3), "SUPPLY  FULL");
    }
}
