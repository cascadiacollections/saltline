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
| 2 | **Close-call marker** (round 2) | S | After a miss, one word: SHORT, LONG, or CLOSE. The hole is already the exact mark. The word is the correction, coarser than Chalk Marks and wider than Salvage. |
| 3 | **One-band cup** (round 3) | M | Four screens, then a grade and a rematch on the same seed or the next. Endless runs are the long game. A cup is a complete session a kid can finish and immediately replay. Same sim, a shorter wrapper. |
| 4 | **Cup best and the endless hook** (round 4) | S | Remember the best cup on this seed, and offer CUP on the out-of-shells screen. Dying in an endless run is the moment a four-screen rematch is obvious. |
| 5 | **Endless result line** (round 5) | S | On OUT OF SHELLS, the best screen count already stored for this seed, and the best one-shot streak on this device. One line. A number to beat before CUP or SAME SEED. |
| 6 | **Reduced motion** (round 6) | S | SHAKE off skips the landing shake. It takes the slot beside vibration. Idle demo moves up beside the last arc. No new row. |
| 7 | **Daily wind** (round 8) | S | The daily run adds a gust of one or two units, the same for everyone that day. The first band is otherwise calm, so the number is the wind on the opening shots. A typed seed is unchanged. Old logs carry no gust. |
| 8 | **Supply-screen cheer** (round 7) | S | A Scavenger Rites supply screen grants shells with no plate. Same idea as the clear plate, for the screen that is a gift. |
| 9 | **Drone Trial as a real mode** | L | Aimed, timed, and scored. Reachability of the spawn box is certified (round 10). Still not release-ready: no playtest on a phone, and no more art until that pass. |
| 10 | **Trial hit and best** (round 9) | S | A hit says HIT +25. The result names NEW BEST or BEST n, kept on this device, off the artillery board. A reason to play the round again. |
| 11 | **Trial reachability** (round 10) | S | Every height, speed, and wind the spawner can draw has a dialable shot that hits. A miss says SHORT, LONG, HIGH, or LOW. |
| 12 | **Gust certificate** (round 11) | S | Every band through the wind cap, under each daily gust, still has a shot. The gust stays applied after the gate. Nothing was unfair, so generation did not change. |
| 13 | **Play a replay's seed** (round 12) | S | A watched run, or a friend's code, ends on PLAY THIS SEED: the same world, now yours to try. Watching becomes "can I beat that?" DESIGN §9.4 had it queued as not built. |
| 14 | **QR CODE** (this round) | S | A replay's code as a QR symbol at its end. A child's phone often has no chat to send a code by; another phone's camera can read it off the screen. DESIGN §9.7 listed it as not built. |

Not in this list on purpose: ads, purchases, accounts, live ops, gore, and
a second currency. Also not here: retuning the refund table. The batch
numbers in DESIGN §1 say a careful player already lasts a long time. Show
the table before changing it.

## This round

**QR CODE.** The end of a replay offers QR CODE beside COPY CODE (`Q`
with keys): the replay's `SR…` code as a QR symbol over the whole screen,
for a friend's phone to scan, then PASTE CODE on theirs. Kids without a
chat app can now pass a replay across the table. Presentation only: the
sim, `SIM_EPOCH` (6) and the digests are unchanged. It adds one
crate to the shipped game, Project Nayuki's `qrcodegen` (MIT, no
dependencies of its own, in the credits).

Round 12 was **Play a replay's seed**: PLAY THIS SEED at a run replay's
end, a new run on the world just watched.

The roadmap had no other small item this round could ship without a
phone. The device pass below is still the next big step; it needs a
phone, and now includes scanning a QR CODE with a second phone.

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
- [x] Reduced-motion toggle. SHAKE off skips the landing shake. Haptics
      and mute cover the other sensory switches
- [ ] A playtest pass on an iPhone: the cup (four screens, the grade,
      same seed, next cup), the clear plate, the miss word, the supply
      plate, the daily gust, haptics, and a QR CODE scanned by a second
      phone (an iPhone and an Android one) and pasted there. The logical buffer is what
      the tests draw
- [x] Daily gust stays solvable through the wind cap (band 21), under
      each of −2, −1, +1, +2, including one stack of Ballast,
      Featherweight, or Storm Front. The bias stays outside generation
- [ ] Drone Trial either finished to the plan's gates or left out of the
      build that is called finished. Reachability of the spawn box is
      certified. A phone playtest is the gate still open
- [ ] TestFlight is wired to `main`. A merge deploys. This checklist is not
      a request to tag or upload

## Next rounds

1. **Device pass.** The plates, the cup, the daily gust, and a trial
   hit and miss, on an iPhone. That pass is what is left before the
   trial can be called finished. Not more art until then.
2. **Finish the trial, or leave it out** of a build that is called
   finished, from what that pass says about whether the drones are
   readable. The spawn box is certified; the phone is not.
3. **A felt hole the phone pass names.** Do not fold the gust into
   generation. The certificate says the post-gate add stays fair
   through the wind cap, and folding it would change dailies that
   already shipped.
