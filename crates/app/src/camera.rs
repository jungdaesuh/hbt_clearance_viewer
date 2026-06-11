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
//!
//! The camera still carries the child point light (the HTML `camLight`).

use bevy::camera::primitives::Aabb;
use bevy::input::mouse::MouseWheel;
use bevy::picking::pointer::PointerId;
use bevy::picking::PickingSystems;
use bevy::prelude::*;
use bevy_editor_cam::controller::motion::CurrentMotion;
use bevy_editor_cam::controller::projections::PerspectiveSettings;
use bevy_editor_cam::controller::zoom::ZoomLimits;
use bevy_editor_cam::input::{
    CameraPointerMap, DefaultInputPlugin, EditorCamInputMessage, MotionKind,
};
use bevy_editor_cam::prelude::*;

use crate::state::{CoilTag, GroupTag, MachineMeshes};
use crate::ui::PointerOverUi;

/// Installs the `bevy_editor_cam` controller (minus its default input), the
/// HTML-parity input system, and the reset/spin/focus command handlers.
pub struct CameraPlugin;

impl Plugin for CameraPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<AutoSpin>()
            .init_resource::<CameraFocus>()
            .init_resource::<CameraFit>()
            // `DefaultInputPlugin` normally provides these; we disable it (below) to
            // remap the buttons, so we register its message + pointer map ourselves.
            .init_resource::<CameraPointerMap>()
            .add_message::<EditorCamInputMessage>()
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
                (camera_key_input, apply_camera_commands, apply_spin).chain(),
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
/// [`update_camera_fit`] once the machine + coil meshes exist.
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

/// The real fitted bounding sphere of the loaded machine + coil geometry, in the render
/// frame. Recomputed by [`update_camera_fit`] from mesh AABBs once the GLB is ready;
/// consumed by Reset/Focus so framing tracks the actual design instead of a hardcoded
/// guess. Defaults to the pre-load fallback so startup framing is unchanged.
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
    commands
        .spawn((
            Camera3d::default(),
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
        ))
        .with_children(|parent| {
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
/// three motions are on. Only writes on a state change so it never churns. This is
/// the camera half of the scroll-vs-zoom mutual exclusion — `ui::scroll_panels`
/// scrolls the panel in exactly the state this disables zoom.
fn gate_camera_over_ui(
    over_ui: Res<PointerOverUi>,
    mut cameras: Query<&mut EditorCam, With<ViewerCamera>>,
) {
    let Ok(mut editor_cam) = cameras.single_mut() else {
        return;
    };
    let enabled = !over_ui.0;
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
    mut controller: MessageWriter<EditorCamInputMessage>,
    mut mouse_wheel: MessageReader<MouseWheel>,
    mouse_input: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    cameras: Query<(Entity, &EditorCam), With<ViewerCamera>>,
) {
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
/// keyboard and the UI buttons share one handler.
fn camera_key_input(keys: Res<ButtonInput<KeyCode>>, mut commands: MessageWriter<CameraCommand>) {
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
    focus: Res<CameraFocus>,
    time: Res<Time>,
    mut cameras: Query<(&mut Transform, &EditorCam), With<ViewerCamera>>,
) {
    if !spin.0 {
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

/// World-space-bounds query over the machine + coil meshes, aliased to satisfy clippy's
/// `type_complexity` lint (the codebase convention for multi-filter queries).
type FitBounds<'w, 's> =
    Query<'w, 's, (&'static Aabb, &'static GlobalTransform), Or<(With<GroupTag>, With<CoilTag>)>>;

/// Recompute [`CameraFit`] from the real machine + coil mesh bounds, and reframe the
/// camera **once** when the geometry first becomes available (the HTML `fitCamera` on
/// load). Runs in `Last` so the mesh `Aabb`s / `GlobalTransform`s are current. Cheap:
/// only recomputes while still un-fitted or when the geometry actually changes (machine
/// load, coil rebuild), and the `framed` latch keeps the reframe a one-shot — toggling a
/// design's visibility never yanks the view (a deliberate Reset re-fits to the new set).
fn update_camera_fit(
    machine: Res<MachineMeshes>,
    coils_added: Query<(), Added<CoilTag>>,
    bounds: FitBounds,
    mut fit: ResMut<CameraFit>,
    mut camera_cmd: MessageWriter<CameraCommand>,
    mut framed: Local<bool>,
) {
    // Nothing to fit to until the machine geometry has loaded.
    if !machine.ready() {
        return;
    }
    if *framed && !machine.is_changed() && coils_added.is_empty() {
        return;
    }
    let Some((center, radius)) = fitted_sphere(bounds.iter()) else {
        // Bounds not ready this frame (no AABBs yet) — retry next frame; keep `framed`
        // false so the one-shot reframe still fires once real bounds exist.
        return;
    };
    fit.center = center;
    fit.radius = radius;
    if !*framed {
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
    fn gate_disables_scene_motion_over_ui_and_restores_off_ui() {
        // Drive the real `gate_camera_over_ui` system: while the pointer is over UI all
        // three `EditorCam` motions must be disabled (so a wheel notch over a panel can
        // only scroll the panel, never zoom the scene), and they restore when the pointer
        // leaves UI. This is the camera half of the scroll-vs-zoom mutual exclusion.
        let mut app = App::new();
        app.init_resource::<PointerOverUi>();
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
    }
}
