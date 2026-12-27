# Godot 4.9-dev1 trial

Salt Line's editor, CI and release exports stay on Godot **4.8**. This
trial builds and exports the same project against the official 4.9-dev1
Linux editor and export templates, then stops. It does not change
`tools/godot_templates.lock.json`, `GODOT_VERSION`, the stripped 4.8
templates, or the `api-4-7` feature.

4.9-dev1 is a development snapshot, published 23 Dec 2026 from commit
`1d0a6fe97e8e19781f4915dafa6f745f795ce73e`. It is not a bump.

## Measured on 24 Dec 2026

Cloud VM, official Linux editor and export templates, same Salt Line
commit, headless. `cargo test --locked --workspace` passed. Both exported
Linux binaries launched and wrote the same 1280×720 PNG (31,075 bytes,
SHA-256 `1b560a9e80443c3274ad50187e9ad7e13e4cd2a5cfcbc7c4578cef7d0f144a68`).
The `api-4-7` GDExtension loaded. No script error, deprecation, or
GDExtension failure appeared in the 4.9-dev1 import log that was not also
in the 4.8-stable log.

| | 4.8-stable official | 4.9-dev1 official | delta |
| --- | ---: | ---: | ---: |
| Linux export (engine + pck) | 81,006,936 B | 80,449,880 B | −557,056 B |
| `libsalt_line_godot.so` beside it | 7,638,328 B | 7,638,328 B | 0 |
| `linux_release.x86_64` template | 75,827,976 B | 75,270,920 B | −557,056 B |

The Linux export shrank by exactly the template binary's shrink, so the
embedded pack did not change size. Editors checked out as
`4.8.stable.official.6b1d9928d` and `4.9.dev1.official.1d0a6fe97`, matching
the lock.

No GDScript or gdext change was required for this headless pass.

## How to run it

Locally, with a release GDExtension already built
(`cargo build --release -p salt-line-godot`):

```sh
just godot-49-trial
# or: python3 tools/godot_4_9_trial.py run
```

That downloads the pinned 4.9-dev1 and 4.8-stable Linux editors and export
templates, checks their provenance against `SHA512-SUMS.txt`, runs
`cargo test --locked --workspace`, imports and exports Linux on both
versions, and writes `build/godot-4.9-trial/report.md`. The exports use
the official templates. This lane does not rebuild stripped templates.

In GitHub Actions, run the **godot-4.9-trial** workflow by hand. The
`godot_version` input defaults to `4.9-dev1` and must match the lock.
Pull requests do not run it, and it is not a required check. The job is
Linux-only.

```sh
python3 tools/godot_4_9_trial.py provenance
python3 tools/godot_4_9_trial.py check-patches /path/to/godot
```

## Provenance

`tools/godot_4_9_trial.lock.json` records the editor version, the engine
commit, and the SHA-512 of the official Linux editor and export templates
for both 4.9-dev1 and the 4.8-stable comparison.

`run` downloads `SHA512-SUMS.txt` from the matching `godotengine/godot-builds`
release and refuses the files unless the lock, the published sums, and the
downloaded bytes all agree. It then checks that `godot --version`,
`templates/version.txt`, and `linux_release.x86_64 --version` carry that
version and the commit's 9-character prefix.

The `4.9-dev1` tag is not on `godotengine/godot` (the snapshot is published
from godot-builds). Official builds report
`4.9.dev1.official.1d0a6fe97`.

## Engine patches against 4.9-dev1

Checked with `git apply --check` on commit `1d0a6fe97`. The shipping 4.8
patches are not edited here: a change would move the stripped-template
lock.

| Patch | 4.8-stable (`6b1d9928d`) | 4.9-dev1 (`1d0a6fe97`) |
| --- | --- | --- |
| `tools/godot_patches/0001-gles3-update-2d-textures-in-place.patch` | applies cleanly | applies cleanly (hunks offset; `texture_2d_update` still calls `texture_set_data`) |
| `tools/godot_patches/ios/0001-ios-gles-context-for-any-opengl3-driver.patch` | applies cleanly | **does not apply**. 4.9 replaced `GLOBAL_GET("rendering/renderer/rendering_method")` with `OS::get_singleton()->get_current_rendering_method()`. The patch still needs a rebase before a 4.9 stripped iOS build. Whether 4.9's current-method check already covers `--rendering-method` and the OpenGL fallback is unconfirmed on device. |
| `tools/godot_patches/ios/0002-ios-launch-arguments-per-device-model.patch` | applies cleanly | applies cleanly |

This Linux trial does not compile those patches. Official 4.9-dev1
templates are unpatched.

## What still needs a person

- A later preview or stable, if this snapshot is worth repeating. Follow
  "Bumping Godot" in `docs/godot-templates.md` only for a stable release.
- Android, iOS, Windows, and a stripped 4.9 template. This lane is Linux
  official templates only.
- An iOS check of `ios/0001` after that patch is rebased, on a Mac.
