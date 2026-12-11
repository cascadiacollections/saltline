# The stripped Godot engine

Salt Line draws every pixel in Rust and hands Godot a few textures, a sound
player and the input events. The official export templates carry the whole
engine anyway: 3D, physics, navigation, XR, Vulkan, the text shaping stack,
every image and audio codec. On Android that is a 71 MB library, deflated to
25 MB inside a 37 MB APK.

So the Android release APK ships a Godot engine built from the same source
tag without those parts. Everything else in the APK (the Java side, the
manifest, the resources) is the official template of the same Godot version;
only `lib/arm64-v8a/libgodot_android.so` is replaced.

| Release APK (arm64, 4.7.2) | Official template | Stripped engine |
| --- | ---: | ---: |
| APK | 36,685,396 B | 18,671,188 B (−49%) |
| `libgodot_android.so`, uncompressed | 71,114,944 B | 23,186,048 B (−67%) |
| `libgodot_android.so`, deflated in the APK | 25,072,330 B | 8,439,831 B |

That APK column is the download from when the native libraries were stored
deflated (the stripped `libgodot_android.so` is the 8,439,831 B row inside
the 18,671,188 B APK). Current release APKs store `.so` files uncompressed,
zip method "stored". Measured 29 November 2026, arm64-v8a only:
`libgodot_android.so` is 23,186,040 B stored and the APK is 42,963,851 B.
The uncompressed row above, 23,186,048 B, is the locked template file; the
copy stored in the APK is eight bytes shorter and has the same GNU build-id.

The APK figure also includes a smaller GDExtension: with gdext's lazy method
tables (below) `libsalt_line_godot.so` fell from 5.1 MB to 3.7 MB.

On the phone the saving is larger than the download. The template's
manifest sets `extractNativeLibs="true"`, so Android unpacks every library
next to the APK at install: about 36.7 + 71.1 + 5.1 + 1.4 = 114 MB installed
on the official template against 18.7 + 23.2 + 3.7 + 1.4 = 47 MB on the
stripped one (APK plus the unpacked `libgodot_android.so`,
`libsalt_line_godot.so` and `libc++_shared.so`; computed from the files, not
read off a phone). The APK term in that sum is the deflated-library download
from the table.

## What is left out, and why it is safe

`tools/godot_build_profile.json` is a Godot build profile: the SCons options
it sets are applied as if passed on the command line. `tools/godot_template.py`
adds how it is compiled: `target=template_release production=yes lto=full
optimize=size_extra debug_symbols=no`.

| Left out | Why Salt Line does not need it |
| --- | --- |
| `disable_3d`, `disable_physics_2d/3d`, `disable_navigation_2d/3d`, `disable_xr` | One `Node2D` draws textures; the sim (`salt-line-sim`) does its own ballistics. |
| `disable_advanced_gui` | No `Control` nodes; every button and plate is rastered in Rust. |
| `vulkan`, `d3d12`, `metal` | `rendering_method` is `gl_compatibility` on every platform (project.godot). |
| `module_text_server_*`, `module_freetype`, `module_msdfgen`, `brotli` | No Godot text is drawn (`font.rs` is a bitmap font). Godot falls back to its built-in dummy text server. |
| `module_svg`, `jpg`, `tga`, `bmp`, `hdr`, `dds`, `ktx`, `tinyexr`, `basis_universal`, `astcenc`, `etcpak`, `bcdec`, `betsy`, `cvtt` | Textures are PNG files imported lossless; the WebP module stays because lossless `.ctex` files may be WebP inside. |
| `ogg`, `vorbis`, `mp3`, `theora`, `interactive_music` | Every sound is a WAV (`AudioStreamWAV` is core). |
| `gltf`, `fbx`, `csg`, `gridmap`, `meshoptimizer`, `xatlas_unwrap`, `vhacd`, `lightmapper_rd`, `raycast`, `noise`, `visual_shader`, `navigation_*`, `godot_physics_*`, `jolt_physics`, `openxr`, `mobile_vr`, `webxr`, `camera` | 3D, physics, XR and editor-side tooling. |
| `enet`, `multiplayer`, `webrtc`, `websocket`, `upnp`, `jsonrpc`, `mbedtls`, `regex`, `zip`, `minizip` | No networking, no TLS, no regex, no zip packs. Core's own hashing still builds its few mbedtls files. |
| `objectdb_profiler`, `mono`, `accesskit` | Debugging, C#, screen readers (the game is a picture). |

Kept: GDScript (`godot/platform_services.gd` and the XDG Portals addon's
autoload run on every platform), WebP, and everything in core and the 2D
scene tree.

Also kept, deliberately: `deprecated` (the engine's compatibility code).
SConstruct reads that option before it applies a build profile, so a profile
cannot turn it off; a build with `"deprecated": false` in the profile came out
byte for byte identical to one without it. Turning it off would take a
command-line flag; it stays on, so engine APIs Godot marks deprecated still
exist for gdext and GDScript.

That rebuild also shows the build is reproducible on one machine: the same
inputs gave the same bytes.

Godot applies a profile's options without checking their names: an option a
future Godot renames would be silently ignored. `godot_template.py build`
checks every option in the profile against the source tree it is about to
build (SConstruct, the platforms' `detect.py`, the `modules/` directory) and
refuses an unknown one. The `deprecated` case above is the other trap: an
option SConstruct reads before the profile is applied. When bumping Godot,
compare the engine library's size or hash with and without a changed option.

### gdext and missing classes

godot-rust (gdext) normally looks up every engine method of every class it
generated bindings for when the library loads, and panics on the first one the
engine does not have. With `disable_3d` that is the first 3D class.
`crates/salt-line-godot/Cargo.toml` therefore enables gdext's
`lazy-function-tables`: a method is looked up on its first call. The costs:
each engine call borrows a `RefCell` around the table and does a hash lookup
(a few hundred calls a frame; nothing measurable next to the raster); the
table is not thread-safe, so no engine call may ever be made off the main
thread; and a call into a removed class would panic only when made.

That last one is covered at startup instead. `src/engine_classes.rs` lists
every engine class the game uses, and the library checks them all with
`ClassDB.class_exists` when it loads, failing at once with the missing names.
A unit test reads every `godot::classes::` path in the crate and fails if one
names a class that is not on the list, so a new engine dependency shows up in
review, next to the code that needs it.

## Adding something back

When the game starts using an engine class or format it did not use before
(a new node type, an OGG file, a `Label`, physics, a TLS request):

1. Add the class to `REQUIRED` in `crates/salt-line-godot/src/engine_classes.rs`
   (the unit test insists, for anything imported from `godot::classes`).
2. Find what provides it: a module under `modules/` in the Godot source, or
   one of the `disable_*` switches (the class's source directory tells you:
   `scene/3d`, `scene/gui` advanced controls, `servers/physics_2d`, ...).
3. Delete that line from `tools/godot_build_profile.json` (or set it to
   `true`). The profile is canonicalised before hashing, so formatting does
   not matter, but any real change gives a new key.
4. `just godot-template` and `just android-release` to try it on a phone.
5. Stage, publish and promote the new build ("Changing the engine", below).
   Change the profile in a copy that `NEXT` names, not in place.

A class the engine does not have stops the game at startup with
`this Godot engine build lacks classes Salt Line uses: ...` in `adb logcat`,
or, from GDScript, a parse error naming the class.

## Patches

`tools/godot_patches/*.patch` are changes to the Godot source itself,
applied in name order. They are part of the key: a new or changed patch is
a new engine, published and pinned like any other. A patch that no longer
applies fails the build. CI applies them to a fresh clone
(`build-godot-template`'s `patches` input); `godot_template.py build`
applies them to the cached source for the length of the build and takes
them off again, so that tree is the tag before and after.

A new or changed patch is staged like any other engine change ("Changing
the engine"): `NEXT` names a copy of this directory with the change.

Each patch says at its top what it does and why. There is one:

| Patch | What it does |
| --- | --- |
| `0001-gles3-update-2d-textures-in-place` | `RenderingServer.texture_2d_update()` writes into the texture's storage (`glTexSubImage2D`) instead of giving it new storage on every call (`glTexImage2D`). The frame's strips, insets and layers go up through that call. On a Galaxy A16 the strip pass went from 0.50 to 0.43 ms a frame (NOTES §11, "The engine's upload, patched"). |

`tools/godot_patches/<platform>/*.patch` are for one platform's engine
only. `patches()` and CI's `patches` input do not look in the folders, so
the Android key and the Android build never see them, and a change to one
moves only that platform's key. `scons_release(..., platform=...)` applies
them on top of the shared patches and takes them off first. Only `ios/`
exists; `build-ios` applies it, and the iOS key hashes it.

| Patch | What it does |
| --- | --- |
| `ios/0001-ios-gles-context-for-any-opengl3-driver` | `GDTOpenGLLayer` creates its GL ES context whenever the opengl3 driver runs. Godot 4.7.2 created it only when the `rendering_method` setting read `gl_compatibility`, so `--rendering-method gl_compatibility` and `rendering_device/fallback_to_opengl3` crashed on a nil context (`docs/profiling-ios.md`). |
| `ios/0002-ios-launch-arguments-per-device-model` | Info.plist `godot_cmdline_models` maps a device model (`hw.machine`) to launch arguments for that model. They go before the launch arguments, so `ios-launch`/`ios-bench` still choose the renderer. The iOS preset uses it to start Compatibility on the iPhone SE (2nd and 3rd generation); `docs/profiling-ios.md`. |

Only the stripped Android engine carries them, and the Linux engine the
`engine-validation` workflow compares replays on. Every other platform, and
an Android export that falls back to the official engine, runs unpatched
Godot, so a patch must only make something faster, never change what the
game sees. A patch worth keeping is worth sending upstream; drop it here
when a Godot release has it.

## Building it

```sh
just godot-template            # Android arm64 into build/godot-templates/
just godot-template linux      # Linux x86_64
just android-release           # release APK on it, installed over `just android`
```

`tools/godot_template.py build` clones the pinned tag into
`~/.cache/salt-line/godot-<tag>` (checking the commit it resolves to) and runs
the pinned SCons there through uv (`uvx --from scons==4.11.1 scons`). Android
needs `ANDROID_HOME`; Godot installs the NDK version it wants with
`sdkmanager` when it is missing. `package-android` refuses an engine built by
a different compiler than the official template's (it shares that
template's `libc++_shared.so`). An Android build took 3 minutes on a 16-core
machine; expect tens of minutes on a 4-core CI runner (not measured yet; the
workflow allows 90).

## How CI uses it

Building the engine on every pull request would add minutes per platform
and could never be pinned (only `main` attests), so it is built once per
set of inputs and pinned:

1. **Key.** `godot_template.py key` hashes two things:
   - the **engine inputs** (`engine_inputs`): the Godot tag and commit, the
     build profile, the patches, the published platforms' SCons flags and
     the pinned SCons version;
   - the **recipe** (`recipe_digest`): the source of the script's build and
     packaging functions, the `build-godot-template` action and
     `.github/workflows/godot-templates.yml`.

   Any change to either changes the key. The two halves matter for what CI
   may ship in between (step 4).
2. **Tracks.** There is always the `current` track: the constants at the
   top of `tools/godot_template.py` (`GODOT_VERSION`, `GODOT_COMMIT`), the
   profile and `tools/godot_patches/`. When `NEXT` in that file is set, there
   is also a `next` track: another Godot version, profile or patch directory,
   staged so it can be built and attested on `main` while CI keeps shipping
   `current` ("Changing the engine"). `godot_template.py plan android` lists
   the tracks whose `godot-templates-<version>-<key>` release does not exist
   yet; the workflow reads tag, commit, profile and patches from there, so
   nothing about a version is written in the hashed workflow.
3. **Build and publish.** `.github/workflows/godot-templates.yml` runs when
   one of those inputs changes on `main`, or by hand. It builds each
   unpublished track (Android arm64, about five minutes) in a job with a
   read-only token. Only on `main`, a separate job (with write, OIDC and
   attestation permissions, and no build code) attests each file's
   provenance and publishes it as that prerelease. It refuses to publish
   when the `ATTEST` variable is `off`, since an unattested build could
   never be pinned. A published key is never rebuilt or overwritten. After
   publishing it starts `godot-templates-ios`, and when the current track
   was published, the `repin` job runs `lock --release` (below) on that
   commit and pushes the result as a `godot-templates/pin-<release>` branch.
   The job summary links the pull request to open from it; the run's own
   token cannot open one that runs CI.
4. **Pin it.** `python3 tools/godot_template.py lock --release` downloads
   the current track's published file, runs `gh attestation verify` on it
   (signer `cascadiacollections/saltline/.github/workflows/godot-templates.yml`,
   source ref `refs/heads/main`), refuses it if that fails, and writes
   `tools/godot_templates.lock.json`: the release, the file's sha256, the key
   and the engine inputs it was built from. A pin branch from `repin` is the
   same command. `repin` also runs when a lock change leaves `main` pinned
   to an older key whose successor is already published (a promotion locked
   before a recipe change landed). To try a pinned engine on the phone:
   - `python3 tools/godot_template.py fetch` puts the pinned file in
     `build/godot-templates/`; `just android-release` packages it, exports a
     release APK and installs it on the phone.
   - On the phone: play a run, a versus match, the map editor and a replay,
     with sound, and pause and resume the app.
5. **Use.** The `android` job in `ci.yml` runs `godot_template.py fetch`. It
   ships the lock's engine when `lock_state` allows it:
   - `exact`: the lock is for the current key.
   - `recipe`: the key moved only because the recipe did, and the lock's
     `inputs` equal the current engine inputs. The pinned engine was built,
     attested and pinned from exactly this Godot source, profile and
     patches, by the previous recipe. Pull requests and `main` keep shipping
     it, with a warning that names the re-pin. A release tag
     (`fetch --require`) does not: it needs the exact key, so pin the new
     build before tagging.

   It downloads the pinned file and checks its sha256 against the lock,
   then puts the engine into the official template it already installed
   and points the Android preset at the result (in CI's throwaway
   checkout; the committed presets never name a custom template).
6. **Check the APK.** After export, `godot_template.py verify-android` reads
   `lib/arm64-v8a/libgodot_android.so` back out of the APK that will be
   uploaded. It compares that library's GNU build-id with the build-id of
   the file `fetch` just checked against the lock, and it requires the
   `custom_build` version string a source build carries
   (`4.7.2.stable.custom_build`; an official template says `official`).
   The job log and the step summary print both build-ids and the packaged
   library's size. A mismatch, a missing `custom_build`, or no fetched
   template fails the job. On a tag the shareware APK is checked the same
   way. The pinned template
   `godot-templates-4.7.2-96290a6ebc101c9c` has build-id
   `6e02778aefa20b02e07d13992af735b9f6d7978e`. The APK from run 46242336930
   (commit 761e291, 29 November 2026) carries that same id, so that export
   passes.

When the lock is for other engine inputs (the current track's profile,
patches or Godot changed in place instead of through `NEXT`), `fetch` still
warns and leaves the official template in place. Step 6 then fails the job,
so a pull request or `main` does not ship that official engine quietly. A
release tag fails earlier, at `fetch --require`, including when the lock
names no Android engine or only a recipe changed. When the lock is usable, a
download failure or a hash mismatch fails at `fetch`, before export.

**Off switch.** Setting the repository variable `STRIPPED_ENGINE` to `off`
(Settings > Secrets and variables > Actions > Variables) makes the `android`
job export on the official template everywhere, tags included, with a
warning in every run, and skips the post-export check. Use it if the
stripped engine turns out to break something on players' phones and a fixed
build is not ready.

The SBOM lists the stripped engine, with its hash, exactly when
`lock_state` allows the lock and the switch is not off, which is exactly
when the Android job uses it.

The lock file is what decides what ships. The release can be deleted or
replaced by anyone with write access, but a replaced file does not match the
pinned hash. **Owner option:** turning on GitHub's immutable releases for the
repository (Settings > General > Releases) would also stop a published
`godot-templates-*` release from being changed at all; it applies to every
release in the repository, including `dev`, which the CI deletes and
recreates on each push to `main`, so check that flow still works first.

## Changing the engine

A Godot bump, a profile change or a patch is done in two pull requests, and
each is green before it merges:

1. **Stage** (pull request 1). Set `NEXT` in `tools/godot_template.py` to a
   `Track` named `next` (the comment above `NEXT` shows the fields), and
   put what it changes in new files: `tools/godot_build_profile.next.json`
   for a profile, `tools/godot_patches.next/` (a copy of
   `tools/godot_patches/`, with `ios/`) for patches; the workflows watch
   both names. The current track and the lock are untouched, so CI ships
   exactly what it shipped before. Anything that works on both engines (an
   `ios_profile()` change that is a no-op on the current profile, say) can
   land here too.

   CI on this pull request does not build the next engine; a mistake in
   `NEXT` shows up on `main`. Before merging, check it locally:
   `python3 tools/godot_template.py key --track next` and `plan android`
   (both list it), and `build android --track next` (or run the
   `godot-templates` workflow by hand on the branch: it builds every
   unpublished track and never publishes).
2. **Publish** (automatic). On `main`, `godot-templates` builds, attests
   and publishes `godot-templates-<next version>-<next key>`, then starts
   `godot-templates-ios`, which uploads the next `ios.zip` onto it. Nothing
   rebuilds that `ios.zip` once it is there; after an iOS-only change (an
   `ios/` patch), run `godot-templates-ios` by hand on `main` with
   `rebuild_next`, before the promotion pins it, never after.
3. **Promote** (pull request 2). Move the next track into the current one:
   `GODOT_VERSION`, `GODOT_COMMIT` and `TEMPLATES_SHA512` take `NEXT`'s
   values, the next profile or patch directory replaces the shared one
   (`git mv`), and `NEXT = None`. Do not change the recipe in the same pull
   request (this file's build functions, the action, the workflow): the key
   must stay the one the build was published under. Then run
   `python3 tools/godot_template.py lock --release`. It pins the published
   Android engine and its `ios.zip` after checking both attestations; when
   the Godot version moves and the release has no `ios.zip` yet it refuses
   (wait for `godot-templates-ios`, or pass `--no-ios` to leave iOS
   unpinned). In the same pull request, everything else that names the
   version moves too: `GODOT_VERSION` in `ci.yml` and
   `engine-validation.yml` (`key` fails while `ci.yml` disagrees, and
   `test_ci_gate` checks it), the template action inputs in
   `engine-validation.yml`, `project.godot`, F-Droid metadata, the docs,
   and any trial workflow for that version. The tests read versions and
   hashes from the lock and the tool, so they need no edit.

   The `android` job exports on the promoted engine, so its stripped-engine
   check runs on real evidence before merge, and its `dist-android`
   artifact is the APK to try on devices before merging (the device
   checks for the change).

   If a recipe change lands on `main` between the two pull requests, both
   tracks get new keys and are published again. Rebase pull request 2 and
   run `lock --release` again; if it merged with the older key, it is
   green (`lock_state` "recipe") and the lock push makes `repin` push a
   branch for the new key.

A **recipe change** (a bumped action pin in the workflow or the action, an
edit to a build function) needs no staging: it moves the key but not the
engine inputs, so its pull request and `main` keep shipping the pinned
engine (`lock_state` "recipe"). `main` then publishes the new key, and the
`repin` job pushes `godot-templates/pin-<release>`; open the pull request
from it before the next release tag. The flags the build action adds
(`build.py`'s `COMMON`) and the workflow's `flags` come from the engine
inputs (`COMMON_FLAGS`, `PLATFORM_FLAGS`; a test holds them equal), so a
change to how the engine is compiled is an engine change, not a recipe one.
Those flags are shared by both tracks, so a flag change cannot be staged:
it is an in-place change (below).

Changing the current track in place still works, the old way: `main` then
fails the post-export check until a lock pull request lands. Set
`STRIPPED_ENGINE=off` if `main` must keep publishing dev APKs in between,
and do not tag a release until the lock matches.

### Bumping Godot

A preview such as 4.8-beta3 is not a bump. The shipping pin stays 4.7.2.
The opt-in trial is `docs/godot-4.8-trial.md`.

1. Stage the new version as `NEXT` (above): `version` as the tag spells it
   (`4.8` for `4.8-stable`), `commit` (the commit the tag points at: `git
   ls-remote https://github.com/godotengine/godot 'refs/tags/<version>-stable*'`;
   take the `^{}` line if the tag is annotated), and `templates_sha512` (of
   `Godot_v<version>-stable_export_templates.tpz`, from the release's
   `SHA512-SUMS.txt`).
2. New modules default to enabled; check the new version's `modules/` list
   and `SConstruct` options for anything worth adding to the next profile.
   `build` refuses profile options the new source does not know (a renamed
   one would otherwise be ignored without a word), but cannot catch an
   option the new SConstruct reads before applying the profile (see
   `deprecated` above).
3. Merge, let `main` publish it, then open the promotion; try its
   `dist-android` APK on devices before merging it.

## Automated engine comparison

The `engine-validation` workflow builds a native Linux template with the same
profile, exports one PCK, and runs that pack on both the official and stripped
engines. The stripped Linux binary is cached by its build inputs and used only
for testing. This does not change the Linux engine shipped to players.

`--salt-validate-engine <directory>` runs before save-file loading. It checks
the imported palette, title image, every sprite and all thirteen WAV streams,
then plays three fixed `SR` fixtures through WATCH: a run with a draft, a
generated versus match, and a match on a custom map. Each advances by exactly
1/60 second per step, with a fixed date and window size. The final state must
match reconstruction of its log; a disk-write request, divergence, missing
asset or timeout fails. The fixtures are tied to the sim/match epochs and must
be revisited deliberately when those change.

The report includes the final state hash, a hash of software-rendered frames
sampled once per simulated second and at the end, and sound-event and audio
length hashes. Samples exercise Godot's image and texture APIs; each fixture's
final frame is saved as a PNG. Both engines must produce identical reports
and PNG images. Logs and captures are retained as CI artifacts, including on failure.

After exporting a release pack with its GDExtension beside it:

```sh
python3 tools/engine_validation.py \
  --official /path/to/linux_release.x86_64 \
  --stripped /path/to/godot.linuxbsd.template_release.x86_64 \
  --pack build/engine-validation/game.pck
```

This is resource-loader, replay and software-frame parity. Headless mode uses
dummy rendering/audio drivers, so it cannot prove GPU composition, audible
sound, Android lifecycle behavior or input handling. The profiling APK's GPU
checks and device play still cover different ground.

Local verification on October 9, 2026: the official and stripped Linux ARM64
export templates matched over 19,921 replay steps and 336 sampled frames, with
identical final PNG images and all thirteen audio streams loaded. The report also
matched the Windows ARM64 editor's. An export deliberately missing `fire.wav`
failed validation and left no successful report. These are headless results,
not a phone playback or performance measurement.

## Profiling the engine that ships

`just android-profile-apk` now fetches the engine named by the release lock,
verifies its SHA-256, and exports on it. A cached library is reused only if its
hash matches. A stale or missing lock fails instead of measuring a stock
engine accidentally. `just android-profile-apk official` explicitly selects
the official engine for a baseline. The repository's CI-only
`STRIPPED_ENGINE=off` switch does not silently change this local selection.

`tools/android_profile.py` can also be run directly through `mise exec`, with
`--sdk`, `--ndk`, `--java` and `--godot` (or their usual environment variables),
including on Windows. Install the `aarch64-linux-android` target in the pinned
Rust toolchain first. It builds the host and Android extensions and restores
`export_presets.cfg` byte for byte even when exporting fails.
The export uses a temporary self-contained editor with the requested SDK and
Java paths, leaving the developer's editor settings untouched.

The profiler keeps its separate `com.cascadiacollections.saltline.profile`
package and key. After export, the script checks the engine library inside
the APK, then writes `build/SaltLine-profile.engine.json` with the selected
engine, source release and verified hash. Keep this metadata with timing
results so the measured engine is unambiguous.

Pixel 10 verification on October 9, 2026: both the official and pinned
Android engines passed GPU readback checks for run (600 frames), versus
(2,400 frames), and night with Long Lens (900 frames). Every checked frame
matched the newest CPU reference; none matched only an older buffer or
failed to match. The pinned APK's engine SHA-256 matched the release lock.
The existing profiler had a different signing key, so these runs used the
separate `com.cascadiacollections.saltline.profile.validation` package.

One 34-second ABBA capture per engine measured updated-process median/p95
CPU call times of 553.4/1,979.7 microseconds for official and 547.9/2,052.2
microseconds for pinned. These single captures do not establish a speed
improvement and do not measure deferred GPU completion. Local evidence is
in `build/phone-official-profile.log` and `build/phone-pinned-profile.log`.

## iOS

The iOS release preset's `custom_template/release` is
`./build/godot-templates/ios.zip`. Godot does not fall back to the editor's
installed templates when that path is set. `prepare-ios` fills the path
before `just ios release` and `just testflight`:

1. A zip whose sha256 is `ios.sha256` in `tools/godot_templates.lock.json`,
   from a local file or from the `godot-templates-<version>-<key>` release.
2. Else a local zip from `just ios-template` (`ios-stripped.zip`, or
   `ios.zip` marked local).
3. Else the official 4.7.2 `ios.zip`, with a warning that names the stock
   file. `prepare-ios --require` makes that an error. `STRIPPED_ENGINE=off`
   forces the official template the same way the Android job does.
   `just testflight` passes `--require`, so a missing or mismatched pin
   fails the archive and the upload instead of this fallback. `just ios
   release` does not pass `--require`.

`ios.sha256` in the lock is the pinned release zip. Debug exports
(`just ios`, the CI iOS job) leave `custom_template/debug` empty and keep
the official debug template. They do not open the pinned release zip.

`just ios-template` needs a Mac with Xcode. It builds the same profile as
Android except `metal` stays on. Godot applies a profile after the command
line, so `"metal": false` cannot be overridden with `metal=yes`, and
`platform/ios/detect.py` defaults Metal on. The project does not select
that driver. `module_glslang` stays off, and Mobile compiles the boot-splash
blit from GLSL through glslang. With the module gone the shader is null and
`command_bind_push_constants` reads `push_constants.binding` at offset 0x28
during `set_boot_image_with_stretch`. iOS therefore ships
`rendering_method.ios=gl_compatibility`, the same renderer as Android. The
static library replaces
`libgodot.ios.release.xcframework/ios-arm64/libgodot.a` inside the official
`ios.zip` (sha512-pinned export templates). That build is not part of the
Android key.

`.github/workflows/godot-templates-ios.yml` does the same build on
`macos-latest` and, on `main`, uploads `ios.zip` onto the existing Android
template release of each track (`godot_template.py plan ios`). It does not
run on pull requests. For the current track it builds only while
`ios.sha256` is null, so a pinned `ios.zip` is never replaced; for a staged
next track it builds whenever it runs, so promotion pins the zip from the
latest iOS patches. `godot-templates` starts it after publishing a release,
since the upload needs the release to exist. Pin the current upload with
`python3 tools/godot_template.py lock --release` (it checks the iOS
workflow's attestation) and open a pull request with the lock file. In the
lock, `ios.archive` is `ios.zip`, `ios.release` is the release that holds
it (an Android re-pin for a recipe change keeps it), and `ios.sha256` is
the hex digest or null.

## Not covered yet

- **Desktop.** The script builds a Linux x86_64 template, but the workflow
  does not publish it and the desktop exports still use the official
  templates.
  Measured locally, the Linux release template falls from 73,519,416 B to
  17,349,728 B (gzip −9: 28.3 MB to 6.6 MB), and an export on it starts and
  renders. Windows (x64, ARM64) and macOS would need their own runners
  or cross toolchains; the profile itself carries over unchanged. iOS is
  the section above.
- **Linux glibc.** Official templates are built against glibc 2.28. A
  template built on the CI runner needs that runner's glibc (2.39 on
  `ubuntu-latest`; a Fedora 44 build needs 2.43). Shipping it would mean
  building in an older-glibc container or with Godot's buildroot SDK, as
  upstream does. That, not size, is why the Linux export is not switched yet.
