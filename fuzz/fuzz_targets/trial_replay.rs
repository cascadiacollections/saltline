//! A Drone Trial replay is kept as text in `user://drone_trial.replay`
//! (`salt_line_sim::trial_replay`), a file a launch may find torn by a
//! crash, edited by hand, or written by a newer build. Reading it must never
//! panic or allocate without bound (the decoder holds the text to a size and
//! the commands to a count), and:
//!
//! - **What reads, writes back as itself.** A replay that decodes encodes
//!   to text that decodes to the same rules, seed and commands, and that
//!   text is a fixed point.
//! - **A replay that reads plays, the same way twice**: `play` never
//!   panics on any commands the decoder let through (shots anywhere on the
//!   dial or off it, a fire while reloading, many on one tick) and ends in
//!   the same state each time.
#![no_main]

use libfuzzer_sys::fuzz_target;
use salt_line_sim::trial::Replay;

fuzz_target!(|text: &str| {
    let Ok(replay) = Replay::decode(text) else {
        return;
    };
    let written = replay.encode().expect("a decoded replay encodes");
    let again = Replay::decode(&written).expect("its text decodes");
    assert_eq!(again.rules_version, replay.rules_version);
    assert_eq!(again.seed, replay.seed);
    assert_eq!(again.commands, replay.commands);
    assert_eq!(again.encode().unwrap(), written);
    let first = replay.play().expect("a decoded replay plays");
    let second = again.play().expect("and again");
    assert_eq!(first.state_hash(), second.state_hash());
});
