//! Haptics: what the player feels through the phone.
//!
//! A pulse follows a sound, so it needs no state of its own and cannot
//! disagree with what is heard: [`Haptic::of`] names the pulse for a
//! [`Sound`], and [`Game::play`](crate::app::Game) sends it with the sound
//! as [`Effect::Pulse`](crate::app::Effect). The attract demo and a replay
//! being watched are not felt: nobody is holding the gun. Mute does not
//! silence it; VIBRATION in Controls does.
//!
//! Pulses are effects, never sim state: they touch neither a replay nor the
//! epoch.

use crate::app::Sound;

/// A pulse the player feels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Haptic {
    /// The gun fired: the recoil.
    Fire,
    /// A shell landed in the ground.
    Terrain,
    /// A shell hit a structure.
    Structure,
    /// A shell bounced: a tap.
    Ricochet,
    /// A fuse burst the shell in the air.
    Airburst,
    /// A structure came down: the heaviest pulse.
    Collapse,
    /// A versus shell reached the other gun.
    Hit,
    /// A versus round or match won.
    Win,
}

/// How long and how hard a [`Haptic`] is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pulse {
    /// Length in milliseconds.
    pub ms: i32,
    /// Strength, 0 to 1: the phone's amplitude.
    pub strength: f32,
}

impl Haptic {
    /// Every pulse, for tests.
    pub const ALL: [Haptic; 8] = [
        Self::Fire,
        Self::Terrain,
        Self::Structure,
        Self::Ricochet,
        Self::Airburst,
        Self::Collapse,
        Self::Hit,
        Self::Win,
    ];

    /// The pulse that goes with a sound, if it has one. Menus, drafts, the
    /// low-shell warning, the shell's whistle and the music have none.
    pub fn of(sound: Sound) -> Option<Haptic> {
        match sound {
            Sound::Fire => Some(Self::Fire),
            Sound::Terrain => Some(Self::Terrain),
            Sound::Structure => Some(Self::Structure),
            Sound::Ricochet => Some(Self::Ricochet),
            Sound::Airburst => Some(Self::Airburst),
            Sound::Collapse => Some(Self::Collapse),
            Sound::Hit => Some(Self::Hit),
            Sound::Win => Some(Self::Win),
            Sound::Flight | Sound::Draft | Sound::LowShell | Sound::Ui | Sound::Title => None,
        }
    }

    pub fn pulse(self) -> Pulse {
        let (ms, strength) = match self {
            Self::Fire => (60, 0.9),
            Self::Terrain => (80, 0.5),
            Self::Structure => (120, 0.8),
            Self::Ricochet => (25, 0.4),
            Self::Airburst => (70, 0.7),
            Self::Collapse => (300, 1.0),
            Self::Hit => (150, 0.9),
            Self::Win => (160, 0.6),
        };
        Pulse { ms, strength }
    }
}

/// The stronger of two pulses, for a frame that asks for more than one: a
/// new pulse cuts the last one off, so only one is sent.
pub fn stronger(a: Option<Haptic>, b: Haptic) -> Haptic {
    match a {
        Some(a) if a.pulse().strength >= b.pulse().strength => a,
        _ => b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_is_felt_or_deliberately_not() {
        let felt: Vec<Sound> = Sound::ALL
            .into_iter()
            .filter(|s| Haptic::of(*s).is_some())
            .collect();
        assert_eq!(
            felt,
            vec![
                Sound::Fire,
                Sound::Terrain,
                Sound::Structure,
                Sound::Ricochet,
                Sound::Airburst,
                Sound::Collapse,
                Sound::Hit,
                Sound::Win,
            ]
        );
    }

    #[test]
    fn pulses_are_short_and_within_range() {
        for h in Haptic::ALL {
            let p = h.pulse();
            assert!((10..=400).contains(&p.ms), "{h:?}");
            assert!(p.strength > 0.0 && p.strength <= 1.0, "{h:?}");
        }
    }

    #[test]
    fn a_frame_keeps_its_strongest_pulse() {
        assert_eq!(stronger(None, Haptic::Ricochet), Haptic::Ricochet);
        assert_eq!(
            stronger(Some(Haptic::Terrain), Haptic::Collapse),
            Haptic::Collapse
        );
        assert_eq!(
            stronger(Some(Haptic::Collapse), Haptic::Terrain),
            Haptic::Collapse
        );
    }
}
