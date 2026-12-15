//! The run in progress is kept as a line in `user://run.txt`
//! (`salt_line_godot::resume`, DESIGN §9.6), which a launch reads whatever
//! it holds: torn by a crash, edited by hand, or written by another build.
//! The `replay` target builds logs from structured input; this one starts
//! from the text, the way a launch meets it. It must never panic, and:
//!
//! - **What parses writes back as itself**: a line that parses is written
//!   by `to_line` to a line that parses to the same run.
//! - **Another epoch is refused, never replayed**: a line of any epoch but
//!   this build's `SIM_EPOCH` is older or newer, not a run.
//! - **Deciding is total**: `judge` (offer, score or discard) and `sound`
//!   (which copy to trust) never panic, and `judge` only offers or scores a
//!   line that parses and is sound.
#![no_main]

use libfuzzer_sys::fuzz_target;
use salt_line_godot::resume::{judge, sound, Found, Saved, Stale};
use salt_line_sim::SIM_EPOCH;

fuzz_target!(|text: &str| {
    let is_sound = sound(text);
    match Saved::parse(text) {
        Ok(saved) => {
            assert_eq!(saved.epoch, SIM_EPOCH);
            assert!(is_sound, "a line that parses is a whole copy");
            let line = saved.to_line();
            assert_eq!(Saved::parse(&line), Ok(saved));
            assert_eq!(line.lines().count(), 1);
        }
        // Another build's line is whole, only not this build's to replay.
        Err(Stale::OlderVersion | Stale::NewerVersion) => assert!(is_sound),
        Err(_) => {}
    }
    match judge(Some(text)) {
        Found::Continue(saved) | Found::Finished(saved, _) => {
            assert_eq!(Saved::parse(text), Ok(saved));
        }
        Found::Nothing | Found::Discard(_) => {}
    }
});
