//! Orbit camera, ported from the HTML viewer's az/el/r orbit math.
//!
//! Position = target + r·(cos(el)cos(az), sin(el), cos(el)sin(az)); look_at(target, Y).
//! LMB-drag orbits, RMB/Shift-drag pans the target along camera right/up, the wheel
//! zooms, `Space` toggles auto-spin, and `R` resets to the fitted framing. The
//! camera carries a child point light (the HTML's `camLight`). Fit-to-bounds uses a
//! sensible default sphere until Wave 3 wires real mesh AABBs; the machine is a
//! torus of major radius ~0.976 m spanning ~±1.2 m in X/Y and ±0.3 m in Z.

use bevy::input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll};
use bevy::prelude::*;

/// Installs the orbit camera + its input/spin/reset systems.
pub struct CameraPlugin;

impl Plugin for CameraPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Orbit>()
            .add_systems(Startup, setup_camera)
            .add_systems(
                Update,
                (handle_orbit_input, apply_spin, handle_reset, apply_orbit).chain(),
            );
    }
}

/// Vertical FOV in radians (HTML perspective camera is 45°).
const FOV_RADIANS: f32 = std::f32::consts::FRAC_PI_4;
/// Drag sensitivity: degrees of az/el per pixel (HTML `*0.4`).
const DRAG_DEG_PER_PX: f32 = 0.4;
/// Pan gain factor (HTML `k = r * 0.0016`).
const PAN_GAIN: f32 = 0.0016;
/// Wheel zoom step (HTML `r *= 1 ± 0.08`).
const ZOOM_STEP: f32 = 0.08;
/// Auto-spin azimuth increment per frame, degrees (HTML `az += 0.18`).
const SPIN_DEG_PER_FRAME: f32 = 0.18;
/// Reset / fit framing constants (HTML `az=35, el=24, r = fitR*2.2`).
const RESET_AZ_DEG: f32 = 35.0;
const RESET_EL_DEG: f32 = 24.0;
const FIT_RADIUS_MULT: f32 = 2.2;

/// Orbit state in the Y-up render frame. `radius`/`target` are metres, angles in
/// degrees. `fit_radius` is the fitted bounding-sphere radius the zoom clamps to.
#[derive(Resource, Debug, Clone, Copy)]
pub struct Orbit {
    pub az_deg: f32,
    pub el_deg: f32,
    pub radius: f32,
    pub target: Vec3,
    /// Fitted bounding-sphere radius; zoom clamps to `[fit*0.15, fit*6]`.
    pub fit_radius: f32,
    /// Whether auto-spin is active.
    pub spin: bool,
}

impl Default for Orbit {
    /// Default framing for the HBT machine before real AABBs are available: a
    /// bounding sphere of radius ~1.25 m centred at the origin (the Z-up→Y-up root
    /// puts the torus centre at the world origin), fitted like the HTML `fitCamera`.
    fn default() -> Self {
        let fit_radius = 1.25;
        Self {
            az_deg: RESET_AZ_DEG,
            el_deg: RESET_EL_DEG,
            radius: fit_radius * FIT_RADIUS_MULT,
            target: Vec3::ZERO,
            fit_radius,
            spin: false,
        }
    }
}

/// Marker for the viewer's orbit camera entity.
#[derive(Component, Debug, Clone, Copy)]
pub struct OrbitCamera;

/// Spawn the perspective camera + its child point light (`camLight`).
fn setup_camera(mut commands: Commands, orbit: Res<Orbit>) {
    commands
        .spawn((
            Camera3d::default(),
            Projection::Perspective(PerspectiveProjection {
                fov: FOV_RADIANS,
                near: 0.01,
                far: 200.0,
                ..default()
            }),
            orbit_transform(&orbit),
            OrbitCamera,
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

/// Compute the camera transform from the orbit state (HTML `applyOrbit`).
fn orbit_transform(orbit: &Orbit) -> Transform {
    let az = orbit.az_deg.to_radians();
    let el = orbit.el_deg.to_radians();
    let pos =
        orbit.target + orbit.radius * Vec3::new(el.cos() * az.cos(), el.sin(), el.cos() * az.sin());
    Transform::from_translation(pos).looking_at(orbit.target, Vec3::Y)
}

/// LMB-drag orbit, RMB/Shift-drag pan, wheel zoom — mirrors the HTML pointer math.
/// Any manual interaction cancels auto-spin (HTML sets `spin=false` on input).
fn handle_orbit_input(
    mut orbit: ResMut<Orbit>,
    buttons: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    camera: Query<&Transform, With<OrbitCamera>>,
) {
    let d = motion.delta;
    let panning =
        buttons.pressed(MouseButton::Right) || (buttons.pressed(MouseButton::Left) && shift(&keys));
    let orbiting = buttons.pressed(MouseButton::Left) && !shift(&keys);

    if orbiting && d != Vec2::ZERO {
        orbit.az_deg += d.x * DRAG_DEG_PER_PX;
        orbit.el_deg = (orbit.el_deg + d.y * DRAG_DEG_PER_PX).clamp(-89.0, 89.0);
        orbit.spin = false;
    } else if panning && d != Vec2::ZERO {
        // Pan the target along the camera's right/up axes (HTML uses world dir +
        // camera.up). Bevy's view looks down -Z, so right = X-axis, up = Y-axis.
        if let Ok(cam) = camera.single() {
            let right = cam.rotation * Vec3::X;
            let up = cam.rotation * Vec3::Y;
            let k = orbit.radius * PAN_GAIN;
            orbit.target += right * (-d.x * k) + up * (d.y * k);
            orbit.spin = false;
        }
    }

    if scroll.delta.y != 0.0 {
        let factor = 1.0 + scroll.delta.y.signum() * ZOOM_STEP;
        orbit.radius =
            (orbit.radius * factor).clamp(orbit.fit_radius * 0.15, orbit.fit_radius * 6.0);
        orbit.spin = false;
    }
}

/// Auto-spin: advance the azimuth each frame while active (HTML `Space`/`b-spin`).
fn apply_spin(mut orbit: ResMut<Orbit>, keys: Res<ButtonInput<KeyCode>>) {
    if keys.just_pressed(KeyCode::Space) {
        orbit.spin = !orbit.spin;
    }
    if orbit.spin {
        orbit.az_deg += SPIN_DEG_PER_FRAME;
    }
}

/// Reset to the fitted framing on `R` (HTML `b-reset`).
fn handle_reset(mut orbit: ResMut<Orbit>, keys: Res<ButtonInput<KeyCode>>) {
    if keys.just_pressed(KeyCode::KeyR) {
        orbit.az_deg = RESET_AZ_DEG;
        orbit.el_deg = RESET_EL_DEG;
        orbit.radius = orbit.fit_radius * FIT_RADIUS_MULT;
        orbit.target = Vec3::ZERO;
        orbit.spin = false;
    }
}

/// Write the orbit state into the camera transform every frame.
fn apply_orbit(orbit: Res<Orbit>, mut camera: Query<&mut Transform, With<OrbitCamera>>) {
    if let Ok(mut transform) = camera.single_mut() {
        *transform = orbit_transform(&orbit);
    }
}

/// Either Shift key held (HTML `e.shiftKey`).
fn shift(keys: &ButtonInput<KeyCode>) -> bool {
    keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight)
}
