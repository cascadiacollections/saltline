# Frame benchmark baseline

Recorded 14 December 2026 with `cargo bench -p salt-line-godot --bench frame` (divan 0.1.21). `just bench` runs this after the sim benches.

These are the CPU costs of one frame's strip comparison, painting, and the copy into an upload buffer. The engine's texture upload is not in here; `strips` records that on a phone.

## Machine

- Linux 6.12.115+ x86_64, KVM guest
- CPU: Intel Xeon, family 6, model 207, stepping 2, 4 vCPUs at 2400 MHz. The guest's brand string is `Intel(R) Xeon(R) Processor`
- Caches as the guest reports them: L1d 192 KiB, L1i 128 KiB, L2 8 MiB, L3 320 MiB
- Memory: 16 GiB (`MemTotal` 16,387,312 kB)
- rustc 1.99.0 (`b940084d7` 2026-09-28)

## Profile

Cargo's default `bench` profile: opt-level 3, debug assertions off. The workspace release profile's LTO and `codegen-units = 1` are not part of this profile, so these times are not the shipping binary. Each benchmark mutates one buffer on the current thread (`Bencher::bench_local`), which is how a frame runs.

## What was timed

`320` is the narrow internal buffer, 320×180 (230,400 bytes). `1560` is a detailed phone frame, 390×180 logical at 4×, so 1560×720 (4,492,800 bytes): the size `strips` measures uploads against.

| Benchmark | What one iteration does |
| --- | --- |
| `take_an_unchanged_strip` | Compare one middle strip the shadow already holds, every column |
| `take_a_shell_strip` | The same strip with 16 columns changed, compared only in that column-tile span |
| `fill_a_frame` | Fill the whole canvas with the sky colour |
| `blit_a_barrel` | Blit one 28×28 barrel frame. At 1560 the blit is the 4× source art |
| `copy_a_whole_frame` | Copy every row into the upload buffer (one slice) |
| `copy_a_strip` | Copy one full-width strip (15 rows at 320, 60 at 1560) |
| `copy_an_inset` | Copy one inset (64 columns at 320, 195 at 1560) out of the frame |

## Medians

On the 1560×720 frame, the shell compare is 1.302 µs against 5.161 µs for every column of the strip, and the inset copy is 1.277 µs against 6.92 µs for the whole strip. On the 320×180 buffer the two compares are both about 265 ns.

| Benchmark | 320×180 | 1560×720 |
| --- | ---: | ---: |
| `blit_a_barrel` | 1.344 µs | 5.502 µs |
| `copy_a_strip` | 127.7 ns | 6.92 µs |
| `copy_a_whole_frame` | 4.308 µs | 266.1 µs |
| `copy_an_inset` | 45.38 ns | 1.277 µs |
| `fill_a_frame` | 4.267 µs | 139.5 µs |
| `take_a_shell_strip` | 270.3 ns | 1.302 µs |
| `take_an_unchanged_strip` | 264.5 ns | 5.161 µs |

## Divan output

Timer precision was 22 ns. 100 samples, the divan default.

```
frame                       fastest       │ slowest       │ median        │ mean          │ samples │ iters
├─ blit_a_barrel                          │               │               │               │         │
│  ├─ 320                   1.334 µs      │ 21.1 µs       │ 1.344 µs      │ 1.544 µs      │ 100     │ 100
│  ╰─ 1560                  5.429 µs      │ 101.6 µs      │ 5.502 µs      │ 6.489 µs      │ 100     │ 100
├─ copy_a_strip                           │               │               │               │         │
│  ├─ 320                   123.7 ns      │ 4.759 µs      │ 127.7 ns      │ 174 ns        │ 100     │ 100
│  ╰─ 1560                  6.859 µs      │ 123.7 µs      │ 6.92 µs       │ 8.087 µs      │ 100     │ 100
├─ copy_a_whole_frame                     │               │               │               │         │
│  ├─ 320                   4.264 µs      │ 4.563 µs      │ 4.308 µs      │ 4.309 µs      │ 100     │ 100
│  ╰─ 1560                  265.4 µs      │ 1.849 ms      │ 266.1 µs      │ 287.7 µs      │ 100     │ 100
├─ copy_an_inset                          │               │               │               │         │
│  ├─ 320                   44.9 ns       │ 45.99 ns      │ 45.38 ns      │ 45.4 ns       │ 100     │ 6400
│  ╰─ 1560                  1.205 µs      │ 2.42 µs       │ 1.277 µs      │ 1.289 µs      │ 100     │ 100
├─ fill_a_frame                           │               │               │               │         │
│  ├─ 320                   4.099 µs      │ 7.133 µs      │ 4.267 µs      │ 4.491 µs      │ 100     │ 100
│  ╰─ 1560                  138 µs        │ 180.7 µs      │ 139.5 µs      │ 141.9 µs      │ 100     │ 100
├─ take_a_shell_strip                     │               │               │               │         │
│  ├─ 320                   268.6 ns      │ 473.3 ns      │ 270.3 ns      │ 272.9 ns      │ 100     │ 1600
│  ╰─ 1560                  1.283 µs      │ 4.205 µs      │ 1.302 µs      │ 1.363 µs      │ 100     │ 100
╰─ take_an_unchanged_strip                │               │               │               │         │
   ├─ 320                   262.8 ns      │ 449.4 ns      │ 264.5 ns      │ 266.4 ns      │ 100     │ 1600
   ╰─ 1560                  5.132 µs      │ 6.776 µs      │ 5.161 µs      │ 5.276 µs      │ 100     │ 100
```
