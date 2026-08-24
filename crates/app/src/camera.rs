//! Viewer camera: the `bevy_editor_cam` CAD controller, with HTML-parity input.
//!
//! The hand-rolled az/el/r orbit was replaced by [`bevy_editor_cam`] 0.8 (Phase 1 of
//! the navigation/UX plan): it gives depth-true zoom-to-cursor, unit-aware wheel zoom,
//! momentum, and pixel-perfect pan by reusing the `MeshPickingPlugin` hit tests the app
//! already runs. Two things are customised:
//!
//! 1. **Input mapping.** The crate's default is RMB-orbit / LMB-pan; this viewer (and
//!    the HTML demo it ports) is LMB-orbit / RMB-or-Shift-pan / wheel-zoom. So
//!    [`DefaultInputPlugin`] is disabled and [`viewer_camera_inputs`] emits the crate's
//!    [`EditorCamInputMessage`]s with the buttons we want; the crate's own
//!    `receive_messages`/`send_pointer_inputs` still do the anchor + zoom math.
//! 2. **Reset / spin / focus.** The controller is transform-and-anchor based (no
//!    az/el/r), so these are driven by writing the camera `Transform` while the
//!    controller is [`CurrentMotion::Stationary`] (the crate explicitly supports moving
//!    the camera between user motions). All of that knowledge stays in this module;
//!    other crates request it through the [`CameraCommand`] message — they never touch
//!    `EditorCam`.
//! 3. **FPS fly mode.** `C` toggles a pointer-locked first-person mode ([`CameraMode`]):
//!    mouse looks, `WASD` moves along the view, `Q`/`E` descend/climb, `Shift` sprints,
//!    the wheel adjusts [`FlySpeed`]. While flying the `EditorCam` controller is fully
//!    disabled (the over-UI gate is mode-aware) and the camera `Transform` is driven
//!    directly; `Esc`/`C` (or focus loss) exits and reseats the controller's anchor,
//!    `R` exits and falls through to the normal Reset. See
//!    `docs/fps_fly_camera_implementation_plan.md`.
//!
//! The camera still carries the child point light (the HTML `camLight`).

use bevy::camera::primitives::Aabb;
#[cfg(not(target_arch = "wasm32"))]
use bevy::core_pipeline::oit::OrderIndependentTransparencySettings;
use bevy::input::mouse::{AccumulatedMouseMotion, MouseWheel};
use bevy::picking::pointer::PointerId;
use bevy::picking::PickingSystems;
use bevy::prelude::*;
use bevy::window::{CursorGrabMode, CursorOptions, PrimaryWindow, WindowFocused};
use bevy_editor_cam::controller::motion::CurrentMotion;
use bevy_editor_cam::controller::projections::PerspectiveSettings;
use bevy_editor_cam::controller::zoom::ZoomLimits;
use bevy_editor_cam::input::{
    CameraPointerMap, DefaultInputPlugin, EditorCamInputMessage, MotionKind,
};
use bevy_editor_cam::prelude::*;

use crate::coil_drag::CoilDrag;
use crate::state::{CoilTag, FluxSurfaceTag, GroupTag, MachineMeshes};
use crate::ui::PointerOverUi;

/// Installs the `bevy_editor_cam` controller (minus its default input), the
/// HTML-parity input system, and the reset/spin/focus command handlers.
pub struct CameraPlugin;

impl Plugin for CameraPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<AutoSpin>()
            .init_resource::<CameraFocus>()
            .init_resource::<CameraFit>()
            .init_resource::<CameraMode>()
            .init_resource::<FlySpeed>()
            // `DefaultInputPlugin` normally provides these; we disable it (below) to
            // remap the buttons, so we register its message + pointer map ourselves.
            .init_resource::<CameraPointerMap>()
            .add_message::<EditorCamInputMessage>()
            // Registered by `WindowPlugin` in the real app (re-adding is a no-op);
            // added here so headless tests of `fly_mode_toggle` work on a bare `App`.
            .add_message::<WindowFocused>()
            .add_message::<CameraCommand>()
            .add_plugins(
                DefaultEditorCamPlugins
                    .build()
                    .disable::<DefaultInputPlugin>(),
            )
            .add_systems(Startup, setup_camera)
            // Same schedule/ordering as the crate's `DefaultInputPlugin`: after picking
            // (so hit tests are ready for the anchor) and before the controller applies.
            .add_systems(
                PreUpdate,
                (
                    // Gate scene motion off while the pointer is over a UI panel, BEFORE
                    // the input system runs, so a wheel notch over a panel scrolls the
                    // panel (`ui::scroll_panels`) and never also zooms the scene. Reads
                    // the SSOT `PointerOverUi` (`ui::track_pointer_over_ui`, same
                    // `PreUpdate` after picking).
                    gate_camera_over_ui.after(crate::ui::track_pointer_over_ui),
                    viewer_camera_inputs,
                    EditorCamInputMessage::receive_messages,
                    EditorCamInputMessage::send_pointer_inputs,
                )
                    .chain()
                    .after(PickingSystems::Last)
                    .before(EditorCam::update_camera_positions),
            )
            .add_systems(
                Update,
                // Fly mode runs first so a same-frame mode flip is seen by the rest of
                // the chain: `R` while flying exits in `fly_mode_toggle`, then
                // `camera_key_input` (now in `Cad`) issues the normal Reset.
                (
                    fly_mode_toggle,
                    fly_look,
                    fly_move,
                    fly_speed_wheel,
                    camera_key_input,
                    apply_camera_commands,
                    apply_spin,
                )
                    .chain(),
            )
            // `Last`: after `PostUpdate` has computed mesh `Aabb`s and propagated
            // `GlobalTransform`, so the union is over current world-space bounds.
            .add_systems(Last, update_camera_fit);
    }
}

/// Vertical FOV in radians (HTML perspective camera is 45°).
const FOV_RADIANS: f32 = std::f32::consts::FRAC_PI_4;
/// Reset / fit framing angles (HTML `az=35, el=24, r = fitR*2.2`).
const RESET_AZ_DEG: f32 = 35.0;
const RESET_EL_DEG: f32 = 24.0;
/// Fallback fitted bounding-sphere radius before any geometry has loaded (mirrors the
/// old `Orbit::default` value so the very first frame is unchanged); replaced live by
/// [`update_camera_fit`] once the machine + loaded-design meshes exist.
const DEFAULT_FIT_RADIUS: f32 = 1.25;
/// Floor for the fitted radius, so a degenerate/tiny bound can't frame the camera on
/// top of the geometry.
const MIN_FIT_RADIUS: f32 = 0.05;
/// Reset distance = `CameraFit::radius * FIT_RADIUS_MULT` (HTML `fitR * 2.2`).
const FIT_RADIUS_MULT: f32 = 2.2;
/// Focus distance = `CameraFit::radius * FOCUS_RADIUS_MULT` — the tighter framing the
/// "Focus violation" action used (old `Orbit.radius = fit_radius * 0.65`).
const FOCUS_RADIUS_MULT: f32 = 0.65;
/// Auto-spin rate. The HTML advanced azimuth `0.18°` per *frame*; at 60 Hz that is
/// `10.8°/s`, now applied time-based so the speed is identical at 60 vs 120 Hz.
const SPIN_DEG_PER_SEC: f32 = 10.8;
/// Fly-mode mouselook sensitivity, radians of yaw/pitch per pixel of mouse motion.
const FLY_LOOK_RAD_PER_PX: f32 = 0.0025;
/// Fly-mode pitch clamp (±88°): keeps the look direction off the poles so the
/// yaw/pitch decomposition in [`yaw_pitch_of`] stays well-conditioned and the view
/// can never flip over the top.
const FLY_PITCH_LIMIT_RAD: f32 = 88.0 * std::f32::consts::PI / 180.0;
/// `Shift` sprint multiplier while flying.
const FLY_SPRINT_MULT: f32 = 4.0;
/// Wheel speed adjust: one notch multiplies/divides [`FlySpeed`] by this factor.
const FLY_SPEED_WHEEL_STEP: f32 = 1.15;
/// [`FlySpeed`] clamp, as multiples of the fitted machine radius per second.
const FLY_SPEED_MIN_MULT: f32 = 0.01;
const FLY_SPEED_MAX_MULT: f32 = 20.0;

/// Marks the viewer's camera entity so other systems (and other crates) can find it
/// without depending on `bevy_editor_cam`'s [`EditorCam`].
#[derive(Component, Debug, Clone, Copy)]
pub struct ViewerCamera;

/// Whether auto-spin is active. Toggled by `Space` / the Spin button; consumed by
/// [`apply_spin`], which only rotates while the controller is idle.
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct AutoSpin(pub bool);

/// The world-space pivot the auto-spin rotates about and that Reset/Focus recenter on
/// (the render-frame machine centre by default). This is NOT a transform-driving
/// facade — it is only read by [`apply_spin`] (while idle) and set on reset/focus.
#[derive(Resource, Debug, Clone, Copy)]
pub struct CameraFocus(pub Vec3);

impl Default for CameraFocus {
    fn default() -> Self {
        // The Z-up→Y-up root puts the torus centre at the world origin.
        Self(Vec3::ZERO)
    }
}

/// The real fitted bounding sphere of the loaded machine plus design geometry, in the
/// render frame. Recomputed by [`update_camera_fit`] from mesh AABBs once the GLB is
/// ready; consumed by Reset/Focus so framing tracks the actual design instead of a
/// hardcoded guess. Defaults to the pre-load fallback so startup framing is unchanged.
#[derive(Resource, Debug, Clone, Copy)]
pub struct CameraFit {
    /// Render-frame centre of the fitted bounding sphere.
    pub center: Vec3,
    /// Radius of the fitted bounding sphere (metres), floored at [`MIN_FIT_RADIUS`].
    pub radius: f32,
}

impl Default for CameraFit {
    fn default() -> Self {
        Self {
            center: Vec3::ZERO,
            radius: DEFAULT_FIT_RADIUS,
        }
    }
}

/// Which controller drives the camera: the CAD orbit controller (`bevy_editor_cam`,
/// the default) or the pointer-locked FPS fly mode. The single source of truth for
/// the mode — consumed by the over-UI gate, the CAD input/key systems, auto-spin,
/// the fly systems, and the UI's "FLY" badge / panel-scroll gate.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CameraMode {
    /// `bevy_editor_cam` orbit/pan/zoom (the default).
    #[default]
    Cad,
    /// Pointer-locked first-person fly: mouse looks, `WASD`+`Q`/`E` move.
    Fly,
}

/// Fly-mode speed in metres per second. `None` until the user first adjusts it with
/// the wheel; until then the live default is the fitted machine radius per second
/// (size-aware — an absolute constant would be wrong for any other model).
#[derive(Resource, Debug, Clone, Copy, Default)]
struct FlySpeed(Option<f32>);

impl FlySpeed {
    /// The effective speed: the user's wheel-adjusted value, or `fit.radius` m/s.
    fn metres_per_sec(&self, fit: &CameraFit) -> f32 {
        self.0.unwrap_or(fit.radius)
    }
}

/// A request to the camera, written by the UI buttons and the keyboard handler so the
/// `EditorCam` plumbing stays entirely inside this module (SSOT / information hiding).
#[derive(Message, Debug, Clone, Copy)]
pub enum CameraCommand {
    /// Re-frame the whole machine at the fitted default framing (HTML `R` / `b-reset`).
    Reset,
    /// Flip auto-spin (HTML `Space` / `b-spin`).
    ToggleSpin,
    /// Frame the given render-frame world point (the "Focus violation" action).
    Focus(Vec3),
}

/// The fitted framing as an `(eye, target)` pair: look at the fit centre from the HTML
/// `az/el` angles at `fit.radius * FIT_RADIUS_MULT`.
fn reset_eye_target(fit: &CameraFit) -> (Vec3, Vec3) {
    let target = fit.center;
    let r = fit.radius * FIT_RADIUS_MULT;
    let az = RESET_AZ_DEG.to_radians();
    let el = RESET_EL_DEG.to_radians();
    let eye = target + r * Vec3::new(el.cos() * az.cos(), el.sin(), el.cos() * az.sin());
    (eye, target)
}

/// Spawn the perspective camera with the `EditorCam` controller and its child point
/// light (`camLight`), framed at the fitted default (real geometry reframes once loaded).
fn setup_camera(mut commands: Commands, fit: Res<CameraFit>) {
    let (eye, target) = reset_eye_target(&fit);
    let distance = (eye - target).length();
    let mut camera = commands.spawn((
        Camera3d::default(),
        Msaa::Off,
        // `near` is intentionally omitted: the controller rewrites the near plane
        // every frame from the anchor depth, bounded by `EditorCam.perspective`
        // below. `far` is left fixed (the controller does not touch it).
        Projection::Perspective(PerspectiveProjection {
            fov: FOV_RADIANS,
            far: 200.0,
            ..default()
        }),
        Transform::from_translation(eye).looking_at(target, Vec3::Y),
        EditorCam {
            // Keep "up" fixed to Y like the old el clamp, so the horizon never rolls.
            orbit_constraint: OrbitConstraint::Fixed {
                up: Vec3::Y,
                can_pass_tdc: false,
            },
            // Bound the dynamic near plane: floor at 0.1 mm so a few-mm gap can be
            // zoomed into without near-plane clipping, ceiling at 0.5 m so the near
            // plane can't drift toward the fixed `far: 200` when zoomed far out (the
            // crate default ceiling is unbounded). Replaces the old radius clamp's
            // close-approach floor (Phase 2, #4).
            perspective: PerspectiveSettings {
                near_clip_limits: 1e-4..0.5,
                near_clip_multiplier: 0.05,
            },
            // Allow a tight close-up (mm gaps on a ~1 m torus) without zooming
            // through parts.
            zoom_limits: ZoomLimits {
                min_size_per_pixel: 1e-5,
                max_size_per_pixel: 1.0,
                zoom_through_objects: false,
            },
            // Seed the fallback orbit/zoom pivot at the machine centre so the very
            // first interaction (before any pick hit) rotates about the machine.
            last_anchor_depth: -(distance as f64),
            ..default()
        },
        ViewerCamera,
    ));
    #[cfg(not(target_arch = "wasm32"))]
    camera.insert(OrderIndependentTransparencySettings::default());
    camera.with_children(|parent| {
        parent.spawn((
            PointLight {
                color: Color::WHITE,
                intensity: 60_000.0, // lumens; soft fill that follows the eye
                range: 50.0,
                shadows_enabled: false,
                ..default()
            },
            Transform::default(),
        ));
    });
}

/// Enable or disable the controller's pan/orbit/zoom from the SSOT [`PointerOverUi`]
/// flag: while the pointer is over a UI panel every scene motion is off, so a
/// drag or wheel that begins over a panel moves only the panel/UI; otherwise the
/// three motions are on. A live coil drag ([`CoilDrag::is_active`]) suspends them the
/// same way, so an LMB drag that grabs a coil moves the coil instead of orbiting.
/// Only writes on a state change so it never churns. This is the camera half of the
/// scroll-vs-zoom mutual exclusion — `ui::scroll_panels` scrolls the panel in exactly
/// the state this disables zoom.
fn gate_camera_over_ui(
    over_ui: Res<PointerOverUi>,
    mode: Res<CameraMode>,
    drag: Res<CoilDrag>,
    mut cameras: Query<&mut EditorCam, With<ViewerCamera>>,
) {
    let Ok(mut editor_cam) = cameras.single_mut() else {
        return;
    };
    // While flying, the CAD controller is unconditionally off — the fly systems own
    // the transform and the (locked) pointer must never start an orbit/pan/zoom. A
    // coil drag likewise owns the pointer for the drag's duration.
    let enabled = !over_ui.0 && *mode == CameraMode::Cad && !drag.is_active();
    // `EnabledMotion` has no `PartialEq`; the three flags always move together here,
    // so one field comparison is the change guard.
    if editor_cam.enabled_motion.zoom != enabled {
        editor_cam.enabled_motion = EnabledMotion {
            pan: enabled,
            orbit: enabled,
            zoom: enabled,
        };
    }
}

/// HTML-parity input: LMB orbits, RMB or Shift+LMB pans, the wheel zooms. A streamlined
/// single-camera copy of `bevy_editor_cam::input::default_camera_inputs` (which the
/// crate documents is meant to be replaced) — it only decides *which* motion to start;
/// the reused `receive_messages`/`send_pointer_inputs` compute the anchor and feed the
/// pointer/zoom deltas. Any manual interaction implicitly stops auto-spin via
/// [`apply_spin`]'s `Stationary` guard.
fn viewer_camera_inputs(
    mode: Res<CameraMode>,
    mut controller: MessageWriter<EditorCamInputMessage>,
    mut mouse_wheel: MessageReader<MouseWheel>,
    mouse_input: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    cameras: Query<(Entity, &EditorCam), With<ViewerCamera>>,
) {
    // Fly mode owns the pointer (locked) and the wheel (speed); start no CAD motion.
    if *mode != CameraMode::Cad {
        mouse_wheel.clear();
        return;
    }
    let Ok((camera, editor_cam)) = cameras.single() else {
        return;
    };

    // End the active motion when its button is released, or when a wheel-zoom's smoothed
    // velocity has decayed to zero (mirrors the crate's zoom-stop so wheel zoom doesn't
    // stick after scrolling halts).
    let zoom_settled = editor_cam.current_motion.is_zooming_only()
        && editor_cam
            .current_motion
            .inputs()
            .map(|inputs| inputs.zoom_velocity_abs(editor_cam.smoothing.zoom.mul_f32(2.0)))
            .unwrap_or(0.0)
            <= 0.0;
    if mouse_input.any_just_released([MouseButton::Left, MouseButton::Right]) || zoom_settled {
        controller.write(EditorCamInputMessage::End { camera });
    }

    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let pointer = PointerId::Mouse;
    if mouse_input.just_pressed(MouseButton::Right)
        || (mouse_input.just_pressed(MouseButton::Left) && shift)
    {
        controller.write(EditorCamInputMessage::Start {
            kind: MotionKind::PanZoom,
            camera,
            pointer,
        });
    } else if mouse_input.just_pressed(MouseButton::Left) {
        controller.write(EditorCamInputMessage::Start {
            kind: MotionKind::OrbitZoom,
            camera,
            pointer,
        });
    } else if mouse_wheel.read().map(|wheel| wheel.y.abs()).sum::<f32>() > 0.0 {
        controller.write(EditorCamInputMessage::Start {
            kind: MotionKind::Zoom,
            camera,
            pointer,
        });
    }
    // The reused `send_pointer_inputs` reads the wheel through its own reader cursor;
    // clearing here only advances this system's cursor (it does not drop those events).
    mouse_wheel.clear();
}

/// `R` resets the framing, `Space` toggles spin — routed through [`CameraCommand`] so the
/// keyboard and the UI buttons share one handler. Inert while flying (`fly_mode_toggle`
/// runs earlier in the chain, so `R`-exits-fly lands here as `Cad` and resets normally).
fn camera_key_input(
    mode: Res<CameraMode>,
    keys: Res<ButtonInput<KeyCode>>,
    mut commands: MessageWriter<CameraCommand>,
) {
    if *mode != CameraMode::Cad {
        return;
    }
    if keys.just_pressed(KeyCode::KeyR) {
        commands.write(CameraCommand::Reset);
    }
    if keys.just_pressed(KeyCode::Space) {
        commands.write(CameraCommand::ToggleSpin);
    }
}

/// Apply queued [`CameraCommand`]s by moving the camera while the controller is idle
/// (the crate supports moving the camera between user motions). `Reset`/`Focus` write the
/// transform, recenter [`CameraFocus`], reseat the controller's fallback anchor depth,
/// and cancel any in-flight momentum.
fn apply_camera_commands(
    mut messages: MessageReader<CameraCommand>,
    mut spin: ResMut<AutoSpin>,
    mut focus: ResMut<CameraFocus>,
    fit: Res<CameraFit>,
    mut cameras: Query<(&mut Transform, &mut EditorCam), With<ViewerCamera>>,
) {
    let Ok((mut transform, mut editor_cam)) = cameras.single_mut() else {
        messages.clear();
        return;
    };
    for command in messages.read() {
        match command {
            CameraCommand::ToggleSpin => spin.0 = !spin.0,
            CameraCommand::Reset => {
                let (eye, target) = reset_eye_target(&fit);
                place_camera(&mut transform, &mut editor_cam, eye, target);
                focus.0 = target;
                spin.0 = false;
            }
            CameraCommand::Focus(target) => {
                let target = *target;
                // Keep the current viewing direction and dolly in to the tighter radius.
                let direction = *transform.forward();
                let eye = target - direction * (fit.radius * FOCUS_RADIUS_MULT);
                place_camera(&mut transform, &mut editor_cam, eye, target);
                focus.0 = target;
                spin.0 = false;
            }
        }
    }
}

/// Point the camera at `target` from `eye`, and tell the controller where the new
/// fallback pivot is (so the next orbit/zoom rotates about the framed point) while
/// cancelling any momentum/in-flight motion.
fn place_camera(transform: &mut Transform, editor_cam: &mut EditorCam, eye: Vec3, target: Vec3) {
    *transform = Transform::from_translation(eye).looking_at(target, Vec3::Y);
    editor_cam.last_anchor_depth = -((eye - target).length() as f64);
    editor_cam.current_motion = CurrentMotion::Stationary;
}

/// Advance auto-spin: rotate the camera about [`CameraFocus`] each frame, time-based, but
/// only while the controller is idle — so grabbing the camera (which makes it
/// `UserControlled`/`Momentum`) instantly halts the spin, matching the old "any input
/// cancels spin" behaviour.
fn apply_spin(
    spin: Res<AutoSpin>,
    mode: Res<CameraMode>,
    focus: Res<CameraFocus>,
    time: Res<Time>,
    mut cameras: Query<(&mut Transform, &EditorCam), With<ViewerCamera>>,
) {
    // Entering fly mode turns spin off, but a (locked-cursor) click on the Spin
    // button could re-arm it mid-flight; never rotate while the fly systems drive.
    if !spin.0 || *mode != CameraMode::Cad {
        return;
    }
    let Ok((mut transform, editor_cam)) = cameras.single_mut() else {
        return;
    };
    if !matches!(editor_cam.current_motion, CurrentMotion::Stationary) {
        return;
    }
    let yaw = (SPIN_DEG_PER_SEC * time.delta_secs()).to_radians();
    transform.rotate_around(focus.0, Quat::from_rotation_y(yaw));
}

// --- FPS fly mode --------------------------------------------------------------

/// Enter/exit fly mode. `C` toggles; `Esc`, `R`, or window focus loss exit (a locked,
/// hidden cursor would otherwise be a trap after cmd-tab). Entering locks + hides the
/// cursor and halts the CAD controller (momentum + spin); exiting releases the cursor
/// and reseats the controller's fallback anchor at the current distance to
/// [`CameraFocus`] so the first orbit after flying pivots sensibly. `R` only exits
/// here — `camera_key_input` runs later in the chain, sees `Cad`, and issues the
/// normal Reset (one handler for `R`, no duplication).
fn fly_mode_toggle(
    keys: Res<ButtonInput<KeyCode>>,
    mut focus_events: MessageReader<WindowFocused>,
    mut mode: ResMut<CameraMode>,
    mut spin: ResMut<AutoSpin>,
    focus: Res<CameraFocus>,
    mut windows: Query<&mut CursorOptions, With<PrimaryWindow>>,
    mut cameras: Query<(&Transform, &mut EditorCam), With<ViewerCamera>>,
) {
    let lost_focus = focus_events.read().any(|event| !event.focused);
    let toggle = keys.just_pressed(KeyCode::KeyC);
    match *mode {
        CameraMode::Cad if toggle => {
            let Ok((_, mut editor_cam)) = cameras.single_mut() else {
                return;
            };
            editor_cam.current_motion = CurrentMotion::Stationary;
            spin.0 = false;
            set_cursor(&mut windows, CursorGrabMode::Locked, false);
            *mode = CameraMode::Fly;
        }
        CameraMode::Fly
            if toggle
                || keys.just_pressed(KeyCode::Escape)
                || keys.just_pressed(KeyCode::KeyR)
                || lost_focus =>
        {
            let Ok((transform, mut editor_cam)) = cameras.single_mut() else {
                return;
            };
            editor_cam.last_anchor_depth = -((transform.translation - focus.0).length() as f64);
            editor_cam.current_motion = CurrentMotion::Stationary;
            set_cursor(&mut windows, CursorGrabMode::None, true);
            *mode = CameraMode::Cad;
        }
        _ => {}
    }
}

/// Lock-or-release the primary window's cursor (a no-op headless, where no window
/// entity exists).
fn set_cursor(
    windows: &mut Query<&mut CursorOptions, With<PrimaryWindow>>,
    grab_mode: CursorGrabMode,
    visible: bool,
) {
    if let Ok(mut cursor) = windows.single_mut() {
        cursor.grab_mode = grab_mode;
        cursor.visible = visible;
    }
}

/// Fly-mode mouselook. Stateless by design: yaw/pitch are re-derived from the live
/// `Transform` each frame ([`yaw_pitch_of`]), the mouse delta is applied, pitch is
/// clamped, and the rotation is rebuilt with roll = 0 — so the horizon can never
/// roll, and external teleports (`F` focus, `[`/`]` stepping) compose for free.
fn fly_look(
    mode: Res<CameraMode>,
    motion: Res<AccumulatedMouseMotion>,
    mut cameras: Query<&mut Transform, With<ViewerCamera>>,
) {
    if *mode != CameraMode::Fly || motion.delta == Vec2::ZERO {
        return;
    }
    let Ok(mut transform) = cameras.single_mut() else {
        return;
    };
    let (yaw, pitch) = yaw_pitch_of(&transform);
    let yaw = yaw - motion.delta.x * FLY_LOOK_RAD_PER_PX;
    let pitch = (pitch - motion.delta.y * FLY_LOOK_RAD_PER_PX)
        .clamp(-FLY_PITCH_LIMIT_RAD, FLY_PITCH_LIMIT_RAD);
    transform.rotation = Quat::from_euler(EulerRot::YXZ, yaw, pitch, 0.0);
}

/// The camera's `(yaw, pitch)` about Y-up, from its forward vector. With roll = 0 and
/// `YXZ` euler order, `forward = (-cos p · sin y, sin p, -cos p · cos y)`, so
/// `pitch = asin(f.y)` and `yaw = atan2(-f.x, -f.z)` (well-conditioned within the
/// ±88° pitch clamp, where `cos p > 0`).
fn yaw_pitch_of(transform: &Transform) -> (f32, f32) {
    let f = *transform.forward();
    (f32::atan2(-f.x, -f.z), f.y.clamp(-1.0, 1.0).asin())
}

/// Fly-mode movement: `WASD` along the full look direction (spectator style — `W`
/// flies where you look, including up/down), `Q`/`E` world down/up, `Shift` sprint,
/// time-based so the speed is frame-rate independent.
fn fly_move(
    mode: Res<CameraMode>,
    keys: Res<ButtonInput<KeyCode>>,
    time: Res<Time>,
    speed: Res<FlySpeed>,
    fit: Res<CameraFit>,
    mut cameras: Query<&mut Transform, With<ViewerCamera>>,
) {
    if *mode != CameraMode::Fly {
        return;
    }
    let Ok(mut transform) = cameras.single_mut() else {
        return;
    };
    let direction = fly_direction(&keys, &transform);
    if direction == Vec3::ZERO {
        return;
    }
    let sprint = if keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight) {
        FLY_SPRINT_MULT
    } else {
        1.0
    };
    transform.translation += direction * speed.metres_per_sec(&fit) * sprint * time.delta_secs();
}

/// The normalized world-space movement direction for the currently pressed fly keys,
/// in the camera's frame (`W`/`S` = ±look, `D`/`A` = ±right, `E`/`Q` = world ±Y).
/// Zero when no movement key is down or opposing keys cancel.
fn fly_direction(keys: &ButtonInput<KeyCode>, transform: &Transform) -> Vec3 {
    let forward = *transform.forward();
    let right = *transform.right();
    let mut direction = Vec3::ZERO;
    if keys.pressed(KeyCode::KeyW) {
        direction += forward;
    }
    if keys.pressed(KeyCode::KeyS) {
        direction -= forward;
    }
    if keys.pressed(KeyCode::KeyD) {
        direction += right;
    }
    if keys.pressed(KeyCode::KeyA) {
        direction -= right;
    }
    if keys.pressed(KeyCode::KeyE) {
        direction += Vec3::Y;
    }
    if keys.pressed(KeyCode::KeyQ) {
        direction -= Vec3::Y;
    }
    direction.normalize_or_zero()
}

/// Wheel notches scale [`FlySpeed`] while flying (zoom is meaningless first-person;
/// the CAD controller is disabled, and `ui::scroll_panels` is mode-gated, so the
/// wheel is unambiguously the speed control here). Clamped to sane multiples of the
/// machine radius.
fn fly_speed_wheel(
    mode: Res<CameraMode>,
    mut wheel: MessageReader<MouseWheel>,
    fit: Res<CameraFit>,
    mut speed: ResMut<FlySpeed>,
) {
    if *mode != CameraMode::Fly {
        wheel.clear();
        return;
    }
    let notches: f32 = wheel.read().map(wheel_notches).sum();
    if notches == 0.0 {
        return;
    }
    let next = (speed.metres_per_sec(&fit) * FLY_SPEED_WHEEL_STEP.powf(notches)).clamp(
        fit.radius * FLY_SPEED_MIN_MULT,
        fit.radius * FLY_SPEED_MAX_MULT,
    );
    speed.0 = Some(next);
}

/// One wheel event's worth in notches, unit-aware. Mouse wheels report `Line`
/// (±1 per click); macOS trackpads report `Pixel` deltas in bursts of dozens of
/// small events per flick — counting each as a full notch would slam the speed to
/// its clamp in one gesture. ~150 px ≈ one notch, the same equivalence
/// `bevy_editor_cam`'s zoom input uses on this very stream.
fn wheel_notches(event: &MouseWheel) -> f32 {
    match event.unit {
        bevy::input::mouse::MouseScrollUnit::Line => event.y,
        bevy::input::mouse::MouseScrollUnit::Pixel => event.y / 150.0,
    }
}

/// World-space-bounds query over the machine, coil, and loaded flux-surface meshes,
/// aliased to satisfy clippy's
/// `type_complexity` lint (the codebase convention for multi-filter queries).
type FitBounds<'w, 's> = Query<
    'w,
    's,
    (&'static Aabb, &'static GlobalTransform),
    Or<(With<GroupTag>, With<CoilTag>, With<FluxSurfaceTag>)>,
>;

/// Recompute [`CameraFit`] from the real machine, coil, and flux-surface mesh bounds,
/// and reframe the camera **once** when the geometry first becomes available (the HTML
/// `fitCamera` on load). Runs in `Last` so the mesh `Aabb`s / `GlobalTransform`s are
/// current. Cheap: only recomputes while still un-fitted or when the geometry actually
/// changes (machine load, coil rebuild, flux-surface load), and the `framed` latch keeps
/// the reframe a one-shot — toggling a design's visibility never yanks the view (a
/// deliberate Reset re-fits to the new set).
#[allow(clippy::too_many_arguments)] // Bevy system: each param is an ECS binding
fn update_camera_fit(
    machine: Res<MachineMeshes>,
    coils_added: Query<(), Added<CoilTag>>,
    surfaces_added: Query<(), Added<FluxSurfaceTag>>,
    coil_builds: Res<crate::coils::CoilBuildQueue>,
    bounds: FitBounds,
    mut fit: ResMut<CameraFit>,
    mut camera_cmd: MessageWriter<CameraCommand>,
    mut framed: Local<bool>,
) {
    // Nothing to fit to until the machine geometry has loaded.
    if !machine.ready() {
        return;
    }
    if *framed && !machine.is_changed() && coils_added.is_empty() && surfaces_added.is_empty() {
        return;
    }
    let Some((center, radius)) = fitted_sphere(bounds.iter()) else {
        // Bounds not ready this frame (no AABBs yet) — retry next frame; keep `framed`
        // false so the one-shot reframe still fires once real bounds exist.
        return;
    };
    fit.center = center;
    fit.radius = radius;
    // The one-shot reframe waits for the coil display to settle. Coils are swept off
    // the schedule and committed over several frames, so while builds are still in
    // flight the spawned set is a PREFIX of the scene — framing it would latch the
    // view onto a partial machine and never re-fit. The fit itself keeps updating
    // meanwhile, so the reframe uses the complete bounds the moment they exist.
    if !*framed && coil_builds.is_idle() {
        *framed = true;
        camera_cmd.write(CameraCommand::Reset);
    }
}

/// Bounding sphere `(center, radius)` of the world-space union of the given mesh AABBs,
/// or `None` if the set is empty / produced no finite bound. The radius is the box
/// half-diagonal (a true enclosing sphere of the union AABB), floored at
/// [`MIN_FIT_RADIUS`].
fn fitted_sphere<'a>(
    bounds: impl Iterator<Item = (&'a Aabb, &'a GlobalTransform)>,
) -> Option<(Vec3, f32)> {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for (aabb, transform) in bounds {
        let center = Vec3::from(aabb.center);
        let half = Vec3::from(aabb.half_extents);
        // Transform all 8 local corners to world space (the affine can rotate the box,
        // so corner transform — not center±half — gives a correct world AABB).
        for sx in [-1.0_f32, 1.0] {
            for sy in [-1.0_f32, 1.0] {
                for sz in [-1.0_f32, 1.0] {
                    let corner = transform
                        .transform_point(center + Vec3::new(sx * half.x, sy * half.y, sz * half.z));
                    min = min.min(corner);
                    max = max.max(corner);
                }
            }
        }
    }
    if !min.is_finite() || !max.is_finite() || max.cmplt(min).any() {
        return None;
    }
    let center = (min + max) * 0.5;
    let radius = ((max - min) * 0.5).length().max(MIN_FIT_RADIUS);
    Some((center, radius))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_framing_centres_machine_at_fitted_distance() {
        // Reset must look at the fit centre from the fitted radius (HTML fitR*2.2), so
        // the whole machine is in frame after `R`.
        let fit = CameraFit {
            center: Vec3::new(0.1, 0.0, -0.2),
            radius: 1.4,
        };
        let (eye, target) = reset_eye_target(&fit);
        assert_eq!(target, fit.center);
        let distance = (eye - target).length();
        assert!(
            (distance - fit.radius * FIT_RADIUS_MULT).abs() < 1e-5,
            "reset distance {distance} should equal radius*{FIT_RADIUS_MULT}"
        );
        // Elevation is above the equator (target Y + positive offset), HTML el=24°.
        assert!(eye.y > target.y);
    }

    /// A machine ready to fit to: the vessel + shells targets `MachineShapes`
    /// requires, both tiny and far from anything else.
    fn ready_machine() -> MachineMeshes {
        use crate::test_support::cube_mesh;
        use hbt_clearance_core::{HardwareTarget, MachineShapes};

        MachineMeshes {
            shapes: Some(std::sync::Arc::new(
                MachineShapes::build(&[
                    HardwareTarget::new("vessel", "Vacuum vessel", cube_mesh([5.0, 5.0, 5.0], 1.0)),
                    HardwareTarget::new(
                        "shells",
                        "Conducting shells",
                        cube_mesh([-5.0, -5.0, -5.0], 1.0),
                    ),
                ])
                .expect("test machine shapes build"),
            )),
            ..default()
        }
    }

    /// `update_camera_fit` on a world holding one already-drawn coil-sized box, with
    /// the display build queue in the given state. Returns the reframe commands the
    /// pass emitted.
    fn framing_commands(queue: crate::coils::CoilBuildQueue) -> Vec<CameraCommand> {
        let mut app = App::new();
        app.add_message::<CameraCommand>()
            .init_resource::<CameraFit>()
            .insert_resource(ready_machine())
            .insert_resource(queue)
            .add_systems(Update, update_camera_fit);
        app.world_mut().spawn((
            CoilTag {
                id: "banana_001".to_string(),
                kind: crate::state::CoilKind::Tube,
            },
            Aabb {
                center: Vec3::ZERO.into(),
                half_extents: Vec3::splat(0.5).into(),
            },
            GlobalTransform::IDENTITY,
        ));

        app.update();
        app.world_mut()
            .resource_mut::<Messages<CameraCommand>>()
            .drain()
            .collect()
    }

    /// The reframe is a ONE-SHOT: whatever it frames is what the user sees until
    /// they reset by hand. Coils are now swept off the schedule and committed over
    /// several frames, so firing it while builds are still in flight would latch the
    /// view onto however much of the machine happened to exist that frame. Without
    /// the idle gate the first case below emits a `Reset` against a partial scene.
    #[test]
    fn the_one_shot_reframe_waits_for_the_display_to_finish_building() {
        assert!(
            framing_commands(crate::coils::CoilBuildQueue::stuck_for_test()).is_empty(),
            "no reframe may fire while coils are still being built"
        );
        let settled = framing_commands(crate::coils::CoilBuildQueue::default());
        assert!(
            matches!(settled.as_slice(), [CameraCommand::Reset]),
            "it must fire once the display has settled — a gate that never opens would \
             leave the machine permanently unframed — got {settled:?}"
        );
    }

    #[test]
    fn fitted_sphere_unions_two_boxes_into_enclosing_sphere() {
        // Two unit boxes (half-extent 0.5) centred at ±1 on X span x∈[-1.5, 1.5]; the
        // union AABB is 3×1×1, centred at the origin, with half-diagonal radius.
        let make = |x: f32| {
            (
                Aabb {
                    center: Vec3::new(x, 0.0, 0.0).into(),
                    half_extents: Vec3::splat(0.5).into(),
                },
                GlobalTransform::IDENTITY,
            )
        };
        let a = make(-1.0);
        let b = make(1.0);
        let (center, radius) = fitted_sphere([(&a.0, &a.1), (&b.0, &b.1)].into_iter()).unwrap();
        assert!((center - Vec3::ZERO).length() < 1e-6);
        let expected = (Vec3::new(3.0, 1.0, 1.0) * 0.5).length();
        assert!(
            (radius - expected).abs() < 1e-6,
            "radius {radius} vs {expected}"
        );
    }

    #[test]
    fn fitted_sphere_empty_is_none() {
        assert!(fitted_sphere(std::iter::empty()).is_none());
    }

    #[test]
    fn fit_bounds_query_includes_flux_surface_meshes() {
        let mut world = World::new();
        world.spawn((
            Aabb {
                center: Vec3::ZERO.into(),
                half_extents: Vec3::splat(0.5).into(),
            },
            GlobalTransform::IDENTITY,
            FluxSurfaceTag {
                design_id: 7,
                surface_index: 0,
                volume_label: Some(0.4254335960268311),
            },
        ));
        let mut state: bevy::ecs::system::SystemState<FitBounds> =
            bevy::ecs::system::SystemState::new(&mut world);
        let bounds = state.get(&world);

        assert_eq!(
            bounds.iter().count(),
            1,
            "surface-only artifacts must contribute to camera fit bounds"
        );
    }

    #[test]
    fn place_camera_frames_target_and_reseats_controller() {
        // Placing the camera must point it at the target, record the pivot depth as the
        // negated eye→target distance, and cancel any in-flight motion so the controller
        // does not fight the teleport on the next frame.
        let mut transform = Transform::default();
        let mut editor_cam = EditorCam::default();
        let eye = Vec3::new(2.0, 1.0, 0.0);
        let target = Vec3::new(0.0, 1.0, 0.0);
        place_camera(&mut transform, &mut editor_cam, eye, target);

        assert_eq!(transform.translation, eye);
        // Looking straight down -X at the target: forward ≈ (-1, 0, 0).
        assert!((transform.forward().as_vec3() - Vec3::NEG_X).length() < 1e-5);
        assert!((editor_cam.last_anchor_depth - -(eye - target).length() as f64).abs() < 1e-9);
        assert!(matches!(
            editor_cam.current_motion,
            CurrentMotion::Stationary
        ));
    }

    #[test]
    fn yaw_pitch_roundtrips_through_the_rebuilt_rotation() {
        // The stateless mouselook depends on extract(rebuild(yaw, pitch)) being the
        // identity inside the pitch clamp; drift here would make the view creep.
        for (yaw, pitch) in [
            (0.0_f32, 0.0_f32),
            (1.2, 0.7),
            (-2.8, -1.4),
            (3.0, FLY_PITCH_LIMIT_RAD),
        ] {
            let transform =
                Transform::from_rotation(Quat::from_euler(EulerRot::YXZ, yaw, pitch, 0.0));
            let (yaw_out, pitch_out) = yaw_pitch_of(&transform);
            // Compare directions (yaw is 2π-periodic).
            let a = Vec2::from_angle(yaw);
            let b = Vec2::from_angle(yaw_out);
            assert!(a.distance(b) < 1e-5, "yaw {yaw} round-tripped to {yaw_out}");
            assert!(
                (pitch - pitch_out).abs() < 1e-5,
                "pitch {pitch} round-tripped to {pitch_out}"
            );
        }
    }

    #[test]
    fn wheel_notches_are_unit_aware_so_a_trackpad_flick_is_not_dozens_of_notches() {
        // A mouse-wheel click is one notch; a macOS trackpad flick arrives as many
        // small Pixel-unit events (~150 px ≈ one notch). Counting each pixel event
        // as a full notch (the old `signum()` bug) made one flick slam FlySpeed to
        // its clamp.
        use bevy::input::mouse::MouseScrollUnit;
        let line = MouseWheel {
            unit: MouseScrollUnit::Line,
            x: 0.0,
            y: 1.0,
            window: Entity::PLACEHOLDER,
        };
        assert_eq!(wheel_notches(&line), 1.0);
        let pixel = MouseWheel {
            unit: MouseScrollUnit::Pixel,
            x: 0.0,
            y: 15.0,
            window: Entity::PLACEHOLDER,
        };
        assert!((wheel_notches(&pixel) - 0.1).abs() < 1e-6);
        // A 30-event trackpad burst of 5 px each ≈ one notch, not 30.
        let burst: f32 = (0..30)
            .map(|_| {
                wheel_notches(&MouseWheel {
                    unit: MouseScrollUnit::Pixel,
                    x: 0.0,
                    y: 5.0,
                    window: Entity::PLACEHOLDER,
                })
            })
            .sum();
        assert!(
            (burst - 1.0).abs() < 1e-6,
            "burst summed to {burst} notches"
        );
    }

    #[test]
    fn fly_direction_maps_keys_to_the_camera_frame() {
        // Camera at origin looking down -Z: W flies the look direction, D strafes
        // +X, E climbs world-up, and opposing keys cancel to zero.
        let transform = Transform::default().looking_to(Vec3::NEG_Z, Vec3::Y);
        let mut keys = ButtonInput::<KeyCode>::default();

        keys.press(KeyCode::KeyW);
        assert!((fly_direction(&keys, &transform) - Vec3::NEG_Z).length() < 1e-6);

        keys.press(KeyCode::KeyS);
        assert_eq!(fly_direction(&keys, &transform), Vec3::ZERO);

        let mut keys = ButtonInput::<KeyCode>::default();
        keys.press(KeyCode::KeyD);
        keys.press(KeyCode::KeyE);
        let expected = (Vec3::X + Vec3::Y).normalize();
        assert!((fly_direction(&keys, &transform) - expected).length() < 1e-6);
    }

    /// A bare `App` with everything `fly_mode_toggle`/`fly_look`/`fly_move` +
    /// `gate_camera_over_ui` need: the camera at `eye` looking at the origin, a
    /// primary window with default cursor options, and default input resources.
    fn fly_test_app(eye: Vec3) -> (App, Entity, Entity) {
        let mut app = App::new();
        app.init_resource::<CameraMode>()
            .init_resource::<FlySpeed>()
            .init_resource::<AutoSpin>()
            .init_resource::<CameraFocus>()
            .init_resource::<CameraFit>()
            .init_resource::<PointerOverUi>()
            .init_resource::<CoilDrag>()
            .init_resource::<Time>()
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<AccumulatedMouseMotion>()
            .add_message::<WindowFocused>();
        let camera = app
            .world_mut()
            .spawn((
                Transform::from_translation(eye).looking_at(Vec3::ZERO, Vec3::Y),
                EditorCam::default(),
                ViewerCamera,
            ))
            .id();
        let window = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow, CursorOptions::default()))
            .id();
        app.add_systems(
            Update,
            (fly_mode_toggle, gate_camera_over_ui, fly_look, fly_move).chain(),
        );
        (app, camera, window)
    }

    #[test]
    fn fly_toggle_locks_cursor_swaps_controller_and_reseats_anchor_on_exit() {
        // `C` must enter fly (cursor locked + hidden, every EditorCam motion off);
        // `Esc` must exit (cursor restored, motions back on, and the controller's
        // fallback anchor reseated at the live distance to the focus point so the
        // first orbit after flying pivots about the machine).
        let eye = Vec3::new(0.0, 0.0, 3.0);
        let (mut app, camera, window) = fly_test_app(eye);

        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyC);
        app.update();
        assert_eq!(*app.world().resource::<CameraMode>(), CameraMode::Fly);
        let cursor = app.world().entity(window).get::<CursorOptions>().unwrap();
        assert_eq!(cursor.grab_mode, CursorGrabMode::Locked);
        assert!(!cursor.visible);
        let editor_cam = app.world().entity(camera).get::<EditorCam>().unwrap();
        assert!(!editor_cam.enabled_motion.orbit);
        assert!(!editor_cam.enabled_motion.pan);
        assert!(!editor_cam.enabled_motion.zoom);

        let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
        keys.clear_just_pressed(KeyCode::KeyC);
        keys.press(KeyCode::Escape);
        app.update();
        assert_eq!(*app.world().resource::<CameraMode>(), CameraMode::Cad);
        let cursor = app.world().entity(window).get::<CursorOptions>().unwrap();
        assert_eq!(cursor.grab_mode, CursorGrabMode::None);
        assert!(cursor.visible);
        let editor_cam = app.world().entity(camera).get::<EditorCam>().unwrap();
        assert!(editor_cam.enabled_motion.orbit);
        // Anchor reseated at the eye→focus distance (focus defaults to the origin).
        assert!(
            (editor_cam.last_anchor_depth - -(eye.length() as f64)).abs() < 1e-6,
            "anchor depth {} should be {}",
            editor_cam.last_anchor_depth,
            -eye.length()
        );
    }

    #[test]
    fn fly_move_and_look_drive_the_transform_only_in_fly_mode() {
        // W in Cad mode must not move the camera; after `C`, W flies along the look
        // direction at FlySpeed (default = fit radius) and a huge upward mouse delta
        // pitches up but clamps at the ±88° limit.
        let eye = Vec3::new(0.0, 0.0, 3.0);
        let (mut app, camera, _) = fly_test_app(eye);

        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyW);
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(100));
        app.update();
        let pos = app.world().entity(camera).get::<Transform>().unwrap();
        assert_eq!(pos.translation, eye, "W must be inert in CAD mode");

        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyC);
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(100));
        app.update();
        let pos = app.world().entity(camera).get::<Transform>().unwrap();
        // Looking at the origin from +Z: forward is -Z; default speed = fit radius
        // (1.25 m/s) × 0.1 s = 0.125 m.
        let expected = eye + Vec3::NEG_Z * (CameraFit::default().radius * 0.1);
        assert!(
            (pos.translation - expected).length() < 1e-5,
            "W in fly mode should fly the look direction (got {:?})",
            pos.translation
        );

        // A huge upward mouse delta pitches up, clamped at the limit.
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear_just_pressed(KeyCode::KeyC);
        app.world_mut()
            .resource_mut::<AccumulatedMouseMotion>()
            .delta = Vec2::new(0.0, -100_000.0);
        app.update();
        let transform = app.world().entity(camera).get::<Transform>().unwrap();
        let (_, pitch) = yaw_pitch_of(transform);
        assert!(
            (pitch - FLY_PITCH_LIMIT_RAD).abs() < 1e-4,
            "pitch {pitch} should clamp at {FLY_PITCH_LIMIT_RAD}"
        );
    }

    #[test]
    fn losing_window_focus_exits_fly_mode() {
        // cmd-tab away while flying must release the (locked, hidden) cursor —
        // otherwise the app comes back as a trap with no visible pointer.
        let (mut app, _, window) = fly_test_app(Vec3::new(0.0, 0.0, 3.0));
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyC);
        app.update();
        assert_eq!(*app.world().resource::<CameraMode>(), CameraMode::Fly);

        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear_just_pressed(KeyCode::KeyC);
        let entity = window;
        app.world_mut()
            .resource_mut::<Messages<WindowFocused>>()
            .write(WindowFocused {
                window: entity,
                focused: false,
            });
        app.update();
        assert_eq!(*app.world().resource::<CameraMode>(), CameraMode::Cad);
        let cursor = app.world().entity(window).get::<CursorOptions>().unwrap();
        assert_eq!(cursor.grab_mode, CursorGrabMode::None);
        assert!(cursor.visible);
    }

    #[test]
    fn gate_disables_scene_motion_over_ui_and_restores_off_ui() {
        // Drive the real `gate_camera_over_ui` system: while the pointer is over UI all
        // three `EditorCam` motions must be disabled (so a wheel notch over a panel can
        // only scroll the panel, never zoom the scene), and they restore when the pointer
        // leaves UI. This is the camera half of the scroll-vs-zoom mutual exclusion.
        let mut app = App::new();
        app.init_resource::<PointerOverUi>();
        app.init_resource::<CameraMode>();
        app.init_resource::<CoilDrag>();
        let camera = app
            .world_mut()
            .spawn((EditorCam::default(), ViewerCamera))
            .id();
        app.add_systems(Update, gate_camera_over_ui);

        app.world_mut().resource_mut::<PointerOverUi>().0 = true;
        app.update();
        let motion = app.world().entity(camera).get::<EditorCam>().unwrap();
        assert!(!motion.enabled_motion.pan);
        assert!(!motion.enabled_motion.orbit);
        assert!(!motion.enabled_motion.zoom);

        app.world_mut().resource_mut::<PointerOverUi>().0 = false;
        app.update();
        let motion = app.world().entity(camera).get::<EditorCam>().unwrap();
        assert!(motion.enabled_motion.pan);
        assert!(motion.enabled_motion.orbit);
        assert!(motion.enabled_motion.zoom);

        // Fly mode must keep the CAD controller off even with the pointer off-UI —
        // the fly systems own the transform while flying.
        *app.world_mut().resource_mut::<CameraMode>() = CameraMode::Fly;
        app.update();
        let motion = app.world().entity(camera).get::<EditorCam>().unwrap();
        assert!(!motion.enabled_motion.pan);
        assert!(!motion.enabled_motion.orbit);
        assert!(!motion.enabled_motion.zoom);
    }

    #[test]
    fn gate_disables_scene_motion_while_a_coil_drag_is_active() {
        // A live coil drag owns the pointer, so the gate must suspend all three CAD
        // motions even with the pointer off-UI in CAD mode — otherwise the drag would
        // also orbit the camera.
        let mut app = App::new();
        app.init_resource::<PointerOverUi>();
        app.init_resource::<CameraMode>();
        app.init_resource::<CoilDrag>();
        let camera = app
            .world_mut()
            .spawn((EditorCam::default(), ViewerCamera))
            .id();
        app.add_systems(Update, gate_camera_over_ui);

        // Off-UI, CAD mode, no drag: motions on.
        app.update();
        let motion = app.world().entity(camera).get::<EditorCam>().unwrap();
        assert!(motion.enabled_motion.pan);
        assert!(motion.enabled_motion.orbit);
        assert!(motion.enabled_motion.zoom);

        // A coil drag becomes active: all three suspended.
        *app.world_mut().resource_mut::<CoilDrag>() = CoilDrag::active_for_test();
        app.update();
        let motion = app.world().entity(camera).get::<EditorCam>().unwrap();
        assert!(!motion.enabled_motion.pan);
        assert!(!motion.enabled_motion.orbit);
        assert!(!motion.enabled_motion.zoom);
    }
}
