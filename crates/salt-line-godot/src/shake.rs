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
    time: f32,
    cooldown: f32,
    last_sign: i8,
    /// Times of reversals still inside the window.
    reversals: [f32; 8],
    reversal_len: usize,
}

impl Default for Detector {
    fn default() -> Self {
        Self {
            gravity: [0.0; 3],
            primed: false,
            time: 0.0,
            cooldown: 0.0,
            last_sign: 0,
            reversals: [0.0; 8],
            reversal_len: 0,
        }
    }
}

impl Detector {
    /// Advance by `dt` seconds with accelerometer sample `(x, y, z)` in
    /// m/s². Returns true once, on the sample that completes a shake.
    pub fn feed(&mut self, dt: f32, sample: [f32; 3]) -> bool {
        let dt = dt.max(0.0);
        self.time += dt;
        self.cooldown = (self.cooldown - dt).max(0.0);

        let mag = magnitude(sample);
        if mag < SENSOR_FLOOR {
            // No sensor, or a desktop reporting zeros: do not treat the
            // origin as gravity, and do not count reversals.
            return false;
        }

        if !self.primed {
            self.gravity = sample;
            self.primed = true;
            return false;
        }

        for i in 0..3 {
            self.gravity[i] = self.gravity[i] * (1.0 - GRAVITY_ALPHA) + sample[i] * GRAVITY_ALPHA;
        }
        let linear = [
            sample[0] - self.gravity[0],
            sample[1] - self.gravity[1],
            sample[2] - self.gravity[2],
        ];
        let lin_mag = magnitude(linear);
        if lin_mag < THRESHOLD {
            self.drop_old();
            return false;
        }

        let sign = dominant_sign(linear);
        if sign != 0 && self.last_sign != 0 && sign != self.last_sign {
            self.push_reversal(self.time);
        }
        if sign != 0 {
            self.last_sign = sign;
        }
        self.drop_old();

        if self.cooldown <= 0.0 && self.reversal_len as u32 >= MIN_REVERSALS {
            self.cooldown = COOLDOWN;
            self.reversal_len = 0;
            self.last_sign = 0;
            return true;
        }
        false
    }

    fn push_reversal(&mut self, t: f32) {
        if self.reversal_len < self.reversals.len() {
            self.reversals[self.reversal_len] = t;
            self.reversal_len += 1;
        } else {
            self.reversals.copy_within(1.., 0);
            self.reversals[self.reversals.len() - 1] = t;
        }
    }

    fn drop_old(&mut self) {
        let cutoff = self.time - WINDOW;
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

/// Sign of the axis with the largest absolute linear acceleration.
fn dominant_sign(v: [f32; 3]) -> i8 {
    let mut axis = 0;
    let mut best = v[0].abs();
    for (i, component) in v.iter().enumerate().skip(1) {
        if component.abs() > best {
            best = component.abs();
            axis = i;
        }
    }
    if v[axis] > 0.0 {
        1
    } else if v[axis] < 0.0 {
        -1
    } else {
        0
    }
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
}
