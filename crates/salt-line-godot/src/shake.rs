//! Shake-to-report detection, with no engine in it.
//!
//! The adapter reads `Input.get_accelerometer()` each frame and hands the
//! sample here. Nothing in this module talks to the simulation, a replay, or
//! a save: a shake is a presentation event, like a key press.
//!
//! Gravity sits on the accelerometer even when the phone is still, and a
//! slow tilt moves that vector without being a shake. A high-pass (the
//! sample minus a low-passed gravity estimate) leaves the linear
//! acceleration. A shake is then several reversals of that linear vector
//! above a threshold, inside about half a second, followed by a cooldown so
//! one gesture cannot open the report twice.

/// Linear acceleration, in m/s², that counts as a shake peak. Walking and
/// aiming stay well below this; a deliberate shake clears it.
pub const THRESHOLD: f32 = 12.0;
/// Seconds in which the reversals must land.
pub const WINDOW: f32 = 0.5;
/// Direction reversals required inside [`WINDOW`]. Three is a back-and-forth
/// twice, which a tilt or a single jolt cannot fake.
pub const MIN_REVERSALS: u32 = 3;
/// Seconds after a trigger before another shake can fire.
pub const COOLDOWN: f32 = 3.0;
/// Low-pass coefficient for the gravity estimate, per sample at 60 Hz.
/// Slow enough that a shake stays in the high-pass residual; fast enough
/// that a one-second tilt is absorbed.
const GRAVITY_ALPHA: f32 = 0.08;
/// Samples whose magnitude is below this are treated as "no sensor"
/// (desktop Godot reports zeros).
const SENSOR_FLOOR: f32 = 1.0;

/// Running shake detector. Feed it every frame; it answers whether this
/// sample completed a shake.
#[derive(Clone, Debug)]
pub struct Detector {
    gravity: [f32; 3],
    primed: bool,
    time: f64,
    cooldown: f64,
    /// Time and direction of the most recent peak, if any.
    last_peak: Option<(f64, [f32; 3])>,
    /// Start times of reversals, so both peaks must remain inside the window.
    reversals: [f64; 8],
    reversal_len: usize,
}

impl Default for Detector {
    fn default() -> Self {
        Self {
            gravity: [0.0; 3],
            primed: false,
            time: 0.0,
            cooldown: 0.0,
            last_peak: None,
            reversals: [0.0; 8],
            reversal_len: 0,
        }
    }
}

impl Detector {
    /// Advance by `dt` seconds with accelerometer sample `(x, y, z)` in
    /// m/s². Returns true once, on the sample that completes a shake.
    pub fn feed(&mut self, dt: f32, sample: [f32; 3]) -> bool {
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        self.time += f64::from(dt);
        self.cooldown = (self.cooldown - f64::from(dt)).max(0.0);

        let mag = magnitude(sample);
        if !mag.is_finite() || mag < SENSOR_FLOOR {
            // Keep invalid readings and desktop zeros out of the gravity
            // estimate and reversal history.
            return false;
        }

        if !self.primed {
            self.gravity = sample;
            self.primed = true;
            return false;
        }

        let mut next_gravity = self.gravity;
        for i in 0..3 {
            next_gravity[i] =
                next_gravity[i] * (1.0 - GRAVITY_ALPHA) + sample[i] * GRAVITY_ALPHA;
        }
        let linear = [
            sample[0] - next_gravity[0],
            sample[1] - next_gravity[1],
            sample[2] - next_gravity[2],
        ];
        let lin_mag = magnitude(linear);
        if !next_gravity.iter().all(|v| v.is_finite()) || !lin_mag.is_finite() {
            return false;
        }
        self.gravity = next_gravity;
        if lin_mag < THRESHOLD {
            self.drop_old();
            return false;
        }

        // Compare directions within the gesture window: a change of dominant
        // axis or an old, isolated jolt should not count as a reversal.
        if let Some((t, [x, y, z])) = self.last_peak {
            if t >= self.time - f64::from(WINDOW)
                && x * linear[0] + y * linear[1] + z * linear[2] < 0.0
            {
                self.push_reversal(t);
            }
        }
        self.last_peak = Some((self.time, linear));
        self.drop_old();

        if self.cooldown <= 0.0 && self.reversal_len as u32 >= MIN_REVERSALS {
            self.cooldown = f64::from(COOLDOWN);
            self.reversal_len = 0;
            self.last_peak = None;
            return true;
        }
        false
    }

    fn push_reversal(&mut self, t: f64) {
        if self.reversal_len < self.reversals.len() {
            self.reversals[self.reversal_len] = t;
            self.reversal_len += 1;
        } else {
            self.reversals.copy_within(1.., 0);
            self.reversals[self.reversals.len() - 1] = t;
        }
    }

    fn drop_old(&mut self) {
        let cutoff = self.time - f64::from(WINDOW);
        let mut keep = 0;
        for i in 0..self.reversal_len {
            if self.reversals[i] >= cutoff {
                self.reversals[keep] = self.reversals[i];
                keep += 1;
            }
        }
        self.reversal_len = keep;
    }
}

fn magnitude(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;
    /// Portrait rest: gravity down the Y axis, Godot's usual phone reading.
    const REST: [f32; 3] = [0.0, -9.81, 0.0];

    fn feed_n(d: &mut Detector, n: usize, sample: [f32; 3]) -> u32 {
        let mut hits = 0;
        for _ in 0..n {
            if d.feed(DT, sample) {
                hits += 1;
            }
        }
        hits
    }

    #[test]
    fn gravity_at_rest_does_not_trigger() {
        let mut d = Detector::default();
        assert_eq!(feed_n(&mut d, 120, REST), 0);
    }

    #[test]
    fn a_slow_tilt_does_not_trigger() {
        let mut d = Detector::default();
        feed_n(&mut d, 30, REST);
        // Rotate gravity from -Y toward +X over one second.
        let mut hits = 0;
        for i in 0..60 {
            let t = i as f32 / 59.0;
            let sample = [9.81 * t, -9.81 * (1.0 - t), 0.0];
            if d.feed(DT, sample) {
                hits += 1;
            }
        }
        assert_eq!(hits, 0);
    }

    #[test]
    fn desktop_zeros_do_not_trigger() {
        let mut d = Detector::default();
        assert_eq!(feed_n(&mut d, 120, [0.0, 0.0, 0.0]), 0);
    }

    #[test]
    fn a_single_jolt_does_not_trigger() {
        let mut d = Detector::default();
        feed_n(&mut d, 30, REST);
        // One spike, then rest: not enough reversals.
        assert!(!d.feed(DT, [20.0, -9.81, 0.0]));
        assert_eq!(feed_n(&mut d, 60, REST), 0);
    }

    #[test]
    fn changing_dominant_axis_without_reversing_does_not_trigger() {
        let mut d = Detector::default();
        feed_n(&mut d, 30, REST);
        for (x, z) in [(16.0, -15.0), (15.0, -16.0)].into_iter().cycle().take(4) {
            assert!(!d.feed(DT, [x, -9.81, z]));
        }
    }

    /// Alternate hard +X / -X peaks on top of gravity, faster than the
    /// gravity low-pass can follow.
    fn shake_burst(d: &mut Detector) -> bool {
        let mut fired = false;
        for i in 0..24 {
            let x = if i % 2 == 0 { 22.0 } else { -22.0 };
            if d.feed(DT, [x, -9.81, 0.0]) {
                fired = true;
            }
        }
        fired
    }

    #[test]
    fn an_expired_peak_does_not_count_toward_a_new_shake() {
        let mut d = Detector::default();
        feed_n(&mut d, 30, REST);
        assert!(!d.feed(DT, [22.0, -9.81, 0.0]));
        assert_eq!(feed_n(&mut d, (WINDOW / DT) as usize + 2, REST), 0);

        // Three fresh peaks give only two reversals; the isolated jolt is too old.
        for x in [-22.0, 22.0, -22.0] {
            assert!(!d.feed(DT, [x, -9.81, 0.0]));
        }
        assert!(d.feed(DT, [22.0, -9.81, 0.0]));
    }

    #[test]
    fn a_reversal_expires_when_its_first_peak_leaves_the_window() {
        let mut d = Detector::default();
        d.feed(DT, REST);
        // Four peaks span 0.6 seconds. Only the last three are in the window.
        for x in [22.0, -22.0, 22.0, -22.0] {
            assert!(!d.feed(0.2, [x, -9.81, 0.0]));
        }
        assert!(d.feed(DT, [22.0, -9.81, 0.0]));
    }

    #[test]
    fn a_long_session_does_not_extend_the_shake_window() {
        let mut d = Detector::default();
        d.feed(4096.0, REST);
        // Three intervals span 0.5001 seconds, just outside the window.
        for x in [22.0, -22.0, 22.0, -22.0] {
            assert!(!d.feed(0.1667, [x, -9.81, 0.0]));
        }
    }

    #[test]
    fn invalid_sample_does_not_disable_future_shakes() {
        let mut d = Detector::default();
        d.feed(DT, REST);
        assert!(!d.feed(DT, [f32::NAN, -9.81, 0.0]));
        assert!(shake_burst(&mut d));
    }

    #[test]
    fn non_finite_dt_does_not_poison_window_or_clear_cooldown() {
        let mut d = Detector::default();
        d.feed(DT, REST);
        d.feed(f32::INFINITY, REST);
        // After an infinite dt, isolated peaks spaced seconds apart must still expire.
        for x in [22.0, -22.0, 22.0, -22.0] {
            assert!(!d.feed(2.0, [x, -9.81, 0.0]));
        }

        // An infinite dt must not clear an active cooldown either.
        let mut cooling = Detector::default();
        feed_n(&mut cooling, 30, REST);
        assert!(shake_burst(&mut cooling));
        cooling.feed(f32::INFINITY, REST);
        assert!(!shake_burst(&mut cooling));
    }

    #[test]
    fn multi_reversal_shake_triggers() {
        let mut d = Detector::default();
        feed_n(&mut d, 30, REST);
        assert!(shake_burst(&mut d), "a back-and-forth shake should fire");
    }

    #[test]
    fn cooldown_blocks_an_immediate_second_shake() {
        let mut d = Detector::default();
        feed_n(&mut d, 30, REST);
        assert!(shake_burst(&mut d));
        // Still inside the cooldown: another burst must not fire.
        assert!(!shake_burst(&mut d));
        // After the cooldown, a new burst can fire again.
        feed_n(&mut d, (COOLDOWN / DT) as usize + 2, REST);
        assert!(shake_burst(&mut d));
    }

    #[test]
    fn cooldown_expires_after_180_frames_at_60_hz() {
        let mut d = Detector::default();
        d.feed(DT, REST);
        let burst = |d: &mut Detector| {
            for x in [22.0, -22.0, 22.0] {
                assert!(!d.feed(DT, [x, -9.81, 0.0]));
            }
            assert!(d.feed(DT, [-22.0, -9.81, 0.0]));
        };
        burst(&mut d);
        // The next four peaks complete the 180-frame cooldown.
        assert_eq!(feed_n(&mut d, 176, REST), 0);
        burst(&mut d);
    }

    #[test]
    fn overflowing_linear_acceleration_does_not_trigger() {
        let mut d = Detector::default();
        // 1.5e19 has finite f32 magnitude (2.25e38 < f32::MAX), while the
        // difference between +1.5e19 and -1.5e19 overflows magnitude(linear).
        d.feed(DT, [1.5e19, 0.0, 0.0]);
        for x in [-1.5e19, 1.5e19, -1.5e19, 1.5e19, -1.5e19] {
            assert!(!d.feed(DT, [x, 0.0, 0.0]));
        }
    }
}
