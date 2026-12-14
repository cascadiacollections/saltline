//! Drone Trial rules v1: fixed arena, direct hits, no terrain or modifiers.
//! Call `step` once per simulation tick; pause by not calling it.
use crate::{
    ballistics::{Aabb, Shot},
    modifiers::Loadout,
    motion::{advance_projectile, translating_box_contact},
    rng::Pcg32,
    Vec2, DT, SHELL_RADIUS,
};

pub const RULES_VERSION: u32 = 1;
/// Points for one drone. The plate in the game says this number.
pub const HIT_POINTS: u32 = 25;
pub const ROUND_TICKS: u32 = 30 * 120;
pub const RELOAD_TICKS: u32 = 60;
pub const START_AMMO: u32 = 8;
const SPAWN_TICKS: u32 = 180;
const MAX_DRONES: usize = 4;
const WIDTH: f64 = 320.0;
const HEIGHT: f64 = 180.0;
const ORIGIN: Vec2 = Vec2::new(30.0, 15.0);
/// Spawn height, inclusive. Every height in this range is a legal drone.
pub const SPAWN_Y_MIN: f64 = 55.0;
pub const SPAWN_Y_MAX: f64 = 150.0;
/// Leftward speed, inclusive, world units per second.
pub const SPAWN_SPEED_MIN: f64 = 25.0;
pub const SPAWN_SPEED_MAX: f64 = 45.0;
/// Wind is uniform in `[-WIND_SPAN, WIND_SPAN)`.
pub const WIND_SPAN: f64 = 3.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Drone {
    pub id: u32,
    pub position: Vec2,
    pub velocity: Vec2,
}
impl Drone {
    fn bounds(&self) -> Aabb {
        Aabb::new(
            self.position.x - 5.0,
            self.position.y - 3.0,
            self.position.x + 5.0,
            self.position.y + 3.0,
        )
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Projectile {
    pub id: u32,
    pub position: Vec2,
    pub velocity: Vec2,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FireResult {
    Fired,
    Reloading,
    Empty,
    Finished,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Spawned(u32),
    Fired(u32),
    Hit {
        projectile: u32,
        drone: u32,
    },
    Escaped(u32),
    /// The shell left the arena. `read` is the correction.
    Missed {
        projectile: u32,
        read: TrialMiss,
    },
    Finished,
}
/// Where a missed shell was, relative to the nearest drone still in the air.
/// A player who can read this can tell a fair shot from a miss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrialMiss {
    /// Fell short of the drone.
    Short,
    /// Flew past the drone.
    Long,
    /// Reached the drone's line and was above it.
    High,
    /// Reached the drone's line and was below it.
    Low,
}
impl TrialMiss {
    pub fn word(self) -> &'static str {
        match self {
            Self::Short => "SHORT",
            Self::Long => "LONG",
            Self::High => "HIGH",
            Self::Low => "LOW",
        }
    }
}
#[derive(Clone, Debug)]
pub struct Trial {
    tick: u32,
    ammo: u32,
    score: u32,
    ready_tick: u32,
    next_drone: u32,
    next_projectile: u32,
    wind: f64,
    rng: Pcg32,
    drones: Vec<Drone>,
    projectiles: Vec<Projectile>,
    events: Vec<Event>,
}
impl Trial {
    pub fn new(seed: u64) -> Self {
        let mut rng = Pcg32::new(seed);
        let wind = rng.signed(WIND_SPAN);
        Self {
            tick: 0,
            ammo: START_AMMO,
            score: 0,
            ready_tick: 0,
            next_drone: 0,
            next_projectile: 0,
            wind,
            rng,
            drones: Vec::new(),
            projectiles: Vec::new(),
            events: Vec::new(),
        }
    }
    /// Hash all simulation state; presentation event queues are excluded.
    pub fn state_hash(&self) -> u64 {
        let mut h = crate::replay::Hasher::new();
        h.write_u32(RULES_VERSION);
        for v in [
            self.tick,
            self.ammo,
            self.score,
            self.ready_tick,
            self.next_drone,
            self.next_projectile,
        ] {
            h.write_u32(v);
        }
        h.write_f64(self.wind);
        let (state, stream) = self.rng.state_words();
        h.write_u64(state);
        h.write_u64(stream);
        h.write_usize(self.drones.len());
        for d in &self.drones {
            h.write_u32(d.id);
            for v in [d.position.x, d.position.y, d.velocity.x, d.velocity.y] {
                h.write_f64(v);
            }
        }
        h.write_usize(self.projectiles.len());
        for p in &self.projectiles {
            h.write_u32(p.id);
            for v in [p.position.x, p.position.y, p.velocity.x, p.velocity.y] {
                h.write_f64(v);
            }
        }
        h.finish()
    }
    pub fn tick(&self) -> u32 {
        self.tick
    }
    pub fn ammo(&self) -> u32 {
        self.ammo
    }
    /// Remaining reload duration in ticks; zero means ready.
    pub fn reload_ticks_remaining(&self) -> u32 {
        self.ready_tick.saturating_sub(self.tick)
    }
    pub fn score(&self) -> u32 {
        self.score
    }
    pub fn wind(&self) -> f64 {
        self.wind
    }
    pub fn finished(&self) -> bool {
        self.tick >= ROUND_TICKS
    }
    pub fn drones(&self) -> &[Drone] {
        &self.drones
    }
    pub fn projectiles(&self) -> &[Projectile] {
        &self.projectiles
    }
    /// Drain presentation events regularly; events never influence simulation.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }
    /// Fire before stepping tick N. Rejected input has no state effect.
    pub fn fire(&mut self, shot: Shot) -> FireResult {
        if self.finished() {
            return FireResult::Finished;
        }
        if self.ammo == 0 {
            return FireResult::Empty;
        }
        if self.tick < self.ready_tick {
            return FireResult::Reloading;
        }
        let loadout = Loadout::default();
        let velocity = shot.quantized(&loadout).velocity(&loadout);
        let id = self.next_projectile;
        self.next_projectile += 1;
        self.projectiles.push(Projectile {
            id,
            position: ORIGIN,
            velocity,
        });
        self.events.push(Event::Fired(id));
        self.ammo -= 1;
        self.ready_tick = self.tick + RELOAD_TICKS;
        FireResult::Fired
    }
    pub fn step(&mut self) {
        if self.finished() {
            return;
        }
        if self.tick.is_multiple_of(SPAWN_TICKS) && self.drones.len() < MAX_DRONES {
            let id = self.next_drone;
            self.next_drone += 1;
            self.drones.push(Drone {
                id,
                position: Vec2::new(WIDTH + 5.0, self.rng.range_f64(SPAWN_Y_MIN, SPAWN_Y_MAX)),
                velocity: Vec2::new(-self.rng.range_f64(SPAWN_SPEED_MIN, SPAWN_SPEED_MAX), 0.0),
            });
            self.events.push(Event::Spawned(id));
        }
        // Resolve globally by contact time; IDs break exact ties reproducibly.
        let mut contacts = Vec::new();
        for p in &mut self.projectiles {
            let before = p.position;
            advance_projectile(&mut p.position, &mut p.velocity, self.wind);
            for d in &self.drones {
                let delta = Vec2::new(d.velocity.x * DT, d.velocity.y * DT);
                if let Some(t) =
                    translating_box_contact(before, p.position, d.bounds(), delta, SHELL_RADIUS)
                {
                    contacts.push((t, p.id, d.id));
                }
            }
        }
        contacts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let mut hit_shells = Vec::new();
        let mut hit_drones = Vec::new();
        for (_, projectile, drone) in contacts {
            if hit_shells.contains(&projectile) || hit_drones.contains(&drone) {
                continue;
            }
            hit_shells.push(projectile);
            hit_drones.push(drone);
            self.score += HIT_POINTS;
            self.events.push(Event::Hit { projectile, drone });
        }
        let misses: Vec<_> = self
            .projectiles
            .iter()
            .filter(|p| !hit_shells.contains(&p.id))
            .filter(|p| {
                p.position.x < 0.0
                    || p.position.x > WIDTH
                    || p.position.y < 0.0
                    || p.position.y > HEIGHT
            })
            .map(|p| (p.id, miss_read(p.position, &self.drones)))
            .collect();
        for (projectile, read) in misses {
            self.events.push(Event::Missed { projectile, read });
        }
        self.projectiles.retain(|p| {
            if hit_shells.contains(&p.id) {
                return false;
            }
            p.position.x >= 0.0
                && p.position.x <= WIDTH
                && p.position.y >= 0.0
                && p.position.y <= HEIGHT
        });
        self.drones.retain_mut(|d| {
            if hit_drones.contains(&d.id) {
                return false;
            }
            d.position.x += d.velocity.x * DT;
            d.position.y += d.velocity.y * DT;
            if d.position.x < -5.0 {
                self.events.push(Event::Escaped(d.id));
                return false;
            }
            true
        });
        self.tick += 1;
        if self.finished() {
            self.projectiles.clear();
            self.events.push(Event::Finished);
        }
    }
}

/// The correction for a shell that left the arena at `shell`.
///
/// Within 12 units of a drone's x the miss is vertical. Otherwise it is
/// short or long of that drone. With no drone left, the edge it left by
/// is the word.
pub fn miss_read(shell: Vec2, drones: &[Drone]) -> TrialMiss {
    let Some(drone) = drones.iter().min_by(|a, b| {
        (a.position.x - shell.x)
            .abs()
            .total_cmp(&(b.position.x - shell.x).abs())
    }) else {
        return if shell.y > HEIGHT {
            TrialMiss::High
        } else if shell.y < 0.0 {
            TrialMiss::Low
        } else if shell.x > WIDTH {
            TrialMiss::Long
        } else {
            TrialMiss::Short
        };
    };
    if (shell.x - drone.position.x).abs() <= 12.0 {
        if shell.y >= drone.position.y {
            TrialMiss::High
        } else {
            TrialMiss::Low
        }
    } else if shell.x < drone.position.x {
        TrialMiss::Short
    } else {
        TrialMiss::Long
    }
}

/// Whether `shot`, fired `delay` ticks after the drone appears, hits it.
///
/// One drone, one shell, the round's wind. The same integrator and the same
/// swept box as [`Trial::step`]. `delay` of 0 fires on the spawn tick.
pub fn shot_hits(wind: f64, spawn_y: f64, speed: f64, delay: u32, shot: Shot) -> bool {
    let mut drone = Drone {
        id: 0,
        position: Vec2::new(WIDTH + 5.0, spawn_y),
        velocity: Vec2::new(-speed, 0.0),
    };
    for _ in 0..delay {
        drone.position.x += drone.velocity.x * DT;
        if drone.position.x < -5.0 {
            return false;
        }
    }
    let shot = shot.quantized(&Loadout::default());
    let mut velocity = shot.velocity(&Loadout::default());
    let mut position = ORIGIN;
    for _ in 0..720 {
        let before = position;
        advance_projectile(&mut position, &mut velocity, wind);
        let delta = Vec2::new(drone.velocity.x * DT, 0.0);
        if translating_box_contact(before, position, drone.bounds(), delta, SHELL_RADIUS).is_some()
        {
            return true;
        }
        let alive =
            position.x >= 0.0 && position.x <= WIDTH && position.y >= 0.0 && position.y <= HEIGHT;
        if !alive {
            return false;
        }
        drone.position.x += delta.x;
        if drone.position.x < -5.0 {
            return false;
        }
    }
    false
}

/// A dialable shot that hits this spawn, if one exists.
///
/// Angle and power are on the 10-tick grid the trial actually aims with.
/// The search aims a closed-form shell at the drone, then checks that shot
/// and its grid neighbours in the real integrator.
pub fn legal_intercept(wind: f64, spawn_y: f64, speed: f64) -> Option<(Shot, u32)> {
    for delay in (0..960).step_by(24) {
        let born = WIDTH + 5.0 - speed * DT * delay as f64;
        if born < 40.0 {
            break;
        }
        for flight in (20..360).step_by(10) {
            let moved = delay as f64 + flight as f64 - 1.0;
            let x = WIDTH + 5.0 - speed * DT * moved;
            if !(20.0..WIDTH).contains(&x) {
                continue;
            }
            let n = flight as f64;
            let half = n * (n + 1.0) / 2.0;
            let vx = (x - ORIGIN.x - wind * DT * DT * half) / (DT * n);
            let vy = (spawn_y - ORIGIN.y + crate::GRAVITY * DT * DT * half) / (DT * n);
            if vx <= 0.0 {
                continue;
            }
            let aim = crate::dmath::angle_ticks_from_dir(vx, vy);
            let aim = ((aim + 5) / 10) * 10;
            let speed_v = (vx * vx + vy * vy).sqrt();
            let t = ((speed_v - crate::POWER_MIN) / (crate::POWER_MAX - crate::POWER_MIN))
                .clamp(0.0, 1.0);
            let power = ((t * crate::POWER_TICKS_MAX as f64).round() as i32 + 5) / 10 * 10;
            for (da, dp) in [(0, 0), (10, 0), (-10, 0), (0, 10), (0, -10)] {
                let shot = Shot::new(
                    (aim + da).clamp(0, crate::dmath::MAX_ANGLE_TICKS),
                    (power + dp).clamp(0, crate::POWER_TICKS_MAX),
                );
                if shot_hits(wind, spawn_y, speed, delay, shot) {
                    return Some((shot, delay));
                }
            }
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FireCommand {
    pub tick: u32,
    pub shot: Shot,
}
#[derive(Clone, Debug)]
pub struct Replay {
    pub rules_version: u32,
    pub seed: u64,
    pub commands: Vec<FireCommand>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayError {
    UnsupportedRules,
    InvalidTickOrder,
    InvalidFormat,
    TooLarge,
}
impl Replay {
    /// Commands in the same tick run in recorded order, including rejected fires.
    pub fn play(&self) -> Result<Trial, ReplayError> {
        self.validate()?;
        let mut trial = Trial::new(self.seed);
        let mut commands = self.commands.iter().peekable();
        while !trial.finished() {
            while let Some(c) = commands.next_if(|c| c.tick == trial.tick) {
                trial.fire(c.shot);
            }
            trial.step();
        }
        Ok(trial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reload_ammo_and_expiry_boundaries() {
        let mut t = Trial::new(1);
        for _ in 0..START_AMMO {
            assert_eq!(t.fire(Shot::new(900, 500)), FireResult::Fired);
            assert_eq!(t.reload_ticks_remaining(), RELOAD_TICKS);
            assert_eq!(
                t.fire(Shot::default()),
                if t.ammo == 0 {
                    FireResult::Empty
                } else {
                    FireResult::Reloading
                }
            );
            for _ in 0..RELOAD_TICKS {
                assert!(t.reload_ticks_remaining() > 0);
                t.step();
            }
        }
        assert_eq!(t.fire(Shot::default()), FireResult::Empty);
        while t.tick < ROUND_TICKS - 1 {
            t.step();
        }
        assert!(!t.finished());
        t.step();
        assert!(t.finished());
        assert_eq!(t.fire(Shot::default()), FireResult::Finished);
        t.take_events();
        t.step();
        assert!(t.take_events().is_empty());
        assert_eq!(t.tick, ROUND_TICKS);
    }
    #[test]
    fn nearest_hit_wins_regardless_of_target_order() {
        let mut t = Trial::new(1);
        t.tick = 1;
        t.wind = 0.0;
        t.drones = vec![
            Drone {
                id: 0,
                position: Vec2::new(25.0, 10.0),
                velocity: Vec2::default(),
            },
            Drone {
                id: 1,
                position: Vec2::new(15.0, 10.0),
                velocity: Vec2::default(),
            },
        ];
        t.projectiles.push(Projectile {
            id: 0,
            position: Vec2::new(0.0, 10.0),
            velocity: Vec2::new(3600.0, 0.0),
        });
        t.step();
        assert_eq!(t.score(), 25);
        assert_eq!(t.drones()[0].id, 0);
        assert!(t.take_events().contains(&Event::Hit {
            projectile: 0,
            drone: 1
        }));
    }
    #[test]
    fn two_shells_cannot_score_the_same_drone_twice() {
        let mut t = Trial::new(1);
        t.tick = 1;
        t.wind = 0.0;
        t.drones = vec![Drone {
            id: 0,
            position: Vec2::new(15.0, 10.0),
            velocity: Vec2::default(),
        }];
        // ID 1 reaches the drone earlier despite appearing second in storage.
        t.projectiles = vec![
            Projectile {
                id: 0,
                position: Vec2::new(0.0, 10.0),
                velocity: Vec2::new(2400.0, 0.0),
            },
            Projectile {
                id: 1,
                position: Vec2::new(5.0, 10.0),
                velocity: Vec2::new(2400.0, 0.0),
            },
        ];
        t.step();
        assert_eq!(t.score(), 25);
        assert!(t.drones().is_empty());
        assert_eq!(t.projectiles()[0].id, 0);
        assert!(t.take_events().contains(&Event::Hit {
            projectile: 1,
            drone: 0
        }));
    }

    #[test]
    fn moving_drone_crossing_shell_is_detected() {
        let mut t = Trial::new(1);
        t.tick = 1;
        t.wind = 0.0;
        t.drones = vec![Drone {
            id: 0,
            position: Vec2::new(0.0, 10.0),
            velocity: Vec2::new(2400.0, 0.0),
        }];
        t.projectiles = vec![Projectile {
            id: 0,
            position: Vec2::new(10.0, 10.0),
            velocity: Vec2::default(),
        }];
        t.step();
        assert_eq!(t.score(), 25);
        assert!(t.projectiles().is_empty());
        assert!(t.drones().is_empty());
    }

    #[test]
    fn live_execution_and_replay_agree() {
        let commands: Vec<_> = (0..START_AMMO)
            .map(|i| FireCommand {
                tick: i * 180,
                shot: Shot::new(900, 600),
            })
            .collect();
        let mut live = Trial::new(42);
        for tick in 0..ROUND_TICKS {
            for c in commands.iter().filter(|c| c.tick == tick) {
                live.fire(c.shot);
            }
            live.step();
            assert!(live.drones.len() <= MAX_DRONES);
            assert!(live.projectiles.len() <= START_AMMO as usize);
        }
        let mut replay = Replay {
            rules_version: RULES_VERSION,
            seed: 42,
            commands,
        }
        .play()
        .unwrap();
        assert_eq!(live.score, replay.score);
        assert_eq!(live.ammo, replay.ammo);
        assert_eq!(live.drones, replay.drones);
        assert_eq!(live.projectiles, replay.projectiles);
        assert_eq!(live.take_events(), replay.take_events());
        assert_eq!(live.rng.next_u32(), replay.rng.next_u32());
    }
    #[test]
    fn replay_rejects_unknown_rules_and_bad_ticks() {
        let mut r = Replay {
            rules_version: 99,
            seed: 1,
            commands: vec![],
        };
        assert!(matches!(r.play(), Err(ReplayError::UnsupportedRules)));
        r.rules_version = RULES_VERSION;
        r.commands.push(FireCommand {
            tick: ROUND_TICKS,
            shot: Shot::default(),
        });
        assert!(matches!(r.play(), Err(ReplayError::InvalidTickOrder)));
    }

    #[test]
    fn the_shot_the_search_names_does_hit() {
        let (shot, delay) = legal_intercept(0.0, 80.0, 30.0).expect("a legal shot");
        assert!(shot_hits(0.0, 80.0, 30.0, delay, shot));
    }

    #[test]
    fn a_miss_above_the_drone_reads_high_and_a_short_fall_reads_short() {
        let drone = Drone {
            id: 0,
            position: Vec2::new(120.0, 80.0),
            velocity: Vec2::default(),
        };
        let drones = [drone];
        assert_eq!(miss_read(Vec2::new(120.0, 140.0), &drones), TrialMiss::High);
        assert_eq!(miss_read(Vec2::new(120.0, 40.0), &drones), TrialMiss::Low);
        assert_eq!(miss_read(Vec2::new(40.0, 80.0), &drones), TrialMiss::Short);
        assert_eq!(miss_read(Vec2::new(200.0, 80.0), &drones), TrialMiss::Long);
        assert_eq!(TrialMiss::Short.word(), "SHORT");
    }

    #[test]
    fn every_spawn_in_the_box_can_be_hit_by_a_legal_shot() {
        let heights = [SPAWN_Y_MIN, 80.0, 110.0, 140.0, SPAWN_Y_MAX];
        let speeds = [SPAWN_SPEED_MIN, 35.0, SPAWN_SPEED_MAX];
        let winds = [-WIND_SPAN + 0.05, 0.0, WIND_SPAN - 0.05];
        for y in heights {
            for speed in speeds {
                for wind in winds {
                    assert!(
                        legal_intercept(wind, y, speed).is_some(),
                        "no legal shot for wind {wind} height {y} speed {speed}"
                    );
                }
            }
        }
    }

    #[test]
    fn spawned_drones_stay_inside_the_certified_box() {
        for seed in [1u64, 42, 20_000, 0xC0FFEE] {
            let mut t = Trial::new(seed);
            assert!(t.wind > -WIND_SPAN && t.wind < WIND_SPAN);
            let mut seen = 0;
            while !t.finished() {
                t.step();
                for d in t.drones() {
                    if d.position.x > WIDTH {
                        seen += 1;
                        assert!((SPAWN_Y_MIN..=SPAWN_Y_MAX).contains(&d.position.y));
                        let speed = -d.velocity.x;
                        assert!((SPAWN_SPEED_MIN..=SPAWN_SPEED_MAX).contains(&speed));
                    }
                }
                // Only count the spawn tick, when x is still past the edge.
                t.drones.clear();
            }
            assert!(seen > 0, "seed {seed} spawned nothing");
        }
    }
}
