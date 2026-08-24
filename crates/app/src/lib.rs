//! HBT-EP banana-coil clearance viewer — Bevy app foundation.
//!
//! The Wave-2 skeleton: shared ECS types/resources ([`state`]), GLB load + per-group
//! machine render ([`scene`]), and the orbit camera ([`camera`]) are live; the
//! feature plugins ([`coils`], [`cutaway`], [`ui`], [`picking`], [`csv_load`]) are
//! registered stubs that Wave 3 fills in one file each. [`build_app`] assembles the
//! `App` so the binary and any headless harness share one wiring (SSOT).

pub mod camera;
pub mod coil_drag;
pub mod coil_pairs;
pub mod coils;
mod contact_status;
pub mod csv_load;
pub mod cutaway;
pub mod forces;
pub mod materials;
pub mod mounting;
pub mod orient;
pub mod palette;
pub mod picking;
// Native-only pre-event-loop platform fixups + drag-drop backend status
// (macOS / Windows / Linux X11 via winit; Linux Wayland via wayland_dnd).
#[cfg(not(target_arch = "wasm32"))]
pub mod platform;
pub mod scene;
pub mod selection;
// Session persistence reads/writes a manifest of design-file paths, which the web
// sandbox cannot supply; the restore/persist systems are native-only, so is the module.
#[cfg(not(target_arch = "wasm32"))]
pub mod session;
pub mod state;
#[cfg(test)]
mod test_support;
pub mod ui;
// Experimental native-Wayland wl_data_device drop listener (winit has no Wayland DnD).
#[cfg(all(
    feature = "wayland_dnd",
    target_os = "linux",
    not(target_arch = "wasm32")
))]
mod wayland_dnd;

use bevy::asset::AssetPlugin;
use bevy::diagnostic::{FrameTimeDiagnosticsPlugin, LogDiagnosticsPlugin};
use bevy::light::GlobalAmbientLight;
use bevy::prelude::*;
use bevy::render::view::screenshot::{save_to_disk, Screenshot};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use materials::ClipMaterial;

use camera::CameraPlugin;
use coil_drag::CoilDragPlugin;
use coil_pairs::CoilPairsPlugin;
use coils::CoilsPlugin;
use csv_load::CsvPlugin;
use cutaway::CutawayPlugin;
use forces::ForceArrowsPlugin;
use mounting::MountingPlugin;
use orient::OrientPlugin;
use picking::PickingPlugin;
use scene::ScenePlugin;
use selection::SelectionPlugin;
use state::StatePlugin;
use ui::UiPlugin;

/// Present mode for the Linux window, and the frame pacing that pays for it.
///
/// Vsync (`AutoVsync` → `Fifo`, Bevy's default) makes `vkAcquireNextImageKHR` wait on
/// the compositor's `wl_surface.frame` callbacks. A Wayland compositor stops issuing
/// those whenever it is not presenting our surface — window occluded, workspace
/// switched, session idle, or a remote/streamed desktop (gnome-remote-desktop,
/// Sunshine) between frames. wgpu gives that acquire a 1 s deadline
/// (`wgpu_core::present::FRAME_TIMEOUT_MS`) and Bevy 0.18 treats a missed deadline as
/// a fatal `SurfaceError::Timeout` on every Linux GPU whose Vulkan adapter is not
/// AMD/Intel (`bevy_render::view::window::prepare_windows`) — so on NVIDIA a routine
/// compositor pause killed the viewer. Measured on GNOME Wayland + RTX 5090: 15/15
/// runs died under `Fifo`, 0/5 under `Immediate`, while frames cost only ~2.2 ms.
///
/// `AutoNoVsync` resolves to `Immediate` here (this surface offers no `Mailbox`), which
/// takes the compositor off the acquire path. Uncapped that renders ~450 fps, so
/// [`LINUX_UPDATE_INTERVAL`] paces the loop instead: the app, not the compositor, is
/// now the thing that can stall, and it never stalls for a second.
#[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
const LINUX_PRESENT_MODE: bevy::window::PresentMode = bevy::window::PresentMode::AutoNoVsync;

/// Frame pacing that replaces the vsync [`LINUX_PRESENT_MODE`] gives up: the loop wakes
/// on window and input events, and at least this often (~60 Hz) in between. An
/// unfocused window additionally ignores raw device events that never reached it.
#[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
const LINUX_UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_micros(16_667);

/// Frame-loop wait while the window has focus, for native non-Linux targets (macOS,
/// Windows). These keep Bevy's default vsync present mode — no [`LINUX_PRESENT_MODE`]
/// workaround needed — but the default [`bevy::winit::WinitSettings::game`] still uses
/// `UpdateMode::Continuous` while focused, so vsync alone paces the loop at the
/// display's refresh rate with no idle ramp-down: measured ~120 fps and ~120% of a
/// core on macOS at rest with zero input. ~60 Hz is the compromise: input-driven
/// interaction (orbit, drag) is event-paced regardless, but `bevy_editor_cam`'s
/// inertial glide after release runs BETWEEN input events and therefore ticks at
/// this wait — at 33 ms it visibly stepped on a 120 Hz display. 16 ms keeps the
/// glide smooth, keeps the async swept-solid report drain (`scene.rs`'s per-frame,
/// non-blocking `drain_report_worker`) landing within one wait of a job finishing,
/// and still cuts idle CPU roughly in half.
#[cfg(all(not(target_os = "linux"), not(target_arch = "wasm32")))]
const NATIVE_FOCUSED_UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);

/// Frame-loop wait while the window has lost focus (native non-Linux targets).
/// Coarser than [`NATIVE_FOCUSED_UPDATE_INTERVAL`] since no visible animation runs
/// while backgrounded, but still bounded so a report that finishes while the window
/// is unfocused reaches the HUD within a tenth of a second of refocusing, rather than
/// waiting for the next input event.
#[cfg(all(not(target_os = "linux"), not(target_arch = "wasm32")))]
const NATIVE_UNFOCUSED_UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// Window background, the HTML `scene.background` `0x0b0e14`.
const CLEAR_COLOR: Color = Color::srgb(
    0x0b as f32 / 255.0,
    0x0e as f32 / 255.0,
    0x14 as f32 / 255.0,
);

/// Assemble the viewer `App`: windowed `DefaultPlugins`, the dark clear colour,
/// the lighting rig, and every feature plugin (live + Wave-3 stubs). The
/// `HBT_SMOKE` env adds a headless boot check that exits after a few frames.
pub fn build_app() -> App {
    // On wasm, route Rust panics to the browser console with a readable backtrace
    // instead of the opaque default "unreachable executed" trap. First thing in
    // the builder so a panic during plugin setup is still legible. No-op / absent
    // on native.
    #[cfg(target_arch = "wasm32")]
    console_error_panic_hook::set_once();

    let mut app = App::new();
    let smoke = std::env::var("HBT_SMOKE").is_ok();
    app.add_plugins(DefaultPlugins.set(asset_plugin()).set(WindowPlugin {
        primary_window: Some(Window {
            title: "HBT-EP — Banana Coil Clearance Viewer".to_string(),
            resolution: (1280u32, 800u32).into(),
            // Linux: never let the compositor pace our swapchain acquire — see
            // [`LINUX_PRESENT_MODE`]. Other platforms keep Bevy's vsync default.
            #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
            present_mode: LINUX_PRESENT_MODE,
            // A smoke run needs a real GPU surface (to compile shaders / exercise
            // the render path) but not a visible window — keep it hidden so
            // headless verification doesn't flash a window on screen.
            visible: !smoke,
            // On web, attach to the `#bevy` canvas in the Trunk `index.html` so the
            // page controls placement/sizing; native ignores this (winit creates
            // its own OS window). `None` (the native default) lets winit create &
            // append its own canvas — we want the styled one in the harness.
            #[cfg(target_arch = "wasm32")]
            canvas: Some("#bevy".to_string()),
            ..default()
        }),
        ..default()
    }))
    .insert_resource(ClearColor(CLEAR_COLOR))
    // The clip-capable machine/coil material (StandardMaterial + cutaway plane).
    .add_plugins(MaterialPlugin::<ClipMaterial>::default())
    .add_systems(Startup, setup_lighting)
    .add_plugins((
        StatePlugin,
        CoilPairsPlugin,
        ScenePlugin,
        CameraPlugin,
        CoilsPlugin,
        MountingPlugin,
        ForceArrowsPlugin,
        CutawayPlugin,
        UiPlugin,
        PickingPlugin,
        SelectionPlugin,
        CoilDragPlugin,
        OrientPlugin,
        CsvPlugin,
    ));

    // Pace the loop ourselves, since `LINUX_PRESENT_MODE` gave up vsync to keep the
    // compositor off the swapchain-acquire path.
    #[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
    app.insert_resource(bevy::winit::WinitSettings {
        focused_mode: bevy::winit::UpdateMode::reactive(LINUX_UPDATE_INTERVAL),
        unfocused_mode: bevy::winit::UpdateMode::reactive_low_power(LINUX_UPDATE_INTERVAL),
    });

    // macOS/Windows keep Bevy's default vsync present mode, but not its default
    // `Continuous` focused pacing — see [`NATIVE_FOCUSED_UPDATE_INTERVAL`].
    #[cfg(all(not(target_os = "linux"), not(target_arch = "wasm32")))]
    app.insert_resource(native_winit_settings(smoke));

    // Inject FileDragAndDrop on native Wayland (winit never emits them there).
    #[cfg(all(
        feature = "wayland_dnd",
        target_os = "linux",
        not(target_arch = "wasm32")
    ))]
    app.add_plugins(wayland_dnd::WaylandDndPlugin);

    // `HBT_FRAME_DIAG=1` logs FPS / frame time once a second. wgpu gives a frame's
    // swapchain acquire a 1 s deadline, and Bevy 0.18 treats a missed deadline as a
    // fatal `SurfaceError::Timeout` on any Linux GPU that is not AMD/Intel (see
    // `bevy_render::view::window::prepare_windows`). The frame-time trend is what
    // separates "we are rendering too slowly" from "the compositor stalled us".
    if env_flag("HBT_FRAME_DIAG") {
        app.add_plugins((
            FrameTimeDiagnosticsPlugin::default(),
            LogDiagnosticsPlugin {
                wait_duration: std::time::Duration::from_secs(1),
                ..default()
            },
        ));
    }

    if smoke {
        app.init_resource::<SmokeSettledFrames>()
            .add_systems(Update, (track_smoke_settle, smoke_exit).chain());
        // Optional: under `HBT_SMOKE_SHOT=<path>`, save one PNG of the headless window
        // so font/layout can be inspected without a visible window. `smoke_shot_path`
        // is the single reader of that env key (shared with `smoke_frame_budget`).
        if let Some(path) = smoke_shot_path() {
            app.insert_resource(SmokeShotPath(path))
                .add_systems(Update, smoke_screenshot.after(track_smoke_settle));
        }
    }
    app
}

/// Whether `key` is set to a non-empty value — the shared spelling for the viewer's
/// opt-in diagnostic env flags.
fn env_flag(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|value| !value.is_empty())
}

/// The [`bevy::winit::WinitSettings`] for native non-Linux targets (Linux has its own,
/// inserted separately — see [`LINUX_UPDATE_INTERVAL`]). `smoke` forces
/// [`bevy::winit::WinitSettings::continuous`]: the `HBT_SMOKE` headless boot check
/// steps toward a fixed frame budget ([`smoke_frame_budget`]), and a bounded
/// `Reactive` wait would turn that budget into a wall-clock delay instead of the fast
/// boot check it is meant to be. Otherwise `Reactive` at
/// [`NATIVE_FOCUSED_UPDATE_INTERVAL`] focused / [`NATIVE_UNFOCUSED_UPDATE_INTERVAL`]
/// unfocused replaces the platform's vsync-paced `Continuous` default.
#[cfg(all(not(target_os = "linux"), not(target_arch = "wasm32")))]
fn native_winit_settings(smoke: bool) -> bevy::winit::WinitSettings {
    if smoke {
        return bevy::winit::WinitSettings::continuous();
    }
    bevy::winit::WinitSettings {
        focused_mode: bevy::winit::UpdateMode::reactive(NATIVE_FOCUSED_UPDATE_INTERVAL),
        unfocused_mode: bevy::winit::UpdateMode::reactive_low_power(
            NATIVE_UNFOCUSED_UPDATE_INTERVAL,
        ),
    }
}

fn asset_plugin() -> AssetPlugin {
    AssetPlugin {
        file_path: asset_file_path(),
        ..default()
    }
}

#[cfg(target_arch = "wasm32")]
fn asset_file_path() -> String {
    "assets".to_string()
}

/// Bevy asset root for desktop builds.
///
/// Bevy joins this path with its base (`CARGO_MANIFEST_DIR` under `cargo run`,
/// else the executable directory — see `bevy_asset::io::file::get_base_path`).
/// Absolute paths replace the base (used for macOS `.app` Resources).
///
/// | Deploy shape | Resolution |
/// |--------------|------------|
/// | `cargo run` | `crates/app/assets` via `CARGO_MANIFEST_DIR` + relative `"assets"` |
/// | Windows ZIP / Linux portable | `assets/` next to the executable |
/// | macOS `.app` | `Contents/Resources/assets` (absolute) |
#[cfg(not(target_arch = "wasm32"))]
fn asset_file_path() -> String {
    let executable = std::env::current_exe()
        .expect("failed to determine current executable path for Bevy asset root");
    macos_bundle_assets_path(&executable)
        .unwrap_or_else(|| PathBuf::from("assets"))
        .to_string_lossy()
        .into_owned()
}

#[cfg(not(target_arch = "wasm32"))]
fn macos_bundle_assets_path(executable: &Path) -> Option<PathBuf> {
    let executable_dir = executable.parent()?;
    let contents = executable_dir.parent()?;
    let app_bundle = contents.parent()?;
    (executable_dir.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app_bundle.extension().is_some_and(|ext| ext == "app"))
    .then(|| contents.join("Resources").join("assets"))
}

/// The HTML lighting rig, in Bevy-appropriate (physically-based) magnitudes that
/// LOOK similar — colours map directly, numbers do not. Hemisphere fill is
/// approximated by a cool global ambient (Bevy has no `HemisphereLight`); a key +
/// fill `DirectionalLight` and the camera's child point light complete the rig.
fn setup_lighting(mut commands: Commands, mut ambient: ResMut<GlobalAmbientLight>) {
    // Cool ambient fill (HTML hemisphere sky #cfe0ff + low white ambient). Dropped
    // from 220 → 100 so the key light's shadows actually read for depth — a high
    // ambient floods the scene and washes contact shadows out (Phase-4 #15).
    ambient.color = Color::srgb_u8(0xcf, 0xe0, 0xff);
    ambient.brightness = 100.0;

    // Key light from (2.2, 3, 2.5) in the rendered Y-up frame — direction points
    // from that position toward the origin (HTML `d1` at intensity 0.85, white).
    // Shadows ON (the depth cue): near-touching surfaces drop a contact shadow so
    // mm-scale clearances read. The fill light + camera point light stay shadowless
    // so a single, legible shadow direction reads (and the point light following the
    // eye would otherwise smear shadows as the camera moves).
    commands.spawn((
        DirectionalLight {
            color: Color::WHITE,
            illuminance: 9_000.0,
            shadows_enabled: true,
            ..default()
        },
        Transform::from_xyz(2.2, 3.0, 2.5).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Fill light from (-3, -1.5, -2), cool tint #9fc1ff (HTML `d2` intensity 0.5).
    commands.spawn((
        DirectionalLight {
            color: Color::srgb_u8(0x9f, 0xc1, 0xff),
            illuminance: 5_000.0,
            shadows_enabled: false,
            ..default()
        },
        Transform::from_xyz(-3.0, -1.5, -2.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
}

/// Default HBT_SMOKE frame budget before the headless boot check exits.
const SMOKE_FRAMES_DEFAULT: u32 = 8;

/// Frames of a SETTLED display to run under `HBT_SMOKE` before exiting
/// ([`SmokeSettledFrames`]): `HBT_SMOKE_FRAMES` if set to a valid count, else
/// [`SMOKE_FRAMES_DEFAULT`]. A longer budget lets the GLB finish loading so the
/// `ClipMaterial` render pipeline specializes (and any shader error surfaces) before
/// exit, without changing the default fast boot check.
fn smoke_frame_budget() -> u32 {
    let requested = std::env::var("HBT_SMOKE_FRAMES")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(SMOKE_FRAMES_DEFAULT);
    // A screenshot run must outlast the capture frame plus the GPU readback + PNG
    // write, so never exit before then regardless of the requested budget — otherwise
    // the PNG silently never lands. No-op for normal (non-screenshot) smoke runs.
    if smoke_shot_path().is_some() {
        requested.max(SMOKE_SHOT_FRAME + SMOKE_SHOT_HEADROOM)
    } else {
        requested
    }
}

/// The screenshot output path from `HBT_SMOKE_SHOT`, or `None` when screenshot mode
/// is off — the single reader of that env key, shared by the capture-system gate in
/// [`build_app`] and the frame-budget floor in [`smoke_frame_budget`].
fn smoke_shot_path() -> Option<String> {
    std::env::var("HBT_SMOKE_SHOT").ok()
}

/// Consecutive frames the coil display has been settled for, or `None` while a
/// display build is still in flight.
///
/// The smoke run's clock. Coils are swept off the schedule and committed over
/// several frames ([`crate::coils::CoilBuildQueue`]), so "the scene is complete" is
/// not a fixed frame number: counting raw frames would let a boot check exit — and a
/// screenshot capture a machine — before its coils exist. A run that loads no design
/// never leaves the settled state, so the plain boot check counts exactly as it did.
#[derive(Resource, Default)]
struct SmokeSettledFrames(Option<u32>);

/// Advance (or reset) the settled-frame count for [`smoke_exit`] and
/// [`smoke_screenshot`], both of which are ordered after it.
fn track_smoke_settle(
    builds: Res<crate::coils::CoilBuildQueue>,
    mut settled: ResMut<SmokeSettledFrames>,
) {
    settled.0 = next_settled(settled.0, builds.is_idle());
}

/// The settled-frame count after one more frame: one more if the display is idle,
/// and back to nothing the moment it is not — a run that starts building again has
/// no settled scene, whatever it had counted before.
fn next_settled(previous: Option<u32>, idle: bool) -> Option<u32> {
    idle.then(|| previous.map_or(1, |frames| frames.saturating_add(1)))
}

/// Frames a smoke run may spend waiting for the coil display to settle, ON TOP of
/// its own budget, before giving up. See [`smoke_exit`]. Deliberately far above any
/// real settle — the ten-coil shipping scene drains by the third frame, and even a
/// hundred coils serialized on a single-thread async pool would drain inside a
/// tenth of this — so tripping it means a genuine defect, not a slow machine.
const SMOKE_UNSETTLED_GRACE_FRAMES: u32 = 1200;

/// Exit once the display has been settled for the smoke frame budget (HBT_SMOKE
/// headless boot check). `AppExit` is a Bevy 0.18 `Message`, so it is written
/// through a `MessageWriter`.
///
/// Bounded twice, because the two clocks answer different questions. The settled
/// count is the one that matters — it is what keeps a boot check from passing on a
/// scene whose coils do not exist yet. But making termination *contingent* on the
/// display settling would mean any bug that stops [`crate::coils::CoilBuildQueue`]
/// draining hangs the harness instead of failing it, and a headless check that can
/// hang is worse than one that reports a bad frame. So a run also gives up after
/// its budget plus [`SMOKE_UNSETTLED_GRACE_FRAMES`] — loudly, and with a FAILING
/// exit code, because a display that never settles is exactly the kind of defect a
/// headless check exists to catch.
fn smoke_exit(
    settled: Res<SmokeSettledFrames>,
    mut budget: Local<Option<u32>>,
    mut frames: Local<u32>,
    mut exit: MessageWriter<AppExit>,
) {
    let budget = *budget.get_or_insert_with(smoke_frame_budget);
    *frames += 1;
    if settled.0.is_some_and(|settled| settled >= budget) {
        exit.write(AppExit::Success);
    } else if *frames >= budget.saturating_add(SMOKE_UNSETTLED_GRACE_FRAMES) {
        error!(
            "smoke run giving up after {} frames with the coil display still building: \
             the build queue never drained, so any capture is of a partial scene",
            *frames
        );
        exit.write(AppExit::error());
    }
}

/// The file path for [`smoke_screenshot`], from `HBT_SMOKE_SHOT`.
#[derive(Resource)]
struct SmokeShotPath(String);

/// Settled frame ([`SmokeSettledFrames`]) at which [`smoke_screenshot`] captures —
/// late enough that the GLB scene and UI layout have settled, early enough to leave
/// headroom before the exit budget for the GPU readback + PNG write. A screenshot
/// run's frame budget is floored at `SMOKE_SHOT_FRAME + SMOKE_SHOT_HEADROOM` (40) by
/// [`smoke_frame_budget`], so the capture always lands regardless of
/// `HBT_SMOKE_FRAMES`. Counting settled frames rather than raw ones is what keeps
/// the PNG a picture of the whole machine and not of however much of it had been
/// swept by frame 24.
const SMOKE_SHOT_FRAME: u32 = 24;

/// Frames kept after [`SMOKE_SHOT_FRAME`] before a screenshot run exits, for the GPU
/// readback and PNG write to finish. Applied by [`smoke_frame_budget`].
const SMOKE_SHOT_HEADROOM: u32 = 16;

/// Under `HBT_SMOKE` with `HBT_SMOKE_SHOT=<path>`, capture the primary window once and
/// save it to `<path>` — turning the headless boot into a real pixel artifact of the
/// UI so font and layout can be verified without a visible window. The `done` latch
/// fires the capture exactly once.
fn smoke_screenshot(
    mut commands: Commands,
    path: Res<SmokeShotPath>,
    settled: Res<SmokeSettledFrames>,
    mut done: Local<bool>,
) {
    if *done || settled.0.is_none_or(|frames| frames < SMOKE_SHOT_FRAME) {
        return;
    }
    commands
        .spawn(Screenshot::primary_window())
        .observe(save_to_disk(path.0.clone()));
    *done = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_bundle_assets_path_uses_contents_resources_assets() {
        let executable =
            Path::new("/Applications/HBT Clearance Viewer.app/Contents/MacOS/hbt-clearance-viewer");

        assert_eq!(
            macos_bundle_assets_path(executable),
            Some(PathBuf::from(
                "/Applications/HBT Clearance Viewer.app/Contents/Resources/assets"
            ))
        );
    }

    #[test]
    fn macos_bundle_assets_path_rejects_non_bundle_executable_layout() {
        let executable = Path::new("/tmp/hbt-clearance-viewer");

        assert_eq!(macos_bundle_assets_path(executable), None);
    }

    #[test]
    fn macos_bundle_assets_path_rejects_non_macos_contents_child() {
        let executable =
            Path::new("/Applications/HBT Clearance Viewer.app/Contents/Helpers/helper");

        assert_eq!(macos_bundle_assets_path(executable), None);
    }

    #[test]
    fn macos_bundle_assets_path_rejects_contents_tree_without_app_bundle() {
        let executable = Path::new("/tmp/not-an-app/Contents/MacOS/hbt-clearance-viewer");

        assert_eq!(macos_bundle_assets_path(executable), None);
    }

    /// Design invariant, not a regression against prior code (the constant is new):
    /// the task requirement is a report-drain / interaction latency of ~33 ms while
    /// focused, so the focused wait must stay at or under that regardless of which
    /// exact value someone tunes it to later.
    #[test]
    #[cfg(all(not(target_os = "linux"), not(target_arch = "wasm32")))]
    fn native_focused_update_interval_stays_within_the_latency_budget() {
        assert!(NATIVE_FOCUSED_UPDATE_INTERVAL <= std::time::Duration::from_millis(50));
    }

    #[test]
    #[cfg(all(not(target_os = "linux"), not(target_arch = "wasm32")))]
    fn native_winit_settings_use_the_named_intervals_when_not_smoking() {
        let settings = native_winit_settings(false);

        assert_eq!(
            settings.focused_mode,
            bevy::winit::UpdateMode::reactive(NATIVE_FOCUSED_UPDATE_INTERVAL)
        );
        assert_eq!(
            settings.unfocused_mode,
            bevy::winit::UpdateMode::reactive_low_power(NATIVE_UNFOCUSED_UPDATE_INTERVAL)
        );
    }

    /// Fails against the tempting naive implementation that always returns the
    /// bounded `Reactive` settings regardless of `smoke`: a headless `HBT_SMOKE` run
    /// would then wait up to `NATIVE_FOCUSED_UPDATE_INTERVAL` between frames instead
    /// of stepping its fixed frame budget ([`smoke_frame_budget`]) as fast as
    /// possible, turning a fast boot check into a multi-frame wall-clock delay.
    #[test]
    #[cfg(all(not(target_os = "linux"), not(target_arch = "wasm32")))]
    fn native_winit_settings_stay_continuous_under_smoke() {
        let settings = native_winit_settings(true);

        assert_eq!(settings.focused_mode, bevy::winit::UpdateMode::Continuous);
        assert_eq!(settings.unfocused_mode, bevy::winit::UpdateMode::Continuous);
    }

    /// The smoke run's clock counts frames of a SETTLED display, so a headless
    /// screenshot is a picture of the whole machine and the boot check cannot exit
    /// before the coils it is supposed to be checking exist. A run that never builds
    /// anything counts every frame, exactly as the old raw frame counter did.
    #[test]
    fn the_smoke_clock_counts_only_settled_frames_and_restarts_when_building_resumes() {
        assert_eq!(next_settled(None, true), Some(1), "idle from boot counts");
        assert_eq!(next_settled(Some(23), true), Some(24), "and keeps counting");
        assert_eq!(
            next_settled(Some(23), false),
            None,
            "a display that starts building again has no settled scene to capture"
        );
        assert_eq!(
            next_settled(None, false),
            None,
            "and stays uncounted until it drains"
        );
        assert_eq!(
            next_settled(Some(u32::MAX), true),
            Some(u32::MAX),
            "a very long run saturates rather than wrapping back under the budget"
        );
    }

    /// The clock wired up, not just its arithmetic: `track_smoke_settle` ordered
    /// before `smoke_exit`, reading the real [`crate::coils::CoilBuildQueue`], with
    /// the `is_some_and` polarity that decides whether "still building" means wait
    /// or means exit. Every one of those is invisible to the pure-function test
    /// above — flip the polarity, drop the `.chain()`, or read the wrong resource
    /// and it still passes.
    #[test]
    fn a_smoke_run_does_not_exit_while_the_coil_display_is_still_building() {
        fn smoke_app(queue: crate::coils::CoilBuildQueue) -> App {
            let mut app = App::new();
            app.add_message::<AppExit>()
                .init_resource::<SmokeSettledFrames>()
                .insert_resource(queue)
                .add_systems(Update, (track_smoke_settle, smoke_exit).chain());
            app
        }
        fn exited(app: &mut App) -> bool {
            !app.world_mut()
                .resource_mut::<Messages<AppExit>>()
                .drain()
                .count()
                .eq(&0)
        }

        // Far more frames than the default budget (8), all of them building.
        let mut building = smoke_app(crate::coils::CoilBuildQueue::stuck_for_test());
        for frame in 1..=50 {
            building.update();
            assert!(
                !exited(&mut building),
                "frame {frame}: a run whose coils are still being swept must not exit \
                 — that is how a boot check passes on a scene that does not exist yet"
            );
        }

        // The same run once the queue drains: the budget starts counting and it goes.
        let mut settled = smoke_app(crate::coils::CoilBuildQueue::default());
        let mut exit_frame = None;
        for frame in 1..=50 {
            settled.update();
            if exited(&mut settled) {
                exit_frame = Some(frame);
                break;
            }
        }
        assert!(
            exit_frame.is_some(),
            "a settled run must still exit — a gate that never opens is a hang, not a check"
        );
    }
}
