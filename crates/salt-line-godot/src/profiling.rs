//! Opt-in A/B timing capture for an optimized Android profiling APK.
//!
//! Enable with `--features profiling`. The build starts a deterministic
//! autopilot run, then alternates normal texture updates with a frozen texture
//! while leaving simulation and software rasterization enabled in both modes.
//! Timings are CPU-side; in particular, `ImageTexture::update` does not
//! include deferred GPU completion.

use godot::prelude::*;
use std::time::{Duration, Instant};

/// Ignore startup and renderer warmup before collecting samples.
const WARMUP_SECONDS: f64 = 2.0;
/// Each A/B phase is long enough for hundreds of frames at 60 Hz.
const PHASE_SECONDS: f64 = 8.0;
/// A-B-B-A helps reduce bias from gradual thermal or clock changes.
const PHASES: [Mode; 4] = [Mode::Updated, Mode::Frozen, Mode::Frozen, Mode::Updated];

/// Stable seed for comparing profiling APKs built from different commits.
pub const FIXED_SEED: u64 = 20261004;

/// The profiling APK's package (tools/android_profile.py sets it).
const PACKAGE: &str = "com.cascadiacollections.saltline.profile";

/// Extra developer flags for the profiling APK, read from
/// `salt-profile-args.txt` in its external files directory, whitespace
/// separated. Godot drops command-line extras from intents aimed at an
/// exported (launcher) activity, so `am start` cannot pass them; adb can
/// write this file and the app can read it:
///
/// ```text
/// adb shell 'mkdir -p /sdcard/Android/data/com.cascadiacollections.saltline.profile/files && echo --salt-free > /sdcard/Android/data/com.cascadiacollections.saltline.profile/files/salt-profile-args.txt'
/// ```
///
/// Empty everywhere but Android, where the command line already works.
pub fn launch_args() -> Vec<String> {
    if !cfg!(target_os = "android") {
        return Vec::new();
    }
    let path = format!("/sdcard/Android/data/{PACKAGE}/files/salt-profile-args.txt");
    std::fs::read_to_string(path)
        .map(|text| split_args(&text))
        .unwrap_or_default()
}

/// The flags in an args file: whitespace separated, `#` to the end of a line
/// a comment.
fn split_args(text: &str) -> Vec<String> {
    text.lines()
        .flat_map(|line| line.split('#').next().unwrap_or("").split_whitespace())
        .map(str::to_owned)
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Updated,
    Frozen,
}

impl Mode {
    fn index(self) -> usize {
        match self {
            Self::Updated => 0,
            Self::Frozen => 1,
        }
    }
}

#[derive(Default)]
struct Samples {
    values_ns: Vec<u64>,
}

impl Samples {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            values_ns: Vec::with_capacity(capacity),
        }
    }

    fn observe(&mut self, duration: Duration) {
        self.values_ns
            .push(duration.as_nanos().min(u64::MAX as u128) as u64);
    }

    fn summary(&mut self) -> String {
        if self.values_ns.is_empty() {
            return "n=0".into();
        }
        self.values_ns.sort_unstable();
        let n = self.values_ns.len();
        let percentile = |p: usize| self.values_ns[((n * p).div_ceil(100)).saturating_sub(1)];
        let mean =
            self.values_ns.iter().map(|&v| v as u128).sum::<u128>() as f64 / n as f64 / 1_000.0;
        format!(
            "n={n} mean={mean:.1}us p50={:.1}us p95={:.1}us max={:.1}us",
            percentile(50) as f64 / 1_000.0,
            percentile(95) as f64 / 1_000.0,
            self.values_ns[n - 1] as f64 / 1_000.0,
        )
    }
}

pub struct Capture {
    started: Option<Instant>,
    /// Whether the run is in play this frame; frames outside play (a game
    /// over inside the capture window) are not counted.
    playing: bool,
    /// The phase this frame belongs to, fixed by `begin_frame` so a frame
    /// that straddles a phase boundary is counted wholly in one phase.
    frame_mode: Option<Mode>,
    finished: bool,
    frames: [u64; 2],
    rendered: [u64; 2],
    texture_updates: [u64; 2],
    texture_update_skips: [u64; 2],
    /// Strips that changed, and whole-frame uploads, summed over frames.
    strips_changed: [u64; 2],
    wholes: [u64; 2],
    /// Sky and ground layer uploads (`backdrop`), summed over frames.
    backdrop_uploads: [u64; 2],
    process: [Samples; 2],
    tick: [Samples; 2],
    render: [Samples; 2],
    texture_update: [Samples; 2],
}

impl Capture {
    pub fn new() -> Self {
        let capacity = (PHASE_SECONDS * 60.0 * 2.0).ceil() as usize;
        let pair = || {
            [
                Samples::with_capacity(capacity),
                Samples::with_capacity(capacity),
            ]
        };
        Self {
            started: None,
            playing: false,
            frame_mode: None,
            finished: false,
            frames: [0; 2],
            rendered: [0; 2],
            texture_updates: [0; 2],
            texture_update_skips: [0; 2],
            strips_changed: [0; 2],
            wholes: [0; 2],
            backdrop_uploads: [0; 2],
            process: pair(),
            tick: pair(),
            render: pair(),
            texture_update: pair(),
        }
    }

    pub fn begin_frame(&mut self) {
        self.frame_mode = self.mode();
    }

    pub fn start_if_playing(&mut self, playing: bool) {
        self.playing = playing;
        if playing && self.started.is_none() && !self.finished {
            self.started = Some(Instant::now());
            godot_print!(
                "salt-profile: A/B capture starting; warmup={WARMUP_SECONDS:.0}s phases={PHASES:?} phase_seconds={PHASE_SECONDS:.0} seed={FIXED_SEED}"
            );
        }
    }

    /// Keep startup and finished runs in normal update mode; freeze only in
    /// the two measured frozen phases.
    pub fn should_update_texture(&self) -> bool {
        self.frame_mode != Some(Mode::Frozen)
    }

    fn mode(&self) -> Option<Mode> {
        if self.finished || !self.playing {
            return None;
        }
        let elapsed = self.started?.elapsed().as_secs_f64() - WARMUP_SECONDS;
        if elapsed < 0.0 {
            return None;
        }
        let phase = (elapsed / PHASE_SECONDS) as usize;
        PHASES.get(phase).copied()
    }

    pub fn record_tick(&mut self, duration: Duration) {
        if let Some(mode) = self.frame_mode {
            self.tick[mode.index()].observe(duration);
        }
    }

    pub fn record_render(&mut self, duration: Duration) {
        if let Some(mode) = self.frame_mode {
            let i = mode.index();
            self.rendered[i] += 1;
            self.render[i].observe(duration);
        }
    }

    /// The strip pass of one frame: comparing each strip with the screen,
    /// `changed` of them differing, and uploading them, or the whole frame
    /// (`whole` is 1) when too many did; and `backdrop` sky or ground layer
    /// uploads.
    pub fn record_texture_update(
        &mut self,
        duration: Duration,
        changed: u64,
        whole: u64,
        backdrop: u64,
    ) {
        if let Some(mode) = self.frame_mode {
            let i = mode.index();
            self.texture_updates[i] += 1;
            self.strips_changed[i] += changed;
            self.wholes[i] += whole;
            self.backdrop_uploads[i] += backdrop;
            self.texture_update[i].observe(duration);
        }
    }

    pub fn record_texture_update_skipped(&mut self) {
        if let Some(mode) = self.frame_mode {
            self.texture_update_skips[mode.index()] += 1;
        }
    }

    pub fn record_process(&mut self, duration: Duration) {
        if let Some(mode) = self.frame_mode {
            let i = mode.index();
            self.frames[i] += 1;
            self.process[i].observe(duration);
        }
    }

    pub fn finish_if_due(&mut self) -> Option<Vec<String>> {
        let elapsed = self.started?.elapsed();
        let capture_seconds =
            Duration::from_secs_f64(WARMUP_SECONDS + PHASE_SECONDS * PHASES.len() as f64);
        if self.finished || elapsed < capture_seconds {
            return None;
        }
        self.finished = true;
        Some(vec![
            format!(
                "salt-profile: done wall={:.2}s seed={FIXED_SEED} warmup={WARMUP_SECONDS:.0}s phase_order=updated,frozen,frozen,updated phase_seconds={PHASE_SECONDS:.0}",
                elapsed.as_secs_f64()
            ),
            format!(
                "updated: frames={} rendered={} texture_updates={} texture_update_skips={}",
                self.frames[0], self.rendered[0], self.texture_updates[0], self.texture_update_skips[0]
            ),
            format!("updated process: {}", self.process[0].summary()),
            format!("updated core_tick: {}", self.tick[0].summary()),
            format!("updated software_render: {}", self.render[0].summary()),
            format!("updated strip_pass: {} strips_changed_per_pass={:.2} whole_uploads={} backdrop_uploads={} (compare + update of changed strips and layers; CPU call time, GPU completion is deferred)", self.texture_update[0].summary(), self.strips_changed[0] as f64 / self.texture_updates[0].max(1) as f64, self.wholes[0], self.backdrop_uploads[0]),
            format!(
                "frozen: frames={} rendered={} texture_updates={} texture_update_skips={}",
                self.frames[1], self.rendered[1], self.texture_updates[1], self.texture_update_skips[1]
            ),
            format!("frozen process: {}", self.process[1].summary()),
            format!("frozen core_tick: {}", self.tick[1].summary()),
            format!("frozen software_render: {}", self.render[1].summary()),
            format!("frozen strip_pass: {} strips_changed_per_pass={:.2} whole_uploads={} (should be n=0)", self.texture_update[1].summary(), self.strips_changed[1] as f64 / self.texture_updates[1].max(1) as f64, self.wholes[1]),
        ])
    }
}

/// After the timing capture, check the GPU's side of the layered frame
/// (`backdrop`) on the device itself: each drawn frame is read back from
/// the viewport and compared, pixel for pixel, with the same frame drawn
/// flat on the CPU. Readback stalls the GPU, which is why it runs only
/// once the timings are taken.
///
/// The read happens in the next frame's `process`, before anything new is
/// drawn, so the viewport must hold exactly the frame last drawn: only a
/// read equal to the newest flat frame passes. A read that equals an older
/// one (a stale layer, say a ground window a shake behind) is counted apart
/// and fails the check; the older frames are kept only to tell the two
/// failures apart.
///
/// It runs over several scenes in turn (see `game.rs`), each its own
/// report line.
#[derive(Default)]
pub struct GpuCheck {
    /// The scene being checked.
    scene: &'static str,
    /// Drawn frames still to compare; 0 when not running.
    left: u64,
    /// The flat frames lately drawn, newest first, each with its size and
    /// what the layered frame had under its overlay.
    recent: std::collections::VecDeque<(Vec<u8>, i32, i32, Option<crate::backdrop::Shown>)>,
    /// A frame was drawn since the last comparison.
    pending: bool,
    frames: u64,
    layered: u64,
    shaken: u64,
    outlined: u64,
    /// Reads that matched the newest frame, only an older one, or none.
    newest: u64,
    older: u64,
    none: u64,
    /// The ground layer's version at the scene's start and now.
    ground_versions: Option<(u64, u64)>,
    /// The first few wrong pixels: x, y, read back, newest flat frame.
    samples: Vec<(i32, i32, [u8; 3], [u8; 3])>,
    sizes: Option<(i32, i32, i32, i32)>,
    /// Pixels skipped as texel-edge ties (`texel`), last frame compared.
    ties: u64,
    /// Where in the viewport image the frame was last expected, so a
    /// report of nothing compared says where it looked.
    destination: Option<Rect2>,
}

/// How far from a texel edge, in pixels, a pixel centre still counts as on
/// it. A GPU places a texture coordinate to its own precision, not to an
/// f64's: on a Galaxy S24 (Adreno 750) a centre 0.0012 of a pixel past an
/// edge drew the texel before it. A sixteenth of the 1/16 of a pixel GLES
/// requires of a rasteriser's sub-pixel grid covers that three times over.
const EDGE: f64 = 1.0 / 256.0;

/// The texel a viewport pixel centre `offset` pixels into a destination
/// `size` wide falls in, of a texture `n` texels wide, and whether it sits
/// on an edge between two texels (to `EDGE` of a pixel), where each draw's
/// rounding may go either way.
///
/// Skipping ties loses no texel at a scale of `1 + 2 * EDGE` pixels per
/// texel or more: a texel is then wide enough that the pixel between its
/// two edge bands holds a centre, so the check still compares every texel
/// of the frame (the test below holds this at the ratios the game meets).
/// Between that and one pixel per texel a few texels in a row can go
/// uncompared; no screen the game has met scales it by so little.
fn texel(offset: f64, n: i32, size: f64) -> (i32, bool) {
    let per_pixel = n as f64 / size;
    let t = offset * per_pixel;
    let i = t.floor();
    // Within `EDGE` of a pixel of the edge before or the edge after (a
    // centre a hair short of a whole number, as fractional transforms give).
    let near = EDGE * per_pixel;
    let tie = (t - i < near && i >= 1.0) || (i + 1.0 - t < near && i + 1.0 < n as f64);
    ((i as i32).clamp(0, n - 1), tie)
}

/// How many recent flat frames a read is compared with.
const GPU_CHECK_LAG: usize = 3;

impl GpuCheck {
    /// Check `frames` drawn frames of the scene called `scene`.
    pub fn start(&mut self, scene: &'static str, frames: u64) {
        *self = GpuCheck {
            scene,
            left: frames,
            ..GpuCheck::default()
        };
    }

    /// Whether this frame's flat reference is wanted.
    pub fn running(&self) -> bool {
        self.left > 0
    }

    /// The frame just drawn should look like `flat`, `w` by `h`; layered,
    /// it had `shown` under its overlay, and the ground layer was at
    /// version `ground`.
    pub fn expect(
        &mut self,
        flat: &[u8],
        w: i32,
        h: i32,
        shown: Option<crate::backdrop::Shown>,
        ground: u64,
    ) {
        if self.running() {
            self.recent.push_front((flat.to_vec(), w, h, shown));
            self.recent.truncate(GPU_CHECK_LAG);
            self.pending = true;
            let first = self.ground_versions.map_or(ground, |v| v.0);
            self.ground_versions = Some((first, ground));
        }
    }

    /// Whether a frame is waiting to be compared with the viewport.
    pub fn pending(&self) -> bool {
        self.pending
    }

    /// Compare viewport pixels within the actual destination rectangle with
    /// nearest samples of the physical backing image. This accounts for
    /// canvas_items stretch, fractional window scaling and letterboxing.
    pub fn compare(
        &mut self,
        image: Gd<godot::classes::Image>,
        destination: Rect2,
    ) -> Option<String> {
        self.pending = false;
        let mut image = image;
        image.convert(godot::classes::image::Format::RGBA8);
        let (iw, ih) = (image.get_width(), image.get_height());
        let got = image.get_data();
        let got = got.as_slice();
        let ties = std::cell::Cell::new(0u64);
        let wrong = |want: &[u8], w: i32, h: i32| -> Vec<(i32, i32, [u8; 3], [u8; 3])> {
            ties.set(0);
            let Rect2 { position, size } = destination;
            if size.x <= 0.0
                || size.y <= 0.0
                || position.x < 0.0
                || position.y < 0.0
                || position.x + size.x > iw as f32 + 0.01
                || position.y + size.y > ih as f32 + 0.01
            {
                return vec![(-1, -1, [0; 3], [0; 3])];
            }
            let mut out = Vec::new();
            let x0 = (position.x - 0.5).ceil().max(0.0) as i32;
            let y0 = (position.y - 0.5).ceil().max(0.0) as i32;
            let x1 = (position.x + size.x - 0.5).ceil().min(iw as f32) as i32;
            let y1 = (position.y + size.y - 0.5).ceil().min(ih as f32) as i32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let (sx, x_tie) = texel(x as f64 + 0.5 - position.x as f64, w, size.x as f64);
                    let (sy, y_tie) = texel(y as f64 + 0.5 - position.y as f64, h, size.y as f64);
                    // A pixel centre exactly on a texel edge (a scale that
                    // is not a whole number puts a few there) is ambiguous:
                    // each layer's draw may round to either texel, and the
                    // layers may not agree, so it has no single right
                    // answer. Skip it; every other pixel must be exact.
                    if x_tie || y_tie {
                        ties.set(ties.get() + 1);
                        continue;
                    }
                    let a = ((y * iw + x) * 4) as usize;
                    let b = ((sy * w + sx) * 4) as usize;
                    if got[a..a + 3] != want[b..b + 3] {
                        let rgb = |p: &[u8]| [p[0], p[1], p[2]];
                        out.push((x, y, rgb(&got[a..a + 3]), rgb(&want[b..b + 3])));
                    }
                }
            }
            out
        };
        let mut matched = None;
        let mut first_wrong = Vec::new();
        for (lag, (want, w, h, _)) in self.recent.iter().enumerate() {
            self.sizes = Some((*w, *h, iw, ih));
            self.destination = Some(destination);
            let bad = wrong(want, *w, *h);
            if bad.is_empty() {
                matched = Some(lag);
                break;
            }
            if lag == 0 {
                first_wrong = bad;
            }
        }
        self.ties = ties.get();
        let shown = self.recent.front().and_then(|f| f.3);
        self.frames += 1;
        self.layered += u64::from(shown.is_some());
        self.shaken += u64::from(shown.is_some_and(|s| s.cam_x != 0));
        self.outlined += u64::from(shown.is_some_and(|s| s.outline));
        match matched {
            Some(0) => self.newest += 1,
            Some(_) => self.older += 1,
            None => self.none += 1,
        }
        if matched != Some(0) {
            let room = 12usize.saturating_sub(self.samples.len());
            self.samples
                .extend(first_wrong.into_iter().take(room.min(4)));
        }
        self.left -= 1;
        (self.left == 0).then(|| {
            let pass = self.newest == self.frames;
            let grounds = self.ground_versions.map_or(0, |(a, b)| b - a);
            format!(
                "salt-profile: gpu check scene={} {} frames={} layered={} shaken_or_panned={} outlined={} ground_uploads={} exact_newest={} exact_older_only={} matching_none={} buffer_and_viewport={:?} destination={:?} tie_pixels_skipped_per_frame={} samples(x,y,got,want)={:?}",
                self.scene,
                if pass { "PASS" } else { "FAIL" },
                self.frames, self.layered, self.shaken, self.outlined, grounds,
                self.newest, self.older, self.none, self.sizes, self.destination, self.ties, self.samples
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{split_args, texel};

    #[test]
    fn an_args_file_is_whitespace_separated_with_comments() {
        assert_eq!(
            split_args("--salt-free\n# a note\n--salt-seed 42  # trailing\n\n"),
            ["--salt-free", "--salt-seed", "42"]
        );
        assert!(split_args("").is_empty());
    }

    #[test]
    fn skipping_ties_still_compares_every_texel() {
        // Texels over pixels: the tablet's 4x frame and Long Lens, a 1.5x
        // phone, 2x, and ratios that just miss whole numbers.
        for (n, size) in [
            (1280, 2370.0),
            (864, 1600.0),
            (720, 1080.0),
            (1280, 1920.0),
            (1280, 2560.0),
            (1280, 1291.0),
            (720, 2399.0),
            (1492, 2232.2764),
        ] {
            let mut seen = vec![false; n as usize];
            let mut ties = 0;
            for x in 0..size as i32 {
                let (t, tie) = texel(x as f64 + 0.5, n, size);
                if tie {
                    ties += 1;
                } else {
                    seen[t as usize] = true;
                }
            }
            assert!(
                seen.iter().all(|&s| s),
                "{n} over {size}: a texel never compared"
            );
            assert!(ties * 2 < size as i32, "{n} over {size}: {ties} ties");
        }
        // A centre a hair short of an edge is a tie too.
        assert!(texel(575.99996 * 2370.0 / 1280.0, 1280, 2370.0).1);
        // and so is the one the S24 drew from the texel before: pixel 390 of
        // a 1492-texel frame drawn 2232.2764 wide from x = 107.723785 is
        // 189.0008 texels in.
        assert_eq!(texel(390.5 - 107.723785, 1492, 2232.2764), (189, true));
    }

    #[test]
    fn a_pixel_centre_on_a_texel_edge_is_a_tie_and_nothing_else_is() {
        // 2x: centres fall mid-texel, never on an edge.
        assert!((0..2560).all(|x| !texel(x as f64 + 0.5, 1280, 2560.0).1));
        // The tablet's Long Lens viewport: 1280 texels over 2370 pixels.
        // Pixel 1066's centre is 576 texels in exactly.
        assert_eq!(texel(1066.5, 1280, 2370.0), (576, true));
        assert!(!texel(1067.5, 1280, 2370.0).1);
        let ties = (0..2370)
            .filter(|&x| texel(x as f64 + 0.5, 1280, 2370.0).1)
            .count();
        assert!(ties > 0 && ties < 20, "ties are rare: {ties}");
        // The first texel has no edge before it.
        assert_eq!(texel(0.0, 1280, 2370.0), (0, false));
    }
}
