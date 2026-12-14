# Salt Line roadmap

Living play notes for a youth-casual release. The mechanics spec stays in
[`design/DESIGN.md`](../../design/DESIGN.md). This file is the order of work
that makes a session more fun and the build closer to something Kevin can
ship. Update it when a round lands: mark the item done, and say what the
next one is.

Audience: kids and anyone playing in short bursts, on a phone, with no
account. No gore, ads, purchases, or online profile. A session should end
because the player chose "one more," not because the game ran them out of
reasons to care.

## Pillars

1. **Kid-friendly.** Structures fall down. Nothing hurts a person. Words on
   screen are short, and a good shot is cheered.
2. **Short sessions.** A satisfying stretch is a handful of screens, not a
   commitment. The shell reserve is the clock, and it has to be readable.
3. **One more round.** The end of a screen, a band, or a run offers a clear
   reason to go again: a better tier, a streak, the same seed, today's run.

## What a session is today

A run walks an endless horizon. Each screen is one gun and one to three
structures. Shells start at 40. Clearing a screen refunds shells by how
many shots it took (3, 2, 1, or 0), then a draft of three modifiers every
four screens. The run ends when the reserve hits zero. Score is screens
cleared, and it stays hidden until the end. The corner shows shells and
the screen number.

Around that loop the game already has daily and typed seeds, a local
leaderboard, eight bundled challenges, hot-seat versus with an AI, a map
editor, replays, an attract demo, onboarding lines, pause, a crash-safe
save, haptics, and a Drone Trial prototype. Terrain, wind, and the draft
are the variety. Impact, collapse, shake, and a phone pulse are the feel.

The hole in the core loop was the refund. It is the strongest lever on how
long a run lasts, and until the clear plate it was invisible: the shell
counter jumped after the camera moved on, and every clear said the same
thing. A player could not tell a one-shot from a scrape, so the reason to
try the next screen was weak.

## Backlog

Size is scope, not a schedule. **S** is one module and tests, no change to
replay outcomes. **M** adds a mode, a save field, or a screen. **L** is a
new mode's content, new art, or anything that changes what a recorded run
does (a sim epoch).

Done items stay in the list so the order is still readable.

| Order | Item | Size | Why it earns the next session |
|---|---|---|---|
| 1 | **Clear plate** (round 1) | S | Name the refund tier and the shells it paid, with a fanfare on a one-shot. The player feels the economy on the first screen. |
| 2 | **Close-call marker** (this round) | S | After a miss, one word: SHORT, LONG, or CLOSE. The hole is already the exact mark. The word is the correction, coarser than Chalk Marks and wider than Salvage. |
| 3 | **One-band cup** | M | Four screens, then a result and a rematch on the same seed or the next. Endless runs are the long game. A cup is a complete session a kid can finish and immediately replay. Same sim, a shorter wrapper. |
| 4 | **Result-screen goals** | S | On the result, show best-on-this-seed (already stored) and a local one-shot streak best. No account, no server. "Beat 12" is a reason to press again. |
| 5 | **Reduced motion** | S | A Controls toggle that skips screen shake. Haptics already have a switch. The bitmap font and the sixteen-color roles stay; they are the readability, not a setting. |
| 6 | **Daily twist** | M | One seeded modifier or wind rule everyone shares that day, on top of the daily seed. Replayability without accounts. Must not change old replays: it is a new run rule, versioned, or it is presentation only. |
| 7 | **Supply-screen cheer** | S | A Scavenger Rites supply screen grants shells with no plate. Same idea as the clear plate, for the screen that is a gift. |
| 8 | **Drone Trial as a real mode** | L | The prototype is aimed, timed, and scored, and it is the most immediately readable "shoot the things" mode for a kid. It is not release-ready: reachability is uncertified, scores are not on the board, and the plan in `design/DRONE_TRIAL_PLAN.md` still wants playtesting before more art. Do this after the artillery loop cheers its own shots. |

Not in this list on purpose: ads, purchases, accounts, live ops, gore, and
a second currency. Also not here: retuning the refund table. The batch
numbers in DESIGN §1 say a careful player already lasts a long time. Show
the table before changing it.

## This round

**Close-call marker.** A whiff gets one word on the frame the crater
appears: SHORT, LONG, or CLOSE. CLOSE is within 40 units of the nearest
standing target (the minimum gap between targets) and does not say which
side. Outside that, the word is the direction. A shell that strikes a
structure, or brings one down, gets no word: the building already answered.
The word stays until the next shell leaves.

It is not a second Chalk Mark. Chalk Marks still paints the exact landing,
and Salvage still refunds inside 30. The always-on read is coarser than
both, so those picks still pay.

Measured on seed `0xC0FFEE`: one power step (5 ticks) short of a hit lands
about 50 units short of the target and reads SHORT. A one-quantum angle
nudge the other way still hits the structure and gets no word. The close
band stays at 40, so that 50-unit miss still says which way to correct.

Measured and left alone: a fire key starts the shell on that same tick
(`firing_replays_the_shot`). Input-to-sim is one `process` call. The flight
the player watches is a replay of a shot that already resolved, so a
tighter input path would not move the hole. The miss word is tied to the
impact, not to the 0.34s settle after it.

Round 1's clear plate is on the branch under this one. Nothing in a
replay's outcome changes. `SIM_EPOCH` stays 6.

## Production checklist

Already in the game:

- [x] Pause, and pause that survives losing focus or the app being backgrounded
- [x] Resume a run, a match, and a map draft after a kill, with a flushed rename
- [x] Local save: settings, leaderboard, challenge bests, lessons. A newer file is not overwritten by an older build
- [x] Volume, mute, title-music toggle, haptics toggle, touch-aim and arc-hint choices, rebinding
- [x] Onboarding lines that go away once demonstrated
- [x] No accounts, ads, or purchases. Full game is free in the full edition
- [x] Crash hook and a report the next launch can show
- [x] iPhone safe area: camera hole and the home indicator are letterboxed
- [x] Determinism and replay tests, including cross-platform digests
- [x] Headless tests for the sim and the presentation, no engine required

Still open for a store build:

- [ ] Privacy nutrition labels and an iOS privacy manifest. The game stores
      everything on device and phones home to nothing; the store listing
      still has to say so
- [ ] Age rating questionnaire (youth, no unrestricted web, no commerce)
- [ ] Reduced-motion toggle (backlog 5). Haptics and mute already cover the
      other two sensory switches
- [ ] A playtest pass on an iPhone: the clear plate, the miss word, the
      fanfare, and haptics, at the real size. The logical buffer is what
      the tests draw
- [ ] Drone Trial either finished to the plan's gates or left out of the
      build that is called finished
- [ ] TestFlight is wired to `main`. A merge deploys. This checklist is not
      a request to tag or upload

## Next rounds

1. **One-band cup.** Four screens, a grade, rematch. The clear plate and
   the miss word are the per-shot beat. The cup is the session a kid can
   finish.
2. **Result-screen goals.** Best on this seed and best one-shot streak,
   local only, so the cup and the endless run both end on a number the
   player can beat.
3. **Reduced motion.** A Controls toggle that skips the landing shake.
   Haptics and mute already exist. Do this before calling the build
   finished for a phone a kid holds.
