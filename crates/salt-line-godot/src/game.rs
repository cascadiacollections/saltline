//! The game node: the adapter between Godot and the engine-free core.
//!
//! Everything that decides anything lives in `app` (the game) and
//! `salt-line-sim` (the rules); see `app` for how the three fit. This node
//! gathers the engine's input into `input::Intents`, steps the core, carries
//! out the `app::Effect`s it returns (audio, `user://` files, the clipboard,
//! the window), and puts each frame on screen, re-sending only what changed.
//!
//! # The frame loop
//!
//! ```text
//!   Godot callbacks between frames            immediate side channels
//!   ──────────────────────────────            ───────────────────────
//!   input():  key down ──► Event::Key         on_notification():
//!             finger   ──► Event::Finger*       focus out ──► Game::focus_lost ─┐
//!             pad btn  ──► pad_queue            app paused ─► Game::app_paused ─┤
//!             stick    ──► pads.motion          close/exit ─► Game::closing ────┤
//!   on_notification(): back ──► Event::Back     (each takes the queued events   │
//!             │                                  first, then its effects are    │
//!             │ queued in `events`               applied at once) ──► apply() ◄─┘
//!             │                                 focus in / resumed ──►
//!             │                                  DisplayPoll::invalidate,
//!             │                                  Redraw::mark
//!             ▼
//!   process(delta)
//!     ├─ crash::panicked()? ──yes──► broken_frame: Game::broken_tick,
//!     │                               file effects dropped, error screen
//!     ├─ poll_display       window size every frame, cutout when due
//!     ├─ watch_drift        disarm a stick axis held over, doing nothing, too long
//!     ├─ gather_intents     events + keys/pads held + stick polled ──► Intents
//!     ├─ Game::tick_with    events → crash::note (for the report) → timers
//!     │                     → display → mode input → step → run file → settings
//!     ├─ apply(effects)     in order; Store ──► save::store ──► Game::stored
//!     ├─ pads.in_use        a stick held over that moved the aim is not drift
//!     ├─ prune_pads         forget unplugged joypads, once a second
//!     ├─ frame cap          idle menus at frame::IDLE_FPS
//!     ├─ redraw.due(busy)?  dirty flag, or anything moving
//!     │     └─ yes: render::frame_kept ──► Canvas ──► set_buttons ──► upload
//!     └─ maybe_screenshot   --salt-shot
//!   draw(): the whole-frame texture and the strips over it, 1:1; the
//!           viewport stretch scales the result
//! ```
//!
//! `input()` marks a redraw on every event except mouse and stick motion.
//!
//! Crash handling sits in two places. `crash::install` (in `lib.rs`) chains
//! a panic hook that writes the report; gdext catches the panic, and the
//! next `process` sees `crash::panicked()` and runs the error screen instead
//! of the game. Independently, `apply` drops every file effect once a panic
//! has happened, because a panic can land between an effect being queued
//! and being applied. See `app`'s "After a panic".
//!
//! # Techniques
//!
//! * **Events, not polling, for presses.** A key tapped and released inside
//!   one frame is invisible to `Input::is_key_pressed`; `input()` records it
//!   as an event, so it still counts once. Holds are polled, because only
//!   the state now matters for them.
//! * **Dirty-flag redraw.** The frame is rasterised in software, so an
//!   unchanged frame is skipped (`frame::Redraw`): drawn when an
//!   effect or an input marked it, while anything moves, and once after.
//! * **Strip upload.** The frame is shown as one whole-frame texture with
//!   `strips::STRIPS` horizontal strip textures over it, and only the strips
//!   whose pixels changed are sent again; when most changed, the whole frame
//!   is, and when a strip changed in only a few columns, just an inset about
//!   them (`upload`; why, in `strips`). Each texture is updated in place
//!   without allocating: two byte buffers alternate, so the one being filled
//!   is never the one the image still holds.
//! * **Kept strips.** A frame of play is drawn twice (`render::frame_kept`):
//!   once dry, hashing what each strip would be given, then for real in the
//!   strips whose hash changed (none, for a frame like the last). The rest
//!   keep last frame's pixels, and are neither cleared, drawn, compared nor
//!   sent. While most strips are changing, a frame is drawn once instead,
//!   whole, and hashed as it goes (`raster::Canvas::probe`).
//! * **Layers.** In play, the sky and the ground are textures of their own
//!   under the frame's, uploaded only when they change, with the ground
//!   drawn from its `cam_x`-th column so a camera move costs no upload
//!   (`backdrop`; `draw`). The frame's canvas is then a transparent
//!   overlay of everything else.

use godot::classes::notify::CanvasItemNotification;
use godot::classes::{
    window::ContentScaleAspect, AudioStream, AudioStreamPlayer, DisplayServer, Engine, INode2D,
    Image, ImageTexture, Input, InputEvent, InputEventJoypadButton, InputEventJoypadMotion,
    InputEventKey, InputEventMouseMotion, InputEventScreenDrag, InputEventScreenTouch, Node2D, Os,
    RenderingServer, ResourceLoader, Time, Viewport,
};
use godot::global::{JoyAxis, JoyButton, Key};
use godot::prelude::*;

use crate::app::{
    Abandoned, Aspect, CrashReport, DraftFile, Effect, Game, MatchFile, RunFile, Sound, Store,
};
use crate::backdrop::{self, Shown};
use crate::cli::DevArgs;
use crate::crash;
use crate::durable;
use crate::frame::{self, DisplayPoll, Redraw};
use crate::history::{self, HISTORY_PATH, HISTORY_TEMP_PATH};
use crate::input::{self, Event, Intents, Typed};
use crate::layouts_file::{
    self, DRAFT_FILES, DRAFT_LOADING_PATH, DRAFT_PATH, LAYOUTS_PATH, LAYOUTS_TEMP_PATH,
};
use crate::match_log::{self, MATCH_FILES, MATCH_LOADING_PATH, MATCH_PATH};
use crate::pads::Pads;
use crate::palette::Palette;
use crate::perf;
#[cfg(feature = "profiling")]
use crate::profiling::Capture as ProfileCapture;
use crate::raster::Canvas;
use crate::render::{self, Art, Cache};
use crate::resume::{self, RUN_LOADING_PATH, RUN_PATH};
use crate::save;
use crate::sprites::Sprites;
use crate::strips::{self, Layers, Plan, Shadow, Up, STRIPS};
use crate::touch::Button;

const PALETTE_PATH: &str = "res://art/palette_16.png";
const SPRITE_DIR: &str = "res://art/sprites";
const TITLE_BACKGROUND_PATH: &str = "res://art/title_background_320x180.png";
const TRIAL_BACKGROUND_PATH: &str = "res://art/trial_coast.png";
/// Music sits behind the sharper one-shot effects instead of competing with them.
const TITLE_GAIN_DB: f32 = -8.0;
/// A cold launch should not hit the speaker at the track's full level.
const TITLE_FADE_SECONDS: f64 = 1.0;

/// The one Godot node the game needs, registered with the engine as
/// `SaltLine` and used by `godot/main.tscn`. It owns the core ([`Game`]) and
/// everything engine-side: the canvas and its textures, the audio players,
/// the input queues and the frame pacing.
#[derive(GodotClass)]
#[class(base = Node2D)]
pub struct SaltLine {
    base: Base<Node2D>,
    /// Everything the game knows that is not the engine's. See `app`.
    g: Game,

    /// The palette and sprites, loaded once.
    art: Art,
    /// One buffer for everything: terrain, sprites and UI, all at the internal
    /// resolution. DESIGN §5.1 — "UI renders in the same buffer at the same
    /// resolution".
    canvas: Canvas,
    /// The frame on the GPU: one whole-frame layer and `STRIPS` horizontal
    /// strip layers, which live as long as the buffer keeps its size. See
    /// `upload`.
    whole: Option<Layer>,
    strips: Vec<Layer>,
    /// Each strip's inset: a few columns of it, drawn over the rest where
    /// `Layers::inset` says.
    insets: Vec<Layer>,
    /// Which strips are drawn over `whole`, and which insets over them.
    layers: Layers,
    /// The frame as on screen, to find the strips that changed.
    shadow: Shadow,
    /// The sky and ground layers on the GPU, and which of the cache's
    /// versions of each they hold. See `backdrop` and `upload_backdrop`.
    sky: Option<Backing>,
    /// The ground layer in `backdrop::GROUND_CHUNK`-column chunks, each
    /// with the chunk version it holds (`Backdrop::ground_chunks`).
    ground: Vec<(Option<Backing>, u64)>,
    outline: Option<Backing>,
    backdrop_versions: (u64, u64, u64),
    /// What `draw` last drew under the overlay, to know when to draw again.
    backdrop_drawn: Option<Shown>,
    /// The overlay tiles `draw` last drew (`overlay_spans`), likewise.
    spans_drawn: [u32; STRIPS],
    /// Whether this frame needs drawing at all. See `frame::Redraw`.
    redraw: Redraw,
    /// The engine's frame cap as the project set it, restored in play.
    project_fps: i32,
    fps_cap: i32,
    /// Whether the engine is in low-processor mode, which `apply_frame_cap`
    /// turns on with the menu cap and for a still frame of play.
    low_processor: bool,
    /// Whether play has been undrawn long enough to stop presenting.
    still: frame::Still,
    /// The project cap tightened by the platform's power policy
    /// (`DevicePower`, set from `platform_services.gd`): the cap in play.
    play_fps: Option<i32>,
    /// When to read the display's safe area again, and what it last said.
    display: DisplayPoll,
    /// Last safe-area insets, in screen pixels. Read on a timer; see
    /// `poll_display`.
    safe: crate::input::Insets,
    /// Drawing work kept between frames. See `render::Cache`.
    cache: Cache,

    /// Key presses, typed text, touches and the back gesture as they arrive,
    /// and pad presses, handed to the core as the next frame's `Intents`.
    /// Polling alone loses a press and release inside one frame.
    events: Vec<Event>,
    /// Pad buttons that went down since the last frame, in engine terms;
    /// `gather_intents` translates them to `input::Pad`.
    pad_queue: Vec<JoyButton>,
    /// The frame's input as the core sees it, kept to reuse its buffers.
    intents: Intents,
    /// The joypads that drive the game: any that has pressed a button or
    /// shown a stick at rest. See `pads::Pads`.
    pads: Pads,
    /// Seconds until the joypad list is checked against the connected ones.
    pad_prune: f64,
    /// Each analog trigger (left, right) is pulled past `TRIGGER_PULL`, on
    /// any pad, as last reported: `Event::Trigger` is sent on the pull.
    triggers: [bool; 2],
    /// On-screen buttons drawn last frame, hit-tested by this frame's touches.
    touch_buttons: Vec<Button>,
    /// One player per `Sound`, in `Sound::ALL` order, so `sound as usize`
    /// finds it. `None` where the file failed to load: that sound is silent.
    audio: Vec<Option<Gd<AudioStreamPlayer>>>,
    /// Master gain last sent by the core; title music adds its own offset.
    audio_db: f32,
    /// Seconds remaining in the title track's linear-amplitude fade-in.
    title_fade: f64,

    /// `--salt-shot <path>`: render a few frames, save the buffer as a PNG at
    /// artwork resolution, and quit. How the pixel output gets checked without
    /// a human at the keyboard.
    shot_path: Option<String>,
    /// Frames processed, drawn or not. A capture waits for at least three.
    frames: u64,
    /// Seconds of wall clock since the node came up, for the dev flags below.
    elapsed: f64,
    /// `--salt-shot-at <seconds>`: when to grab the screenshot.
    shot_at: f64,
    /// `--salt-phone`: the window a phone would have, whatever the real
    /// one is, for captures of the phone's layout on a desktop.
    phone_window: Option<(i32, i32)>,
    /// Present only in the dedicated profiling build; no clocks or samples in
    /// ordinary release builds.
    #[cfg(feature = "profiling")]
    profile: ProfileCapture,
    /// The profiling build's check of the layers on the GPU, and the flat
    /// frame it is checked against. See `profiling::GpuCheck`.
    #[cfg(feature = "profiling")]
    gpu_check: crate::profiling::GpuCheck,
    #[cfg(feature = "profiling")]
    check_frame: (Canvas, Cache, Vec<Button>),
    /// Which of `start_check_scene`'s scenes is being checked.
    #[cfg(feature = "profiling")]
    check_scene: usize,
    /// When this frame's `process` began, to time the frame (`perf`).
    frame_started: Option<std::time::Instant>,
    device_reads: perf::DeviceReads,
    /// The debug frame-time overlay (`perf::Hud`); absent from release
    /// builds, and until `ready`.
    #[cfg(debug_assertions)]
    hud: Option<perf::Hud>,
    /// The overlay shows whatever F1 says: on a phone, or asked for with
    /// `--salt-perf` or `--salt-bench`.
    #[cfg(debug_assertions)]
    hud_forced: bool,
    /// `--salt-bench`: the soak benchmark, while it runs.
    bench: Option<perf::Bench>,
}

#[godot_api]
impl INode2D for SaltLine {
    fn init(base: Base<Node2D>) -> Self {
        SaltLine {
            base,
            g: Game::default(),
            art: Art::default(),
            canvas: Canvas::detailed(320, 180),
            whole: None,
            strips: Vec::new(),
            insets: Vec::new(),
            layers: Layers::default(),
            shadow: Shadow::default(),
            sky: None,
            ground: Vec::new(),
            outline: None,
            backdrop_versions: (0, 0, 0),
            backdrop_drawn: None,
            spans_drawn: [0; STRIPS],
            redraw: Redraw::default(),
            project_fps: 0,
            fps_cap: 0,
            low_processor: false,
            still: frame::Still::default(),
            play_fps: None,
            display: DisplayPoll::default(),
            safe: crate::input::Insets::default(),
            cache: Cache::default(),
            events: Vec::new(),
            pad_queue: Vec::new(),
            intents: Intents::default(),
            pads: Pads::default(),
            pad_prune: 0.0,
            triggers: [false; 2],
            touch_buttons: Vec::new(),
            audio: Vec::new(),
            audio_db: -80.0,
            title_fade: 0.0,
            shot_path: None,
            frames: 0,
            elapsed: 0.0,
            shot_at: crate::cli::DEFAULT_SHOT_AT,
            phone_window: None,
            #[cfg(feature = "profiling")]
            profile: ProfileCapture::new(),
            #[cfg(feature = "profiling")]
            gpu_check: Default::default(),
            #[cfg(feature = "profiling")]
            check_frame: (Canvas::detailed(1, 1), Cache::default(), Vec::new()),
            #[cfg(feature = "profiling")]
            check_scene: 0,
            frame_started: None,
            device_reads: perf::DeviceReads::default(),
            #[cfg(debug_assertions)]
            hud: None,
            #[cfg(debug_assertions)]
            hud_forced: false,
            bench: None,
        }
    }

    fn ready(&mut self) {
        // Imported PNG files become textures in exports. Resolve the icon as a
        // resource too, rather than relying on the engine's raw-image loader.
        // The Linux window/task switcher then uses the same art as the bundles.
        if DisplayServer::singleton().has_feature(godot::classes::display_server::Feature::ICON) {
            if let Ok(icon) = try_load::<godot::classes::Texture2D>("res://art/icon_1024.png") {
                if let Some(mut image) = icon.get_image() {
                    // Large 1024px packaging art exceeds some X11 property
                    // limits. A 256px copy is sufficient for window chrome.
                    image.resize(256, 256);
                    DisplayServer::singleton().set_icon(&image);
                }
            }
        }
        // `--salt-phone` lays the game out as a phone would (touch controls,
        // the rounded corners' pad, a phone's window), for captures.
        let dev = DevArgs::parse(&Self::cmdline_all());
        let phone = dev.phone;
        let tier =
            crate::tier::Tier::detect(Os::singleton().has_feature("shareware"), dev.shareware);
        let mobile = Os::singleton().has_feature("mobile") || phone;
        if phone {
            self.phone_window = Some(crate::cli::PHONE_WINDOW);
        }
        // Aspect::Keep can letterbox on desktop too (16:10, ultrawide and
        // Long Lens). The area outside the one drawn texture is not sky.
        RenderingServer::singleton().set_default_clear_color(Color::BLACK);
        self.art = Art {
            pal: Palette::load(PALETTE_PATH),
            sprites: Some(Sprites::load_all(SPRITE_DIR)),
            title_background: Sprites::load_one(TITLE_BACKGROUND_PATH),
            trial_background: Sprites::load_one(TRIAL_BACKGROUND_PATH),
        };
        // Before reading or recovering any player files. The validation
        // games are in memory and never apply their disk effects.
        if let Some(dir) = DevArgs::parse(&Self::cmdline_all()).validate_engine {
            let result = crate::engine_validation::run(&self.art, &dir);
            match &result {
                Ok(()) => godot_print!("salt-engine-validation: PASS"),
                Err(why) => {
                    godot_error!("salt-engine-validation: FAIL: {why}");
                }
            }
            self.base()
                .get_tree()
                .quit_ex()
                .exit_code(i32::from(result.is_err()))
                .done();
            return;
        }
        self.g = Game::new(mobile, save::load());
        self.g.tier = tier;
        let os = Os::singleton();
        self.g.set_host(
            crate::bug_report::HostInfo {
                os: os.get_name().to_string(),
                arch: std::env::consts::ARCH.into(),
                os_version: os.get_version().to_string(),
                model: os.get_model_name().to_string(),
            },
            os.is_debug_build(),
        );
        // Versus seeds differ from launch to launch: the wall clock, to the
        // microsecond, read here as the date is.
        let micros = (Time::singleton().get_unix_time_from_system() * 1e6) as u64;
        self.g.set_versus_entropy(micros);
        self.find_last_crash();
        self.find_saved_run();
        self.find_saved_match();
        self.find_layouts();
        self.find_history();
        self.setup_audio();
        self.project_fps = Engine::singleton().get_max_fps();
        self.fps_cap = self.project_fps;
        let window = self.window_size();
        self.safe = self.safe_insets(window);
        // And again on the first frame: on a phone the safe area may not be
        // settled yet while the scene is still coming up.
        self.display.invalidate();
        let fx = self.g.fit_screen(
            window,
            (self.safe.left, self.safe.right),
            (self.safe.top, self.safe.bottom),
        );
        self.apply(fx);
        let args = DevArgs::parse(&Self::cmdline_all());
        // Layered at either scale: the layers carry the detailed art too
        // (backdrop). `--salt-flat` draws the reference frame instead.
        self.cache.backdrop.layered = !args.flat;
        #[cfg(feature = "profiling")]
        let args = {
            // Flags from the args file (`profiling::launch_args`), the only
            // way to pass any to the APK.
            let extra = crate::profiling::launch_args();
            let mut args = if extra.is_empty() {
                args
            } else {
                godot_print!("salt-profile: launch args {extra:?}");
                DevArgs::parse(&[Self::cmdline_all(), extra].concat())
            };
            if args.free {
                godot_print!("salt-profile: free play; no forced run");
            } else {
                // A profiling APK is deliberately self-driving so every
                // install starts from the same simulation seed without
                // launch arguments.
                args.seed = Some(crate::profiling::FIXED_SEED);
                args.auto = true;
                godot_print!(
                    "salt-profile: deterministic profiling run; seed={}",
                    crate::profiling::FIXED_SEED
                );
            }
            args
        };
        self.g.today = Self::today();
        self.g.dev.season = args.season;
        if let Some(dir) = args.seasonal_gallery.as_deref() {
            self.seasonal_gallery(dir);
            return;
        }
        if let Some(dir) = args.gallery.as_deref() {
            self.gallery(dir);
            return;
        }
        if let Some(report) =
            crate::custom::fork_report(args.fork_run.as_deref(), args.fork_duel.as_deref())
        {
            godot_print!("{report}");
            self.base().get_tree().quit();
            return;
        }
        self.shot_path = args.shot.clone();
        self.shot_at = args.shot_at;
        let trial_mode = Self::cmdline_all().iter().any(|arg| arg == "--salt-trial");
        let trial_seed = args.seed.unwrap_or(42);
        let mut args = args;
        if args.bench {
            // The same run every time: the autopilot on a fixed seed, which
            // starts the seed again from the title whenever a run ends.
            args.seed = Some(perf::BENCH_SEED);
            args.screen = None;
            args.auto = true;
            self.bench = Some(perf::Bench::new(args.bench_seconds));
            godot_print!(
                "salt-bench: starting; seed={} seconds={:.0} renderer={}",
                perf::BENCH_SEED,
                args.bench_seconds,
                RenderingServer::singleton().get_current_rendering_method()
            );
        }
        #[cfg(debug_assertions)]
        {
            self.hud_forced = args.perf || args.bench || self.g.display.mobile;
            let (hud, layer) = perf::Hud::new();
            self.base_mut().add_child(&layer);
            self.hud = Some(hud);
        }
        if trial_mode {
            args.seed = None;
            args.continue_run = false;
        }
        let fx = self.g.start_dev(&args, Self::today());
        self.apply(fx);
        if trial_mode {
            self.g.start_trial(trial_seed);
            let effects = self.g.take_effects();
            self.apply(effects);
        }
        if let Some(why) = self.g.dev.layout_refused.take() {
            godot_warn!("salt-line: --salt-layout: {why}");
        }
        if !self.art.pal.sampled {
            godot_warn!("salt-line: palette not sampled from art; using the built-in fallback");
        }
    }

    fn process(&mut self, delta: f64) {
        if crash::panicked() {
            self.broken_frame(delta);
            return;
        }
        #[cfg(feature = "profiling")]
        if self.gpu_check.pending() {
            // The viewport now holds the last frame drawn. Map the frame into
            // the viewport's own render target: its stretch and canvas
            // transforms, but not `get_viewport_transform`, which for the
            // root window also moves by the letterbox margin (Godot's
            // `Window::get_final_transform`). The render target holds only
            // the content area, so on a screen wider or taller than the
            // buffer's aspect that margin put the frame off the image.
            let transform = self
                .base()
                .get_viewport()
                .map_or(self.base().get_viewport_transform(), |v| {
                    v.get_stretch_transform() * v.get_canvas_transform()
                })
                * self.base().get_global_transform();
            let origin = transform * Vector2::ZERO;
            let end = transform * Vector2::new(self.canvas.w as f32, self.canvas.h as f32);
            let destination = Rect2::new(origin, end - origin);
            let image = self
                .base()
                .get_viewport()
                .and_then(|v| v.get_texture())
                .and_then(|t| t.get_image());
            if let Some(report) = image.and_then(|i| self.gpu_check.compare(i, destination)) {
                godot_print!("{report}");
                self.check_scene += 1;
                self.start_check_scene();
            }
        }
        let process_started = std::time::Instant::now();
        let frame_ms = self
            .frame_started
            .replace(process_started)
            .map(|then| (process_started - then).as_secs_f64() * 1000.0);
        #[cfg(feature = "profiling")]
        self.profile.begin_frame();
        // The dev clock (`--salt-shot-at`) runs on the capped time the core
        // animates by, so a capture on a slow frame lands at the same point
        // of an animation.
        let capped = resume::frame_delta(delta);
        self.elapsed += capped;
        self.poll_display(capped);
        self.watch_drift(capped);
        self.gather_intents();
        let accel = Input::singleton().get_accelerometer();
        self.g.set_accel([accel.x, accel.y, accel.z]);
        // Keep the crash hook's picture of the run current. Taken before this
        // frame's input is acted on, so a panic inside `fire` still reports
        // the aim it fired. The core gets the raw `delta` and caps it itself.
        let aim = (self.g.play.angle_ticks, self.g.play.power_ticks);
        #[cfg(feature = "profiling")]
        let tick_started = std::time::Instant::now();
        let fx = self.g.tick_with(delta, &self.intents, |g| {
            crash::note(
                g.mode_name(),
                g.play.run.as_ref(),
                (g.play.angle_ticks, g.play.power_ticks),
                // The demo's run was never continued, whatever the
                // player's was; its mode name says it is the demo's.
                g.run_file.resumed && !g.spectating(),
            )
        });
        #[cfg(feature = "profiling")]
        self.profile.record_tick(tick_started.elapsed());
        self.apply(fx);
        self.tick_title_music(capped);
        // A stick held over that moved the aim this frame is a hand on it,
        // however long it has been held: not drift (`Pads::in_use`).
        if self.intents.stick.iter().any(|&held| held)
            && aim != (self.g.play.angle_ticks, self.g.play.power_ticks)
        {
            self.pads.in_use();
        }
        self.prune_pads(capped);
        self.apply_frame_cap();
        #[cfg(feature = "profiling")]
        self.profile
            .start_if_playing(self.g.mode == crate::app::Mode::Playing);
        let rendered = self.redraw.due(self.busy());
        if rendered {
            self.render();
        }
        // After the draw decision, so a frame that is due is never held
        // back by the mode it is about to leave.
        if self.still.frame(rendered) {
            self.apply_frame_cap();
        }
        // Every frame, drawn or not: an undrawn frame is the last one drawn.
        self.maybe_screenshot();
        if let Some(frame_ms) = frame_ms {
            self.measure(frame_ms, process_started.elapsed(), rendered, delta);
        }
        #[cfg(feature = "profiling")]
        {
            self.profile.record_process(process_started.elapsed());
            if let Some(lines) = self.profile.finish_if_due() {
                for line in lines {
                    godot_print!("{line}");
                }
                self.start_check_scene();
            }
        }
    }

    fn draw(&mut self) {
        // Texture storage is physical; destination rectangles remain logical.
        // Detailed flat frames draw at 1/4 their pixel dimensions, and Godot's
        // canvas_items stretch retains those pixels at window resolution.
        // The layered frame draws sky/ground/outline before the overlay,
        // in the same order as Backdrop::composite; they are stored at the
        // frame's scale like it, and drawn at their logical size.
        let scale = self.canvas.scale();
        if let Some(shown) = self.cache.backdrop.shown() {
            // Band by band, only what can show (`backdrop::Band`): each
            // pixel drawn is fill the GPU pays for.
            let s = scale as f32;
            if let Some((tex, sky_h)) = self.sky.as_ref().map(|l| (l.texture.clone(), l.h)) {
                for band in shown.bands {
                    let rows = band.sky_h.min(sky_h / scale) as f32;
                    let (x0, w) = (band.x0 as f32, (band.x1 - band.x0) as f32);
                    if rows > 0.0 && w > 0.0 {
                        self.base_mut().draw_texture_rect_region(
                            &tex,
                            Rect2::new(Vector2::new(x0, 0.0), Vector2::new(w, rows)),
                            Rect2::new(Vector2::new(x0 * s, 0.0), Vector2::new(w * s, rows * s)),
                        );
                    }
                }
            }
            // The ground in chunks: each band's part of the window, cut where
            // the chunks meet, from each chunk's texture.
            let chunks: Vec<_> = self
                .ground
                .iter()
                .map(|(l, _)| l.as_ref().map(|l| (l.texture.clone(), l.h)))
                .collect();
            let layer_w = self.cache.backdrop.ground().0.w;
            if let Some(win) = backdrop::window(shown.ground_x(), shown.w, layer_w) {
                let chunk = backdrop::GROUND_CHUNK;
                for band in shown.bands {
                    // The band's part of the window, in buffer columns, and
                    // the layer columns it shows.
                    let (a, b) = (band.x0.max(win.dst_x), band.x1.min(win.dst_x + win.w));
                    if b <= a {
                        continue;
                    }
                    let la = win.src_x + a - win.dst_x;
                    let lb = la + (b - a);
                    for i in la / chunk..=(lb - 1) / chunk {
                        let Some(Some((tex, h))) = chunks.get(i as usize).cloned() else {
                            continue;
                        };
                        let rows = (h - band.ground_top) as f32;
                        if rows <= 0.0 {
                            continue;
                        }
                        let (p0, p1) = (la.max(i * chunk), lb.min((i + 1) * chunk));
                        let (dst_x, src_x, w) = (
                            (a + p0 - la) as f32,
                            (p0 - i * chunk) as f32,
                            (p1 - p0) as f32,
                        );
                        let top = band.ground_top as f32;
                        self.base_mut().draw_texture_rect_region(
                            &tex,
                            Rect2::new(Vector2::new(dst_x, top / s), Vector2::new(w, rows / s)),
                            Rect2::new(Vector2::new(src_x * s, top), Vector2::new(w * s, rows)),
                        );
                    }
                }
            }
            if let Some(outline) = self.outline.as_ref().filter(|_| shown.outline) {
                // The flashes sit in the outer three buffer pixels
                // (`Backdrop::outline`, `outline_backed`): a collapse's line
                // on the middle one, a hit's backing on the other two. Draw
                // that border, not the transparent middle.
                let tex = outline.texture.clone();
                let (w, h) = (outline.w / scale, outline.h / scale);
                let edges = [
                    (0, 0, w, 3),
                    (0, h - 3, w, 3),
                    (0, 3, 3, h - 6),
                    (w - 3, 3, 3, h - 6),
                ];
                for (x, y, ew, eh) in edges {
                    if ew <= 0 || eh <= 0 {
                        continue;
                    }
                    let (x, y, ew, eh) = (x as f32, y as f32, ew as f32, eh as f32);
                    self.base_mut().draw_texture_rect_region(
                        &tex,
                        Rect2::new(Vector2::new(x, y), Vector2::new(ew, eh)),
                        Rect2::new(Vector2::new(x * s, y * s), Vector2::new(ew * s, eh * s)),
                    );
                }
            }
        }
        // Strip by strip, each column from one texture only: the strip's
        // inset within the inset's columns, and elsewhere its base, which
        // is its own texture if shown (`Layers`), else the whole-frame
        // texture. The frame may be
        // transparent, and a strip must not let the whole-frame texture's
        // older pixels show through it. Layered, only a strip's tiles with
        // anything on them are drawn (`overlay_spans`): every pixel drawn
        // is fill the GPU pays for, and a transparent one changes nothing.
        let spans = self.overlay_spans();
        let s = self.canvas.scale() as f32;
        let whole = self.whole.as_ref().map(|l| (l.texture.clone(), l.h));
        let strips: Vec<_> = self
            .strips
            .iter()
            .map(|l| (l.texture.clone(), l.y, l.h))
            .collect();
        let frame_w = self.canvas.pixel_w();
        for (i, tiles) in spans.into_iter().enumerate() {
            if tiles == 0 {
                continue;
            }
            let (tex, y, h, src_y) = if self.layers.shown(i) {
                let Some((tex, y, h)) = strips.get(i).cloned() else {
                    continue;
                };
                (tex, y, h, 0)
            } else {
                let Some((tex, whole_h)) = whole.clone() else {
                    continue;
                };
                let (y0, y1) = strips::rows(whole_h, i);
                (tex, y0, y1 - y0, y0)
            };
            let (y, h) = (y as f32, h as f32);
            // The strip's inset, if it has one: its columns come from the
            // inset's texture, not the base (`strips::Layers`).
            let inset = self.layers.inset(i).and_then(|x| {
                let l = self.insets.get(i)?;
                Some((l.texture.clone(), x, x + l.w))
            });
            for (t0, t1) in strips::tile_runs(tiles) {
                let (x0, x1) = (
                    strips::tile_columns(frame_w, t0).0,
                    strips::tile_columns(frame_w, t1 - 1).1,
                );
                // Columns `a..b` of the strip from `tex`, whose column 0 is
                // the frame's column `tex_x`, at row `tex_y` of it.
                let mut part = |tex: &Gd<ImageTexture>, a: i32, b: i32, tex_x: i32, tex_y: i32| {
                    if b <= a {
                        return;
                    }
                    let (x, w) = (a as f32, (b - a) as f32);
                    self.base_mut().draw_texture_rect_region(
                        tex,
                        Rect2::new(Vector2::new(x / s, y / s), Vector2::new(w / s, h / s)),
                        Rect2::new(
                            Vector2::new((a - tex_x) as f32, tex_y as f32),
                            Vector2::new(w, h),
                        ),
                    );
                };
                match &inset {
                    Some((inset, i0, i1)) => {
                        part(&tex, x0, x1.min(*i0), 0, src_y);
                        part(inset, x0.max(*i0), x1.min(*i1), *i0, 0);
                        part(&tex, x0.max(*i1), x1, 0, src_y);
                    }
                    None => part(&tex, x0, x1, 0, src_y),
                }
            }
        }
    }

    fn input(&mut self, event: Gd<InputEvent>) {
        let event = match event.try_cast::<InputEventMouseMotion>() {
            // Nothing follows the mouse.
            Ok(_) => return,
            Err(event) => event,
        };
        let event = match event.try_cast::<InputEventJoypadMotion>() {
            // Stick deflection is polled; `busy` keeps frames coming while
            // one is held over.
            Ok(motion) => {
                if let Some(t) = trigger_slot(motion.get_axis()) {
                    // An edge only, so a trigger resting past halfway is
                    // not input every frame.
                    let pulled = motion.get_axis_value() > TRIGGER_PULL;
                    if pulled && !self.triggers[t] {
                        self.events.push(Event::Trigger);
                        self.redraw.mark();
                    }
                    self.triggers[t] = pulled;
                    return;
                }
                let axis = match motion.get_axis() {
                    JoyAxis::LEFT_X => 0,
                    JoyAxis::LEFT_Y => 1,
                    _ => usize::MAX,
                };
                self.pads
                    .motion(motion.get_device(), axis, motion.get_axis_value());
                return;
            }
            Err(event) => event,
        };
        self.redraw.mark();
        let event = match event.try_cast::<InputEventKey>() {
            Ok(key) => {
                if key.is_pressed() && !key.is_echo() {
                    self.events.push(key_event(&key));
                }
                return;
            }
            Err(event) => event,
        };
        let event = match event.try_cast::<InputEventJoypadButton>() {
            Ok(button) => {
                if button.is_pressed() {
                    self.pads.button(button.get_device());
                    self.pad_queue.push(button.get_button_index());
                }
                return;
            }
            Err(event) => event,
        };
        let event = match event.try_cast::<InputEventScreenDrag>() {
            Ok(drag) => {
                let local = self
                    .base()
                    .make_input_local(&drag.clone().upcast::<InputEvent>());
                let pos = local
                    .try_cast::<InputEventScreenDrag>()
                    .map(|d| d.get_position())
                    .unwrap_or_else(|_| drag.get_position());
                self.events.push(Event::FingerMoved {
                    index: drag.get_index(),
                    x: pos.x,
                    y: pos.y,
                });
                return;
            }
            Err(event) => event,
        };
        let Ok(touch) = event.try_cast::<InputEventScreenTouch>() else {
            return;
        };
        let index = touch.get_index();
        if touch.is_canceled() {
            self.events.push(Event::FingerCanceled { index });
            return;
        }
        // Godot delivers viewport coordinates after window stretch and
        // letterboxing. Account for the node's canvas transform as well;
        // texture destination rectangles and core input are both logical.
        let local = self
            .base()
            .make_input_local(&touch.clone().upcast::<InputEvent>());
        let pos = local
            .try_cast::<InputEventScreenTouch>()
            .map(|t| t.get_position())
            .unwrap_or_else(|_| touch.get_position());
        self.events.push(if touch.is_pressed() {
            Event::FingerDown {
                index,
                x: pos.x,
                y: pos.y,
            }
        } else {
            Event::FingerUp { index }
        });
    }

    fn on_notification(&mut self, what: CanvasItemNotification) {
        match what {
            CanvasItemNotification::WM_GO_BACK_REQUEST => {
                self.events.push(Event::Back);
                self.redraw.mark();
            }
            CanvasItemNotification::WM_WINDOW_FOCUS_OUT
            | CanvasItemNotification::APPLICATION_FOCUS_OUT => {
                // Handled now, not at the next frame, which may be a long
                // way off. The events queued so far happened first, so they
                // go with it rather than being taken after it.
                let pending = std::mem::take(&mut self.events);
                let fx = self.g.focus_lost(&pending);
                self.apply(fx);
            }
            // The display may have turned, or grown a cutout, while away.
            CanvasItemNotification::WM_WINDOW_FOCUS_IN
            | CanvasItemNotification::APPLICATION_FOCUS_IN
            | CanvasItemNotification::APPLICATION_RESUMED => {
                self.g.focus_gained();
                self.display.invalidate();
                self.redraw.mark();
            }
            // Pending settings go to disk before the app can be killed: a
            // phone may never resume a paused app, and a close is final.
            CanvasItemNotification::APPLICATION_PAUSED => {
                self.end_bench("paused");
                let pending = std::mem::take(&mut self.events);
                let fx = self.g.app_paused(&pending);
                self.apply(fx);
            }
            CanvasItemNotification::WM_CLOSE_REQUEST | CanvasItemNotification::EXIT_TREE => {
                self.end_bench("closed");
                let pending = std::mem::take(&mut self.events);
                let fx = self.g.closing(&pending);
                self.apply(fx);
            }
            _ => {}
        }
    }
}

#[godot_api]
impl SaltLine {
    /// The platform's frame cap from its power state (0 is none): see the
    /// `device_power` addon. The tighter of it and the project's cap is used
    /// in play; menus still drop to `frame::IDLE_FPS`.
    #[func]
    fn set_platform_fps_cap(&mut self, cap: i32) {
        let play = frame::tighter_cap(self.project_fps, cap);
        if self.play_fps == Some(play) {
            return;
        }
        self.play_fps = Some(play);
        self.apply_frame_cap();
        godot_print!(
            "Power frame cap: platform={cap}, play_cap={play}, effective_cap={}",
            self.fps_cap
        );
    }

    /// Presentation-only state for optional desktop services. A paused run
    /// releases GameMode, and neither the attract demo nor the error screen
    /// asks for it; neither the service nor this query enters the sim.
    #[func]
    fn is_active_play(&self) -> bool {
        self.g.active_play()
    }
}

// ------------------------------------------------------------------ effects

impl SaltLine {
    /// End the app. iOS ignores `SceneTree::quit` (apps there are meant to
    /// be closed from the home screen), so there the process exits itself
    /// (`perf::device::exit_now`), after the writes a close would make: no
    /// `EXIT_TREE` follows. After a panic `apply` still writes nothing.
    fn quit(&mut self) {
        #[cfg(target_os = "ios")]
        {
            let pending = std::mem::take(&mut self.events);
            let fx = self.g.closing(&pending);
            self.apply(fx);
            perf::device::exit_now();
        }
        #[cfg(not(target_os = "ios"))]
        self.base().get_tree().quit();
    }

    /// Carry out what the core asked for, in the order it asked.
    fn apply(&mut self, fx: Vec<Effect>) {
        // One pulse a batch, the strongest: a new one cuts the last off.
        let mut pulse: Option<crate::haptics::Haptic> = None;
        for effect in fx {
            // Nothing is written after a panic, even what was queued before
            // it. See `app`'s module docs.
            if !effect.survives_panic() && crash::panicked() {
                continue;
            }
            match effect {
                Effect::Pulse(h) => pulse = Some(crate::haptics::stronger(pulse, h)),
                Effect::Play(sound) => {
                    if let Some(player) =
                        self.audio.get_mut(sound as usize).and_then(Option::as_mut)
                    {
                        player.play();
                    }
                }
                Effect::Volume(db) => {
                    self.audio_db = db;
                    for (index, player) in self.audio.iter_mut().enumerate() {
                        if let Some(player) = player {
                            let gain = if index == Sound::Title as usize {
                                title_volume_db(db)
                            } else {
                                db
                            };
                            player.set_volume_db(gain);
                        }
                    }
                }
                Effect::HoldSfx(held) => {
                    for (index, player) in self.audio.iter_mut().enumerate() {
                        if index == Sound::Title as usize {
                            continue;
                        }
                        if let Some(player) = player {
                            player.set_stream_paused(held);
                        }
                    }
                }
                Effect::TitleMusic(on) => {
                    if let Some(player) = self
                        .audio
                        .get_mut(Sound::Title as usize)
                        .and_then(Option::as_mut)
                    {
                        if on {
                            if !player.is_playing() {
                                self.title_fade = TITLE_FADE_SECONDS;
                                player.set_volume_db(-80.0);
                                player.play();
                            }
                        } else {
                            self.title_fade = 0.0;
                            player.stop();
                        }
                    }
                }
                Effect::Redraw => self.redraw.mark(),
                Effect::RecheckDisplay => self.display.invalidate(),
                Effect::Buffer { w, h, letterbox } => {
                    self.canvas.resize(w, h);
                    if let Some(mut window) = self.base().get_window() {
                        window.set_content_scale_size(Vector2i::new(
                            w + letterbox.left + letterbox.right,
                            h + letterbox.top + letterbox.bottom,
                        ));
                    }
                    self.base_mut()
                        .set_position(Vector2::new(letterbox.left as f32, letterbox.top as f32));
                }
                Effect::Aspect(aspect) => {
                    let aspect = match aspect {
                        Aspect::Expand => ContentScaleAspect::EXPAND,
                        Aspect::Keep => ContentScaleAspect::KEEP,
                    };
                    if let Some(mut window) = self.base().get_window() {
                        window.set_content_scale_aspect(aspect);
                    }
                }
                Effect::Clipboard(text) => {
                    DisplayServer::singleton().clipboard_set(&GString::from(text.as_str()));
                }
                Effect::ReadClipboard => {
                    let text = DisplayServer::singleton().clipboard_get().to_string();
                    let fx = self.g.pasted(&text);
                    self.apply(fx);
                }
                Effect::Quit => self.quit(),
                Effect::Store(Store::Layouts { text, why }) => {
                    // The slot file, written whole and atomically as the
                    // save is; the outcome goes back to the core at once.
                    let ok = save::write(LAYOUTS_PATH, LAYOUTS_TEMP_PATH, &text);
                    let fx = self.g.stored(Store::Layouts { text, why }, ok);
                    self.apply(fx);
                }
                Effect::Store(why) => {
                    // A finished log goes before its score, and the score
                    // only once the log is confirmed gone.
                    let cleared = why.clear().is_none_or(|text| {
                        let ok = resume::replace(&mut UserFiles, text);
                        if !ok {
                            godot_warn!(
                                "salt-line: could not clear {RUN_PATH}; not scoring beside it"
                            );
                        }
                        ok
                    });
                    let ok = cleared && save::store(&self.g.save_to_store(&why));
                    // The outcome goes straight back to the core, and what
                    // it asks for in reply is applied now, ahead of the rest
                    // of this list: a failed score's `RunFile::Write`, which
                    // keeps its log, must land before anything queued after
                    // the score.
                    let fx = self.g.stored(why, ok);
                    self.apply(fx);
                }
                Effect::RunFile(RunFile::Write(text)) => {
                    resume::replace(&mut UserFiles, &text);
                }
                Effect::RunFile(RunFile::Restore) => {
                    save::rename(RUN_LOADING_PATH, RUN_PATH);
                }
                Effect::RunFile(RunFile::Discard) => Self::discard_run_file(),
                Effect::RunFile(RunFile::Abandon(why)) => match why {
                    Abandoned::Interrupted => {
                        godot_warn!(
                            "salt-line: discarding {RUN_LOADING_PATH}: a rebuild did not finish"
                        );
                        resume::drop_set_aside(&mut UserFiles);
                    }
                    Abandoned::Unreadable(why) => {
                        godot_warn!("salt-line: discarding {RUN_PATH}: {why:?}");
                        Self::discard_run_file();
                    }
                },
                Effect::DraftFile(DraftFile::Write(text)) => {
                    resume::replace_at(&mut UserFiles, DRAFT_FILES, &text);
                }
                Effect::DraftFile(DraftFile::Restore) => {
                    save::rename(DRAFT_LOADING_PATH, DRAFT_PATH);
                }
                Effect::DraftFile(DraftFile::Discard) => {
                    if !resume::replace_at(&mut UserFiles, DRAFT_FILES, "") {
                        godot_warn!("salt-line: could not delete or blank {DRAFT_PATH}");
                    }
                }
                Effect::DraftFile(DraftFile::Abandon(why)) => match why {
                    Abandoned::Interrupted => {
                        godot_warn!(
                            "salt-line: discarding {DRAFT_LOADING_PATH}: a read did not finish"
                        );
                        resume::drop_set_aside_at(&mut UserFiles, DRAFT_FILES);
                    }
                    Abandoned::Unreadable(why) => {
                        godot_warn!("salt-line: discarding {DRAFT_PATH}: {why:?}");
                        resume::replace_at(&mut UserFiles, DRAFT_FILES, "");
                    }
                },
                Effect::MatchFile(MatchFile::Write(text)) => {
                    resume::replace_at(&mut UserFiles, MATCH_FILES, &text);
                }
                Effect::MatchFile(MatchFile::Restore) => {
                    save::rename(MATCH_LOADING_PATH, MATCH_PATH);
                }
                Effect::MatchFile(MatchFile::Discard) => Self::discard_match_file(),
                Effect::MatchFile(MatchFile::Abandon(why)) => match why {
                    Abandoned::Interrupted => {
                        godot_warn!(
                            "salt-line: discarding {MATCH_LOADING_PATH}: a rebuild did not finish"
                        );
                        resume::drop_set_aside_at(&mut UserFiles, MATCH_FILES);
                    }
                    Abandoned::Unreadable(why) => {
                        godot_warn!("salt-line: discarding {MATCH_PATH}: {why:?}");
                        Self::discard_match_file();
                    }
                },
                // Android: the window's FLAG_KEEP_SCREEN_ON, which counts only
                // while the window is visible. iOS: the idle timer. Desktop:
                // holds off the screensaver and display sleep (an inhibitor on
                // Linux, a power assertion on macOS, SetThreadExecutionState
                // on Windows).
                Effect::ScreenAwake(on) => DisplayServer::singleton().screen_set_keep_on(on),
                // The history of finished runs and matches, written whole
                // and atomically; a failed write loses only the newest
                // replay, and is logged by `save::write`.
                Effect::History(text) => {
                    save::write(HISTORY_PATH, HISTORY_TEMP_PATH, &text);
                }
                Effect::TrialReplay(text) => {
                    save::write(save::TRIAL_REPLAY_PATH, save::TRIAL_REPLAY_TEMP_PATH, &text);
                }
                Effect::CaptureBugScreenshot => self.capture_bug_screenshot(),
                Effect::OpenUrl(url) => {
                    let err = Os::singleton().shell_open(&GString::from(url.as_str()));
                    if err != godot::global::Error::OK {
                        godot_warn!("salt-line: could not open {url}: {err:?}");
                    }
                }
                Effect::CrashReport(CrashReport::Retire) => {
                    if let (Some(from), Some(to)) = (
                        save::on_disk(crash::REPORT_PATH),
                        save::on_disk(crash::OLD_REPORT_PATH),
                    ) {
                        if let Err(e) = std::fs::rename(&from, &to) {
                            godot_warn!("salt-line: could not move {}: {e}", crash::REPORT_PATH);
                        }
                    }
                }
            }
        }
        // A phone, and a person holding it: the soak benchmark and the
        // profiling build drive the gun themselves, and a motor running
        // through a capture would change what it measures.
        let held = self.g.display.mobile && self.bench.is_none() && !cfg!(feature = "profiling");
        if let Some(h) = pulse.filter(|_| held) {
            let p = h.pulse();
            Input::singleton()
                .vibrate_handheld_ex()
                .duration_ms(p.ms)
                .amplitude(p.strength)
                .done();
        }
    }
}

// ------------------------------------------------------------------ launch

/// The run files on `user://`, through `save`, for `resume`'s rules.
struct UserFiles;

impl resume::RunFiles for UserFiles {
    fn read(&self, path: &str) -> Option<String> {
        save::read(path)
    }
    fn exists(&self, path: &str) -> bool {
        save::exists(path)
    }
    fn write(&mut self, main: &str, temp: &str, text: &str) -> bool {
        save::write(main, temp, text)
    }
    fn rename(&mut self, from: &str, to: &str) -> bool {
        save::rename(from, to)
    }
    fn remove(&mut self, path: &str) {
        save::remove(path);
    }
}

impl SaltLine {
    /// Leave no run to resume or score (`resume::discard`).
    fn discard_run_file() {
        if !resume::discard(&mut UserFiles) {
            godot_warn!("salt-line: could not delete or blank {RUN_PATH}");
        }
    }

    /// Leave no versus match to resume.
    fn discard_match_file() {
        if !resume::replace_at(&mut UserFiles, MATCH_FILES, "") {
            godot_warn!("salt-line: could not delete or blank {MATCH_PATH}");
        }
    }
}

impl SaltLine {
    /// Days since the Unix epoch. The clock is read here, in the presentation
    /// layer — nothing in the sim ever touches system time.
    fn today() -> u64 {
        let secs = Time::singleton().get_unix_time_from_system();
        (secs / 86400.0).floor().max(0.0) as u64
    }

    /// Pick up a report the last session left, for the title screen to offer.
    fn find_last_crash(&mut self) {
        let Some(path) = save::on_disk(crash::REPORT_PATH) else {
            return;
        };
        crash::set_report_file(path.clone());
        let report = std::fs::read_to_string(path)
            .ok()
            .filter(|t| !t.trim().is_empty());
        self.g.set_last_crash(report);
    }

    /// Hand the core whatever saved run there is.
    ///
    /// The file is moved aside to `RUN_LOADING_PATH` before the core rebuilds
    /// it, and only put back once the rebuild succeeds, so a log that brings
    /// the sim down costs one crash, not one every launch. Which copy, and
    /// the move, are `resume::take_saved`.
    fn find_saved_run(&mut self) {
        let Some(found) = resume::take_saved(&mut UserFiles) else {
            return;
        };
        let fx = self.g.saved_run(found);
        self.apply(fx);
    }

    /// Hand the core whatever suspended versus match there is, moved aside
    /// first exactly as the run is (`resume::take_aside` at
    /// `match_log::MATCH_FILES`).
    fn find_saved_match(&mut self) {
        let Some(found) = resume::take_aside(&mut UserFiles, MATCH_FILES, match_log::sound) else {
            return;
        };
        let fx = self.g.saved_match(found);
        self.apply(fx);
    }

    /// Hand the core the player's saved layouts (the slot file, or its
    /// temporary copy if a write died before its rename, chosen as the
    /// save's is) and the editor's draft, set aside first as the match is.
    fn find_layouts(&mut self) {
        let (guard, main, temp) =
            Self::guarded_text(LAYOUTS_PATH, LAYOUTS_TEMP_PATH, layouts_file::sound);
        match guard {
            durable::Guard::Keep => self.g.mark_layouts_unreadable(),
            durable::Guard::Use(durable::Pick::Main) => self.g.set_layouts(main.as_deref()),
            durable::Guard::Use(durable::Pick::Temp) => self.g.set_layouts(temp.as_deref()),
            durable::Guard::Use(durable::Pick::Empty) => self.g.set_layouts(None),
        }
        let Some(found) =
            resume::take_aside(&mut UserFiles, DRAFT_FILES, layouts_file::draft_sound)
        else {
            return;
        };
        let fx = self.g.saved_draft(found);
        self.apply(fx);
    }

    /// Hand the core the history of finished runs and matches (DESIGN §9):
    /// the file, or its temporary copy if a write died before its rename,
    /// chosen as the slot file's is. Read only: nothing in it is replayed
    /// until a row is chosen, and that is checked first (`history`).
    fn find_history(&mut self) {
        let (guard, main, temp) =
            Self::guarded_text(HISTORY_PATH, HISTORY_TEMP_PATH, history::sound);
        match guard {
            durable::Guard::Keep => self.g.mark_history_unreadable(),
            durable::Guard::Use(durable::Pick::Main) => self.g.set_history(main.as_deref()),
            durable::Guard::Use(durable::Pick::Temp) => self.g.set_history(temp.as_deref()),
            durable::Guard::Use(durable::Pick::Empty) => self.g.set_history(None),
        }
    }

    /// The text of `main` and `temp`, and which to trust. A file that is
    /// there but could not be read, with no readable copy, is `Guard::Keep`:
    /// the next write must not replace it (`durable::guard_by`).
    fn guarded_text(
        main_path: &str,
        temp_path: &str,
        sound: impl Fn(&str) -> bool,
    ) -> (durable::Guard, Option<String>, Option<String>) {
        let main = save::read(main_path);
        let temp = save::read(temp_path);
        let guard = durable::guard_by(
            main.as_deref(),
            save::exists(main_path),
            temp.as_deref(),
            save::exists(temp_path),
            sound,
        );
        (guard, main, temp)
    }

    fn setup_audio(&mut self) {
        self.audio.clear();
        for sound in Sound::ALL {
            let path = format!("res://art/audio/{}.wav", sound.file());
            let Some(resource) = ResourceLoader::singleton().load(&path) else {
                godot_warn!("salt-line: missing procedural sound {path}");
                self.audio.push(None);
                continue;
            };
            let Ok(stream) = resource.try_cast::<AudioStream>() else {
                godot_warn!("salt-line: could not load sound {path}");
                self.audio.push(None);
                continue;
            };
            let mut player = AudioStreamPlayer::new_alloc();
            player.set_stream(&stream);
            self.base_mut().add_child(&player);
            self.audio.push(Some(player));
        }
        let db = self.g.volume_db();
        self.apply(vec![
            Effect::Volume(db),
            Effect::TitleMusic(self.g.title_music_playing()),
        ]);
    }

    /// Keep title playback continuous even on backends that ignore the WAV
    /// loop flag, and ease in only when the track is deliberately started.
    /// A fallback restart after the natural end is already at the settled
    /// level, so the loop does not pulse every fourteen seconds.
    fn tick_title_music(&mut self, delta: f64) {
        if !self.g.title_music_playing() {
            return;
        }
        let target = title_volume_db(self.audio_db);
        let Some(player) = self
            .audio
            .get_mut(Sound::Title as usize)
            .and_then(Option::as_mut)
        else {
            return;
        };
        if !player.is_playing() {
            self.title_fade = 0.0;
            player.set_volume_db(target);
            player.play();
            return;
        }
        if self.title_fade > 0.0 {
            self.title_fade = (self.title_fade - delta).max(0.0);
            let progress = (1.0 - self.title_fade / TITLE_FADE_SECONDS) as f32;
            let db = if progress <= 0.0 {
                -80.0
            } else {
                (target + 20.0 * progress.log10()).max(-80.0)
            };
            player.set_volume_db(db);
        }
    }

    /// Every argument, whether it arrived before or after `--`.
    pub(crate) fn cmdline_all() -> Vec<String> {
        let os = Os::singleton();
        let mut joined: Vec<String> = os
            .get_cmdline_user_args()
            .as_slice()
            .iter()
            .map(|s| s.to_string())
            .collect();
        joined.extend(
            os.get_cmdline_args()
                .as_slice()
                .iter()
                .map(|s| s.to_string()),
        );
        joined
    }

    /// `--salt-gallery <dir>`: render one frame per shape template, plus a
    /// damaged variant of each, and quit. See `Game::gallery`.
    fn gallery(&mut self, dir: &str) {
        for (name, run) in Game::gallery(self.g.display.buffer_w as usize) {
            let Some(run) = run else {
                godot_warn!("salt-line: no {name} screen found");
                continue;
            };
            self.g.show_gallery_run(run);
            render::play(
                &self.g,
                &self.art,
                &mut self.canvas,
                &mut self.touch_buttons,
                &mut self.cache,
            );
            self.save_canvas(&format!("{dir}/{name}.png"));
        }
        self.base().get_tree().quit();
    }

    fn seasonal_gallery(&mut self, dir: &str) {
        use crate::seasonal::Seasonal;
        use salt_line_sim::run::{RunState, StructState, StructureKind};
        // Same generated screen in every image; only the visible state and
        // cosmetic preference vary. This review scene is never saved.
        let width = self.g.display.buffer_w as usize;
        let run = (0..6000)
            .map(|seed| RunState::new(seed, width))
            .find(|run| {
                run.screen
                    .structures
                    .iter()
                    .any(|s| s.kind == StructureKind::WaterTower)
            });
        let Some(run) = run else {
            godot_warn!("salt-line: no water tower found for seasonal gallery");
            self.base().get_tree().quit();
            return;
        };
        for season in [
            Seasonal::Off,
            Seasonal::Halloween,
            Seasonal::Thanksgiving,
            Seasonal::Christmas,
        ] {
            self.g.dev.season = Some(season);
            for (name, state) in [
                ("intact", StructState::Intact),
                ("leaning", StructState::Leaning),
                ("collapsed", StructState::Collapsed),
            ] {
                let mut frame = run.clone();
                for structure in &mut frame.screen.structures {
                    if structure.kind == StructureKind::WaterTower {
                        structure.state = state;
                    }
                }
                self.g.show_gallery_run(frame);
                render::play(
                    &self.g,
                    &self.art,
                    &mut self.canvas,
                    &mut self.touch_buttons,
                    &mut self.cache,
                );
                self.save_canvas(&format!("{dir}/{}_{}.png", season.token(), name));
            }
        }
        self.g.dev.season = None;
        self.g.mode = crate::app::Mode::Controls;
        for touch in [false, true] {
            self.g.input.touch_active = touch;
            self.g.save.touch_aim = Some(crate::save_format::TouchAim::Drag);
            render::frame(
                &self.g,
                &self.art,
                &mut self.canvas,
                &mut self.touch_buttons,
                &mut self.cache,
            );
            self.save_canvas(&format!(
                "{dir}/controls_{}.png",
                if touch { "touch" } else { "keys" }
            ));
        }
        self.base().get_tree().quit();
    }
}

// ---------------------------------------------------------------- per frame

impl SaltLine {
    fn window_size(&self) -> (i32, i32) {
        if let Some(w) = self.phone_window {
            return w;
        }
        let size = DisplayServer::singleton().window_get_size();
        (size.x, size.y)
    }

    /// Follow the display every frame from the window size, which is cheap,
    /// and the cutout, which is re-read only when the size changes, focus
    /// comes back, a run ends or a second has passed: the safe area is a
    /// platform round trip on a phone. The core decides what the buffer
    /// makes of them.
    fn poll_display(&mut self, delta: f64) {
        let size = self.window_size();
        if self.display.check(size, delta) {
            self.safe = self.safe_insets(size);
        }
        self.intents.window = size;
        self.intents.cutout = (self.safe.left, self.safe.right);
        self.intents.safe_vertical = (self.safe.top, self.safe.bottom);
    }

    /// Screen pixels outside the display safe area. On a phone held landscape
    /// the camera hole is a side and the home indicator is the bottom. Only
    /// asked on mobile, where the window is the whole display; on a desktop
    /// the "safe area" is the monitor's, not the window's.
    fn safe_insets(&self, (win_x, win_y): (i32, i32)) -> crate::input::Insets {
        if !self.g.display.mobile || win_x <= 0 || win_y <= 0 {
            return crate::input::Insets::default();
        }
        let safe = DisplayServer::singleton().get_display_safe_area();
        if safe.size.x <= 0 || safe.size.y <= 0 {
            return crate::input::Insets::default();
        }
        // A wild rect must not collapse the playfield. A quarter of the
        // window is more than any camera hole or home indicator.
        let quarter_x = win_x / 4;
        let quarter_y = win_y / 4;
        crate::input::Insets {
            left: safe.position.x.clamp(0, quarter_x),
            right: (win_x - safe.position.x - safe.size.x).clamp(0, quarter_x),
            top: safe.position.y.clamp(0, quarter_y),
            bottom: (win_y - safe.position.y - safe.size.y).clamp(0, quarter_y),
        }
    }

    /// One frame's timing, for the overlay and the benchmark (`perf`). The
    /// monitors read here (draw calls, video memory) describe the frame the
    /// renderer last finished, one behind the one just processed.
    fn measure(&mut self, frame_ms: f64, process: std::time::Duration, rendered: bool, delta: f64) {
        #[cfg(not(debug_assertions))]
        if self.bench.is_none() {
            return;
        }
        let mut sample = perf::Sample::read(frame_ms, process.as_secs_f64() * 1000.0, rendered);
        self.device_reads.fill(&mut sample);
        #[cfg(debug_assertions)]
        if let Some(hud) = self.hud.as_mut() {
            hud.update(self.hud_forced || self.g.debug, &sample, delta);
        }
        #[cfg(not(debug_assertions))]
        let _ = delta;
        if let Some(bench) = self.bench.as_mut() {
            bench.record(sample);
            if bench.finish_if_due() {
                self.end_bench("done");
                self.quit();
            }
        }
    }

    /// Write the benchmark's frames, if one is running, and stop it. `why`
    /// names the file: `done` for a full run, `paused` or `closed` for one
    /// cut short, which is still worth reading.
    fn end_bench(&mut self, why: &str) {
        let Some(bench) = self.bench.take() else {
            return;
        };
        godot_print!("{}", bench.summary_line());
        let stamp = Time::singleton().get_unix_time_from_system() as u64;
        let path = format!("{}/bench-{stamp}-{why}.csv", perf::BENCH_DIR);
        let made = godot::classes::DirAccess::make_dir_recursive_absolute(perf::BENCH_DIR);
        if made != godot::global::Error::OK
            || !save::write(&path, &format!("{path}.new"), &bench.csv())
        {
            godot_warn!("salt-bench: could not write {path}");
            return;
        }
        let shown = save::on_disk(&path).map_or(path.clone(), |p| p.display().to_string());
        godot_print!("salt-bench: wrote {shown}");
    }

    /// Once per frame, before the core reads any action: this frame's
    /// presses are the ones queued since the last, with what is held now.
    fn gather_intents(&mut self) {
        let input = Input::singleton();
        let mut i = std::mem::take(&mut self.intents);
        i.clear();
        i.events.append(&mut self.events);
        i.keys_held.extend(
            KEYS.iter()
                .filter(|(_, k)| input.is_key_pressed(*k))
                .map(|(c, _)| *c),
        );
        i.pads.extend(self.pad_queue.drain(..).filter_map(core_pad));
        for (c, b) in PADS {
            if self
                .pads
                .iter()
                .any(|p| input.is_joy_button_pressed(p.device, b))
            {
                i.pads_held.push(c);
            }
        }
        i.stick = [
            self.stick_held(JoyAxis::LEFT_X, -1.0),
            self.stick_held(JoyAxis::LEFT_X, 1.0),
            self.stick_held(JoyAxis::LEFT_Y, -1.0),
            self.stick_held(JoyAxis::LEFT_Y, 1.0),
        ];
        i.today = Self::today();
        self.intents = i;
    }

    /// Once a second, forget joypads that have been unplugged.
    fn prune_pads(&mut self, delta: f64) {
        self.pad_prune -= delta;
        if self.pad_prune > 0.0 {
            return;
        }
        self.pad_prune = 1.0;
        let connected: Vec<i32> = Input::singleton()
            .get_connected_joypads()
            .iter_shared()
            .map(|d| d as i32)
            .collect();
        self.pads.retain_connected(&connected);
    }

    /// Disarm a stick axis that has sat pushed too long to be a hand on it
    /// (`Pads::tick`), before this frame reads the stick.
    fn watch_drift(&mut self, delta: f64) {
        let input = Input::singleton();
        self.pads.tick(delta, |device, slot| {
            let axis = if slot == 0 {
                JoyAxis::LEFT_X
            } else {
                JoyAxis::LEFT_Y
            };
            input.get_joy_axis(device, axis)
        });
    }

    /// The stick is pushed past the threshold on any joypad whose stick has
    /// been seen at rest.
    fn stick_held(&self, axis: JoyAxis, sign: f32) -> bool {
        let slot = if axis == JoyAxis::LEFT_X { 0 } else { 1 };
        let input = Input::singleton();
        self.pads
            .iter()
            .filter(|p| p.armed[slot])
            .any(|p| input.get_joy_axis(p.device, axis) * sign > crate::pads::PUSH)
    }

    /// Something on screen is moving or being held, so every frame draws.
    fn busy(&self) -> bool {
        let stick = [
            (JoyAxis::LEFT_X, -1.0),
            (JoyAxis::LEFT_X, 1.0),
            (JoyAxis::LEFT_Y, -1.0),
            (JoyAxis::LEFT_Y, 1.0),
        ]
        .into_iter()
        .any(|(axis, sign)| self.stick_held(axis, sign));
        self.g.busy() || stick || Input::singleton().is_anything_pressed()
    }

    /// Menus, overlays, the error screen and the attract demo run at
    /// `frame::IDLE_FPS`; play keeps the project cap unless the platform's
    /// power policy (`set_platform_fps_cap`) supplies a tighter limit. The demo is watched, not played, and may run unattended
    /// for hours on a phone: 30 frames a second shows a shell's flight well
    /// enough, at half the work.
    ///
    /// Where the menu cap applies, low-processor mode is on as well, so a
    /// frame `Redraw` skips is not presented either: on Android the engine
    /// then skips the buffer swap, and with it the GPU driver's fixed cost
    /// for each frame shown, which is most of what a still menu spends.
    /// The cap still sets the rate when something moves (the engine waits
    /// for the longer of the two).
    ///
    /// Play turns it on once `Redraw` has skipped a few frames in a row and
    /// off with the next frame it draws (`frame::Still`). Most of a run is
    /// spent aiming at a screen where nothing moves, and without it the
    /// engine re-rendered and presented that same frame at the display's
    /// rate. A frame that moves keeps the project's pacing, because the mode
    /// is off again before the engine waits for the next one.
    fn apply_frame_cap(&mut self) {
        let on_menu = self.g.idle() || self.g.in_demo();
        let cap = frame::frame_cap(on_menu, self.play_fps.unwrap_or(self.project_fps));
        if cap != self.fps_cap {
            self.fps_cap = cap;
            Engine::singleton().set_max_fps(cap);
        }
        let low = frame::low_processor(on_menu, self.still.is_still());
        if low != self.low_processor {
            self.low_processor = low;
            Os::singleton().set_low_processor_usage_mode(low);
        }
    }

    /// A panic has happened: the error screen, every frame. See
    /// `Game::broken_tick`.
    fn broken_frame(&mut self, delta: f64) {
        // Wall clock still runs, for `--salt-shot-at` captures of this screen.
        self.elapsed += delta;
        self.gather_intents();
        let fx = self.g.broken_tick(delta, &self.intents, || {
            crash::report_ready().then(|| {
                crash::report()
                    .unwrap_or_else(|| "SALT LINE CRASH REPORT\n(report unavailable)\n".into())
            })
        });
        self.apply_frame_cap();
        self.apply(fx);
        render::broken(
            &self.g,
            &self.art,
            &mut self.canvas,
            &mut self.touch_buttons,
            &mut self.cache,
        );
        self.g.set_buttons(&self.touch_buttons);
        self.upload();
        self.maybe_screenshot();
        self.base_mut().queue_redraw();
    }

    fn render(&mut self) {
        #[cfg(feature = "profiling")]
        let render_started = std::time::Instant::now();
        render::frame_kept(
            &self.g,
            &self.art,
            &mut self.canvas,
            &mut self.touch_buttons,
            &mut self.cache,
        );
        self.g.set_buttons(&self.touch_buttons);
        #[cfg(feature = "profiling")]
        self.profile.record_render(render_started.elapsed());
        self.upload();
        #[cfg(feature = "profiling")]
        if self.gpu_check.running() {
            let (canvas, cache, buttons) = &mut self.check_frame;
            canvas.resize(self.canvas.w, self.canvas.h);
            render::frame(&self.g, &self.art, canvas, buttons, cache);
            let backdrop = &self.cache.backdrop;
            let (shown, ground) = (backdrop.shown(), backdrop.ground().1);
            self.gpu_check.expect(
                canvas.bytes(),
                canvas.pixel_w(),
                canvas.pixel_h(),
                shown,
                ground,
            );
        }
    }

    /// The profiling build's GPU check, scene `check_scene`: the run the
    /// capture timed, then an autopiloted versus match (hits, the shake to
    /// the left of the world, guns rolling), then a night screen under Long
    /// Lens (stars, the taller buffer) with Sapper's Eye. Past the last,
    /// nothing.
    #[cfg(feature = "profiling")]
    fn start_check_scene(&mut self) {
        use salt_line_sim::modifiers::Modifier;
        let mut args = DevArgs::parse(&[]);
        args.auto = true;
        let (scene, frames) = match self.check_scene {
            0 => ("run", 600),
            1 => {
                args.versus = true;
                ("versus", 2400)
            }
            2 => {
                args.seed = Some(42);
                args.screen = Some(6);
                args.miss = true;
                ("night-long-lens", 900)
            }
            _ => return,
        };
        if self.check_scene > 0 {
            let fx = self.g.start_dev(&args, Self::today());
            self.apply(fx);
            if let Some(run) = self.g.play.run.as_mut().filter(|_| args.seed.is_some()) {
                run.loadout.take(Modifier::LongLens);
                run.loadout.take(Modifier::SappersEye);
                let fx = self.g.fit_screen(
                    self.window_size(),
                    (self.safe.left, self.safe.right),
                    (self.safe.top, self.safe.bottom),
                );
                self.apply(fx);
            }
        }
        godot_print!("salt-profile: gpu check scene={scene} starting");
        self.gpu_check.start(scene, frames);
    }

    /// Hand the changed parts of the buffer to the GPU without allocating.
    /// The strips whose rows differ from the screen are uploaded (or, of a
    /// strip that differs in a few columns, an inset about them), or, when
    /// more than `strips::WHOLE_ABOVE` do, the whole frame is (`Layers`).
    /// Each upload copies the rows into whichever of the layer's two buffers
    /// its image is not holding, the image takes it by reference, and the
    /// texture is updated in place. Only a change of buffer size makes new
    /// layers.
    fn upload(&mut self) {
        #[cfg(feature = "profiling")]
        if !self.profile.should_update_texture() {
            self.profile.record_texture_update_skipped();
            return;
        }
        #[cfg(feature = "profiling")]
        let backdrop_started = std::time::Instant::now();
        let backdrop_uploads = self.upload_backdrop();
        #[cfg(feature = "profiling")]
        let backdrop_time = backdrop_started.elapsed();
        let (w, h) = (self.canvas.pixel_w(), self.canvas.pixel_h());
        let bytes = self.canvas.bytes();
        // Layered, the frame goes over the backdrop, and blending is exact
        // only for pixels fully transparent or fully opaque (`backdrop`).
        debug_assert!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] == 0 || p[3] == 255),
            "a frame pixel is neither transparent nor opaque"
        );
        // Only the strips the canvas says changed since the last comparison
        // can differ from the shadow (`render::frame_kept`).
        let redrawn = self
            .canvas
            .take_redrawn()
            .unwrap_or(crate::raster::ALL_STRIPS);
        let bytes = self.canvas.bytes();
        if !self.shadow.fits(w, h)
            || self.whole.is_none()
            || self.strips.len() != STRIPS
            || self.insets.len() != STRIPS
        {
            self.whole = Layer::new(bytes, w, 0, h);
            let layers = |x: i32, lw: i32| {
                (0..STRIPS)
                    .map(|i| {
                        let (y0, y1) = strips::rows(h, i);
                        Layer::window(bytes, w, x, lw, y0, y1)
                    })
                    .collect::<Option<Vec<_>>>()
                    .unwrap_or_default()
            };
            self.strips = layers(0, w);
            self.insets = layers(0, strips::inset_w(w));
            if self.whole.is_none() || self.strips.len() != STRIPS || self.insets.len() != STRIPS {
                // Every frame would land back here and rebuild all of them.
                godot_warn!("salt: could not create the frame textures for a {w}x{h} buffer");
            }
            self.shadow.reset(bytes, w, h);
            self.layers.reset();
            self.base_mut().queue_redraw();
            return;
        }
        #[cfg(feature = "profiling")]
        let update_started = std::time::Instant::now();
        // A strip nothing was drawn in since the canvas was last cleared is
        // transparent black (`Canvas::touched`); if it went up wholly
        // transparent too, there is nothing to compare.
        let changed = std::array::from_fn(|i| {
            if redrawn & (1 << i) == 0 {
                return None;
            }
            let (y0, y1) = strips::rows(h, i);
            if !self.canvas.touched(y0, y1) && self.shadow.empty(i) {
                return None;
            }
            self.shadow
                .take_changed(bytes, i, |y| self.canvas.written(y))
        });
        let (plan, redraw) = self.layers.plan(changed, w);
        #[cfg(feature = "profiling")]
        let (changed_n, whole_n) = (
            changed.iter().flatten().count() as u64,
            u64::from(plan == Plan::Whole),
        );
        match plan {
            Plan::Nothing => {}
            Plan::Whole => {
                if let Some(whole) = self.whole.as_mut() {
                    whole.update(bytes, w);
                }
            }
            Plan::Strips(ups) => {
                for (i, up) in ups.into_iter().enumerate() {
                    match up {
                        Up::No => {}
                        Up::Strip => self.strips[i].update(bytes, w),
                        Up::Inset(x) => self.insets[i].update_at(bytes, w, x),
                    }
                }
            }
        }
        #[cfg(feature = "profiling")]
        self.profile.record_texture_update(
            update_started.elapsed() + backdrop_time,
            changed_n,
            whole_n,
            backdrop_uploads.0,
        );
        let spans = self.overlay_spans();
        let redraw = redraw || backdrop_uploads.1 || spans != self.spans_drawn;
        self.spans_drawn = spans;
        if redraw {
            self.base_mut().queue_redraw();
        }
    }

    /// The column tiles of each overlay strip `draw` draws
    /// (`strips::tile_columns`), bit `t` for tile `t`. Layered, those
    /// holding any opaque pixel as uploaded (`Shadow::tiles`): the layers
    /// beneath show through the rest unchanged. Flat, every tile: the frame
    /// is the whole picture.
    fn overlay_spans(&self) -> [u32; STRIPS] {
        if self.cache.backdrop.shown().is_some() {
            self.shadow.all_tiles()
        } else {
            [u32::MAX; STRIPS]
        }
    }

    /// Bring the sky and ground textures up to date with the cache's layers
    /// (`backdrop`), uploading a layer only when it was drawn again. Returns
    /// how many were uploaded, and whether `draw` must run again: a layer
    /// was made anew, or what shows under the overlay moved.
    fn upload_backdrop(&mut self) -> (u64, bool) {
        let b = &self.cache.backdrop;
        let shown = b.shown();
        let mut redraw = shown != self.backdrop_drawn;
        self.backdrop_drawn = shown;
        let mut uploads = 0;
        let mut failed = false;
        let mut keep =
            |layer: &mut Option<Backing>, uploaded: &mut u64, (canvas, v): (&Canvas, u64)| {
                if v == *uploaded && layer.is_some() {
                    return;
                }
                *uploaded = v;
                uploads += 1;
                match Backing::keep(layer, canvas) {
                    Kept::Updated => {}
                    Kept::Made => redraw = true,
                    Kept::Failed => failed = true,
                }
            };
        if let Some(shown) = shown {
            keep(&mut self.sky, &mut self.backdrop_versions.0, b.sky());
            if shown.outline {
                keep(
                    &mut self.outline,
                    &mut self.backdrop_versions.2,
                    b.outline_layer(),
                );
            }
            // The ground chunk by chunk: a landing sends up only the chunks
            // it changed, not the whole world's layer.
            let (canvas, _) = b.ground();
            let versions = b.ground_chunks();
            if self.ground.len() != versions.len() {
                self.ground = versions.iter().map(|_| (None, 0)).collect();
            }
            let (chunk, s) = (backdrop::GROUND_CHUNK, canvas.scale());
            for (i, (layer, held)) in self.ground.iter_mut().enumerate() {
                if *held == versions[i] && layer.is_some() {
                    continue;
                }
                *held = versions[i];
                uploads += 1;
                let x0 = i as i32 * chunk;
                let x1 = (x0 + chunk).min(canvas.w);
                match Backing::keep_columns(layer, canvas, x0 * s, x1 * s) {
                    Kept::Updated => {}
                    Kept::Made => redraw = true,
                    Kept::Failed => failed = true,
                }
            }
        }
        if failed {
            // Without a layer the frame would show a hole. Draw flat from the
            // next frame on, which needs no textures beyond the frame's own,
            // and say so once.
            godot_warn!("salt: could not create a backdrop texture; drawing frames flat");
            self.cache.backdrop.layered = false;
            self.redraw.mark();
            redraw = true;
        }
        if redraw {
            self.base_mut().queue_redraw();
        }
        (uploads, redraw)
    }

    /// `--salt-shot <path>` support: save the buffer and quit.
    fn maybe_screenshot(&mut self) {
        self.frames += 1;
        let Some(path) = self.shot_path.clone() else {
            return;
        };
        // Wait for the moment asked for, so a shot in flight or a draft can be
        // captured rather than only the first frame.
        if self.frames < 3 || self.elapsed < self.shot_at {
            return;
        }
        self.save_canvas(&path);
        self.shot_path = None;
        self.g.capture_taken();
        self.base().get_tree().quit();
    }

    /// Viewport PNG at shake time, overwritten so disk use stays one file.
    /// Falls back to the game canvas if the viewport cannot be read.
    fn capture_bug_screenshot(&mut self) {
        let path = crate::bug_report::SCREENSHOT_PATH;
        let image = self
            .base()
            .get_viewport()
            .and_then(|v: Gd<Viewport>| v.get_texture())
            .and_then(|t| t.get_image());
        if let Some(image) = image {
            let err = image.save_png(&GString::from(path));
            if err == godot::global::Error::OK {
                return;
            }
            godot_warn!("salt-line: viewport screenshot failed: {err:?}");
        }
        self.save_canvas(path);
    }

    /// Write the finished backing image to a PNG at artwork resolution.
    fn save_canvas(&self, path: &str) {
        let (w, h) = (self.canvas.pixel_w(), self.canvas.pixel_h());
        // The finished frame, the layers under the canvas included.
        let pixels = if self.canvas.scale() == 1 {
            self.cache.backdrop.composite(&self.canvas)
        } else {
            self.canvas.bytes().to_vec()
        };
        let data = PackedByteArray::from(pixels.as_slice());
        if let Some(image) =
            Image::create_from_data(w, h, false, godot::classes::image::Format::RGBA8, &data)
        {
            let err = image.save_png(&GString::from(path));
            godot_print!("salt-line: wrote {path} ({w}x{h}) -> {err:?}");
        }
    }
}

/// How far an analog trigger is pulled before it counts as input.
const TRIGGER_PULL: f32 = 0.5;

/// Which trigger an axis is, if it is one.
fn trigger_slot(axis: JoyAxis) -> Option<usize> {
    match axis {
        JoyAxis::TRIGGER_LEFT => Some(0),
        JoyAxis::TRIGGER_RIGHT => Some(1),
        _ => None,
    }
}

fn title_volume_db(master: f32) -> f32 {
    (master + TITLE_GAIN_DB).max(-80.0)
}

/// The keys the core reads, and the engine's names for them.
const KEYS: [(input::Key, Key); input::Key::ALL.len()] = [
    (input::Key::Left, Key::LEFT),
    (input::Key::Right, Key::RIGHT),
    (input::Key::Up, Key::UP),
    (input::Key::Down, Key::DOWN),
    (input::Key::Space, Key::SPACE),
    (input::Key::Enter, Key::ENTER),
    (input::Key::KpEnter, Key::KP_ENTER),
    (input::Key::Escape, Key::ESCAPE),
    (input::Key::BracketLeft, Key::BRACKETLEFT),
    (input::Key::BracketRight, Key::BRACKETRIGHT),
    (input::Key::Comma, Key::COMMA),
    (input::Key::Period, Key::PERIOD),
    (input::Key::Num1, Key::KEY_1),
    (input::Key::Num2, Key::KEY_2),
    (input::Key::Num3, Key::KEY_3),
    (input::Key::C, Key::C),
    (input::Key::R, Key::R),
    (input::Key::S, Key::S),
    (input::Key::U, Key::U),
    (input::Key::N, Key::N),
    (input::Key::V, Key::V),
    (input::Key::M, Key::M),
    (input::Key::L, Key::L),
    (input::Key::D, Key::D),
    (input::Key::H, Key::H),
    (input::Key::W, Key::W),
    (input::Key::E, Key::E),
    (input::Key::T, Key::T),
    (input::Key::Z, Key::Z),
    (input::Key::Y, Key::Y),
    (input::Key::I, Key::I),
    (input::Key::X, Key::X),
    (input::Key::P, Key::P),
    (input::Key::K, Key::K),
    (input::Key::A, Key::A),
    (input::Key::B, Key::B),
    (input::Key::F, Key::F),
    (input::Key::G, Key::G),
    (input::Key::J, Key::J),
    (input::Key::O, Key::O),
    (input::Key::Q, Key::Q),
    (input::Key::F1, Key::F1),
    (input::Key::Shift, Key::SHIFT),
];

/// The pad buttons the core reads, and the engine's names for them.
const PADS: [(input::Pad, JoyButton); 12] = [
    (input::Pad::A, JoyButton::A),
    (input::Pad::B, JoyButton::B),
    (input::Pad::X, JoyButton::X),
    (input::Pad::Y, JoyButton::Y),
    (input::Pad::Start, JoyButton::START),
    (input::Pad::Back, JoyButton::BACK),
    (input::Pad::LeftShoulder, JoyButton::LEFT_SHOULDER),
    (input::Pad::RightShoulder, JoyButton::RIGHT_SHOULDER),
    (input::Pad::DpadLeft, JoyButton::DPAD_LEFT),
    (input::Pad::DpadRight, JoyButton::DPAD_RIGHT),
    (input::Pad::DpadUp, JoyButton::DPAD_UP),
    (input::Pad::DpadDown, JoyButton::DPAD_DOWN),
];

/// A key press as the core takes it: the key, if the game reads it, and
/// what it types in seed entry, if anything. Arrows and the like type
/// nothing, and so move the seed keypad's focus instead.
fn key_event(key: &Gd<InputEventKey>) -> Event {
    let keycode = key.get_keycode();
    let unicode = key.get_unicode();
    let typed = match keycode {
        Key::BACKSPACE => Some(Typed::Backspace),
        Key::ENTER | Key::KP_ENTER => Some(Typed::Enter),
        Key::ESCAPE => Some(Typed::Escape),
        _ if (32..127).contains(&unicode) => Some(Typed::Char(unicode as u8 as char)),
        _ => None,
    };
    Event::Key {
        key: core_key(keycode),
        typed,
    }
}

/// A key as the core names it; `None` for one it never reads.
fn core_key(key: Key) -> Option<input::Key> {
    KEYS.iter().find(|(_, k)| *k == key).map(|(c, _)| *c)
}

/// A pad button as the core names it; `None` for one it never reads.
fn core_pad(button: JoyButton) -> Option<input::Pad> {
    PADS.iter().find(|(_, b)| *b == button).map(|(c, _)| *c)
}

/// One of the backdrop's layers on the GPU (`backdrop`): the sky, the
/// ground or the outline. Unlike a [`Layer`], it keeps no copy of its
/// pixels on the CPU between uploads. These change rarely (a landing, a
/// new screen), and on a phone short of memory a copy kept for the next
/// upload is swapped out by then, so bringing it back costs more than
/// making a new image would.
struct Backing {
    w: i32,
    h: i32,
    texture: Gd<ImageTexture>,
}

impl Backing {
    /// `w` by `h` RGBA8 `bytes` as an image; dropped by the caller once the
    /// texture has it.
    fn image(bytes: &[u8], w: i32, h: i32) -> Option<Gd<Image>> {
        Image::create_from_data(w, h, false, Layer::FORMAT, &PackedByteArray::from(bytes))
    }

    /// Make `layer` hold all of `canvas`, in display pixels: updated in
    /// place if it is the same size, else made anew (and `draw` must then
    /// draw the new texture).
    fn keep(layer: &mut Option<Backing>, canvas: &Canvas) -> Kept {
        let (w, h) = (canvas.pixel_w(), canvas.pixel_h());
        match Self::image(canvas.bytes(), w, h) {
            Some(image) => Self::hold(layer, image, w, h),
            None => Kept::Failed,
        }
    }

    /// Make `layer` hold display columns `x0..x1` of `canvas`, as
    /// [`keep`](Self::keep) does the whole of it.
    fn keep_columns(layer: &mut Option<Backing>, canvas: &Canvas, x0: i32, x1: i32) -> Kept {
        let (w, h) = (x1 - x0, canvas.pixel_h());
        let stride = canvas.pixel_w() as usize * 4;
        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
        for row in canvas.bytes().chunks_exact(stride) {
            bytes.extend_from_slice(&row[x0 as usize * 4..x1 as usize * 4]);
        }
        match Self::image(&bytes, w, h) {
            Some(image) => Self::hold(layer, image, w, h),
            None => Kept::Failed,
        }
    }

    /// Put `image`, `w` by `h`, in `layer`'s texture, making the texture
    /// anew if it is another size.
    fn hold(layer: &mut Option<Backing>, image: Gd<Image>, w: i32, h: i32) -> Kept {
        match layer {
            Some(l) if l.w == w && l.h == h => {
                l.texture.update(&image);
                Kept::Updated
            }
            _ => match ImageTexture::create_from_image(&image) {
                Some(texture) => {
                    *layer = Some(Backing { w, h, texture });
                    Kept::Made
                }
                None => Kept::Failed,
            },
        }
    }
}

/// What [`Backing::keep`] did.
enum Kept {
    Updated,
    Made,
    /// The engine would not make the texture.
    Failed,
}

/// Columns `x..x + w` of rows `y..y + h` of the frame on the GPU, as an
/// image and the texture made from it: the whole frame, one strip of it, or
/// a strip's inset. See `strips`.
struct Layer {
    x: i32,
    w: i32,
    y: i32,
    h: i32,
    image: Gd<Image>,
    texture: Gd<ImageTexture>,
    bufs: [PackedByteArray; 2],
    /// The buffer the image is not holding, filled by the next update.
    flip: usize,
}

impl Layer {
    const FORMAT: godot::classes::image::Format = godot::classes::image::Format::RGBA8;

    /// Rows `y0..y1` of a frame `frame_w` pixels wide, uploaded from
    /// `frame`.
    fn new(frame: &[u8], frame_w: i32, y0: i32, y1: i32) -> Option<Self> {
        Self::window(frame, frame_w, 0, frame_w, y0, y1)
    }

    /// Columns `x..x + w` of rows `y0..y1` of a frame `frame_w` pixels
    /// wide, uploaded from `frame`.
    fn window(frame: &[u8], frame_w: i32, x: i32, w: i32, y0: i32, y1: i32) -> Option<Self> {
        let mut rows = vec![0; (w * (y1 - y0) * 4) as usize];
        Self::copy(&mut rows, frame, frame_w, x, w, y0);
        let bufs = [
            PackedByteArray::from(rows.as_slice()),
            PackedByteArray::from(rows.as_slice()),
        ];
        let image = Image::create_from_data(w, y1 - y0, false, Self::FORMAT, &bufs[0])?;
        let texture = ImageTexture::create_from_image(&image)?;
        Some(Self {
            x,
            w,
            y: y0,
            h: y1 - y0,
            image,
            texture,
            bufs,
            flip: 1,
        })
    }

    /// Send this layer's part of `frame` to its texture.
    fn update(&mut self, frame: &[u8], frame_w: i32) {
        self.update_at(frame, frame_w, self.x);
    }

    /// Send this layer's rows of `frame`, from column `x` on, to its
    /// texture: an inset moves to where its strip is changing.
    fn update_at(&mut self, frame: &[u8], frame_w: i32, x: i32) {
        self.x = x;
        let buf = &mut self.bufs[self.flip];
        Self::copy(buf.as_mut_slice(), frame, frame_w, x, self.w, self.y);
        self.image
            .set_data(self.w, self.h, false, Self::FORMAT, buf);
        self.flip ^= 1;
        self.texture.update(&self.image);
    }

    /// [`crate::strips::copy_window`]: `rows` gets columns `x..x + w` of
    /// `frame`, from row `y`.
    fn copy(rows: &mut [u8], frame: &[u8], frame_w: i32, x: i32, w: i32, y: i32) {
        strips::copy_window(rows, frame, frame_w, x, w, y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every key the core knows is in the engine's table once, under an
    /// engine key of its own. A key missing here is never pressed or held,
    /// whatever is bound to it. Only the table is read: no engine runs.
    #[test]
    fn the_key_table_names_every_core_key_once() {
        for key in input::Key::ALL {
            assert_eq!(
                KEYS.iter().filter(|(core, _)| *core == key).count(),
                1,
                "{key:?}"
            );
        }
        for (i, (core, engine)) in KEYS.iter().enumerate() {
            assert!(
                KEYS[..i].iter().all(|(_, other)| other != engine),
                "{core:?} shares its engine key with an earlier row"
            );
        }
    }
}
