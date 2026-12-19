# Dual-build share-code codec

The game's share codes (`SL…` layouts, `SR…` replays) are built from the
integer codec in `crates/salt-line-sim/src/codec.rs`. This folder is a
second build of that codec: the same algorithms, compiled once with rustc
and once with [Rattle](https://github.com/anthropics/rattle) in proved
mode.

Nothing here is linked into the game. `cargo`, Godot and the fuzz targets
keep using `codec.rs` as before.

## What is proved

Rattle's Rust dialect (`#![dialect(Rust)]`) is ordinary Rust with overflow
and bad indices panicking. A proved build (`rattle-run --proved`) checks
the crate and refuses to emit an executable unless the program gets a
verdict. This crate's codec functions are marked `#[never_panics]`, so
the verdict says they do not panic, including on untrusted text
(`unbase32`, `unframe`, `candidates`).

The shared vectors in `src/vectors.rs` also assert decode/encode
round-trips (zigzag, Rice, base32, frame). Both compilers run those
asserts. A failed round-trip aborts the program; a passing proved run
has already shown the decoder cannot panic on the way.

`replay.rs` is the seed-plus-log reconstruction of a whole run. It calls
ballistics, terrain and the run state machine, which are outside Rattle's
current library and dialect, so it is not part of this proof.

## Layout

| Path | Role |
|---|---|
| `src/share.rs` | Dialect codec rustc compiles |
| `src/vectors.rs` | Deterministic vectors and the FNV-1a digest |
| `src/main.rs` | rustc harness: production `codec.rs` must match `share.rs`, then print the transcript |
| `rattle/` | Rattle crate: `codec.rt` (generated), the same vectors, proofs |
| `rattle/proofs/Lib.antt` | Default tactic |
| `rattle/proofs/Invariants.antt` | Loop invariants |

`tools/gen_rattle_codec.py` writes `codec.rt` and the Rattle copy of the
vectors from the rustc sources. Do not edit those two generated files by
hand.

## Running it

Needs Linux x86-64 with AVX2. Install a prebuilt Rattle toolchain, for
example [rattleup](https://github.com/mikamika06/rattleup) release
`rattle-3237c1496` (compiler SHA-256
`f33002fbf311d44a0c1d4df229dbcbed5bdb06e401a992fb12f615fdc35747e0`,
upstream commit `3237c1496bb7566637d2bacf51c67d8c984d4e56`):

```sh
# after rattle-run is on PATH
bash tools/rattle_codec_check.sh
```

The GitHub Actions workflow `rattle-codec.yml` does the same on
`ubuntu-24.04`. It checks that the generated Rattle sources match the
rustc dialect, then runs
[`KevinTCoughlin/rattle-action`](https://github.com/KevinTCoughlin/rattle-action)
(`v1.0.0`, commit `223ce5595babcc962ee82311b2f341d0f110c9a8`) with
`crate: verify/codec/rattle` and `rustc-crate: verify/codec`. That action
installs the same pinned rattleup archive, proves the crate, and fails if
the rustc and Rattle transcripts diverge.

Rattle is a research preview, not a security audit. A green proved build
is a checked verdict about this crate's MIR, not a claim about the rest
of the game.
