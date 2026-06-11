//! Orientation aids + cutaway-plane indicator (gizmo-based, WebGL2-safe).
//!
//! Phase-4 spatial-readability cues, all drawn as immediate-mode [`Gizmos`] so they
//! cost nothing when off and need no extra `Camera3d`/render target (WebGL2-safe, no
//! viewport triad):
//!
//! - a **toroidal-angle ring** at the machine major radius (`AppParams::winding_r0`)
//!   in the equatorial plane, with a tick every 30° and longer cardinal ticks, so a
//!   viewer can read "where around the torus am I?";
//! - a **corner axes** indicator at the camera's orbit pivot ([`CameraFocus`]) via
//!   `gizmos.axes` (the cheap, robust option the plan prefers over a second camera);
//! - a live **cut-plane outline** — a disk outline + faint translucent quad at the
//!   active [`CutawayState`] plane, mirroring `cutaway::clip_plane`'s math (read, not
//!   imported, since that fn is private) so it tracks the slider.
//!
//! The ring + axes are gated by [`OrientationAids`] (default ON, toggled from the
//! legend checkbox in `ui.rs`); the cut-plane outline always follows the cutaway.
//!
//! All aids draw into [`AidGizmos`], a second [`GizmoConfigGroup`] given a negative
//! `depth_bias` at startup so they read THROUGH the translucent vessel instead of
//! z-fighting behind it. The default gizmo group (callout, nearest-coil region, etc.)
//! gets a legibility line-width bump in the same startup pass.

use bevy::prelude::*;

use crate::camera::CameraFocus;
use crate::state::{AppParams, CutawayMode, CutawayState};

/// Installs the orientation aids, the cut-plane indicator, and the one-shot gizmo
/// config (line width + the aid group's depth bias).
pub struct OrientPlugin;

impl Plugin for OrientPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<OrientationAids>()
            .init_gizmo_group::<AidGizmos>()
            .add_systems(Startup, configure_gizmos)
            .add_systems(
                Update,
                (draw_toroidal_ring, draw_focus_axes, draw_cut_plane),
            );
    }
}

/// Whether the orientation aids (toroidal ring + focus axes) are drawn. Default ON;
/// flipped by the legend "Orientation aids" checkbox. The cut-plane indicator is NOT
/// gated by this — it follows the cutaway control directly.
#[derive(Resource, Debug, Clone, Copy)]
pub struct OrientationAids(pub bool);

impl Default for OrientationAids {
    fn default() -> Self {
        Self(true)
    }
}

/// A second gizmo config group for the orientation aids + the in-scene callouts, so
/// they can carry a negative `depth_bias` and render in front of the translucent
/// vessel. Empty marker type — the config lives in the [`GizmoConfigStore`]. `pub`
/// so the in-scene callouts (`coils::draw_callout`, `scene::draw_nearest_coil_regions`)
/// can draw into the SAME read-through layer (SSOT for "reads through the vessel").
#[derive(Default, Reflect, GizmoConfigGroup)]
pub struct AidGizmos;

/// Default gizmo line width in Bevy 0.18.1 is `2.0` px (verified in
/// `bevy_gizmos-0.18.1/src/config.rs::GizmoLineConfig::default`; the plan's "1 px"
/// was wrong). Bumped to `2.5` so lines stay legible against the busy machine.
const GIZMO_LINE_WIDTH: f32 = 2.5;
/// Negative depth bias pulls the aid gizmos toward the camera so they draw in front
/// of the translucent vessel (range -1..=1; -1 = always in front). A small negative
/// value reads through the glass without yanking far gizmos unnaturally forward.
const AID_DEPTH_BIAS: f32 = -0.2;

/// One-shot startup config: widen every gizmo line for legibility, and give the aid
/// group a negative depth bias so its lines read through the translucent vessel.
fn configure_gizmos(mut store: ResMut<GizmoConfigStore>) {
    let (default_config, _) = store.config_mut::<DefaultGizmoConfigGroup>();
    default_config.line.width = GIZMO_LINE_WIDTH;

    let (aid_config, _) = store.config_mut::<AidGizmos>();
    aid_config.line.width = GIZMO_LINE_WIDTH;
    aid_config.depth_bias = AID_DEPTH_BIAS;
}

/// Faint white the aids share (ring, ticks); low alpha so they sit behind the data.
fn aid_color() -> Color {
    Color::srgba(1.0, 1.0, 1.0, 0.22)
}

/// Brighter tick at the cardinal angles (0/90/180/270°) for a coarse orientation read.
fn cardinal_color() -> Color {
    Color::srgba(1.0, 1.0, 1.0, 0.5)
}

/// Number of toroidal-angle ticks: one every 30° around the ring.
const RING_TICKS: usize = 12;
/// Tick degree step (360 / [`RING_TICKS`]).
const RING_TICK_DEG: f32 = 360.0 / RING_TICKS as f32;
/// Regular tick length as a fraction of the major radius (cardinal ticks are 2×).
const RING_TICK_FRAC: f32 = 0.06;
/// Ring circle segment count — smooth enough for a ~1 m radius.
const RING_RESOLUTION: u32 = 96;

/// Draw the toroidal-angle ring + ticks at the machine major radius in the render
/// frame's equatorial plane (XZ, normal +Y). Ticks every 30° radiate inward; the
/// four cardinal ticks are longer + brighter so the toroidal angle reads at a glance.
/// Gated by [`OrientationAids`]. (No 3D degree text: that needs billboarded entities,
/// out of scope for a gizmo-only, WebGL2-safe aid — the cardinal ticks give the read.)
fn draw_toroidal_ring(
    aids: Res<OrientationAids>,
    params: Res<AppParams>,
    mut gizmos: Gizmos<AidGizmos>,
) {
    if !aids.0 {
        return;
    }
    let r = params.0.winding_r0 as f32;
    // The ring lies in the XZ plane (equatorial): default circle normal is local +Z,
    // so rotate local Z → world +Y to lay it flat.
    let flat = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    gizmos
        .circle(Isometry3d::new(Vec3::ZERO, flat), r, aid_color())
        .resolution(RING_RESOLUTION);

    for tick in 0..RING_TICKS {
        let angle = (tick as f32 * RING_TICK_DEG).to_radians();
        // Place the tick where a coil at physical toroidal angle φ actually renders.
        // The Z-up→Y-up root rotation (−π/2 about X) maps physical (x, y, z) → render
        // (x, z, −y), so an equatorial point (cosφ, sinφ, 0) lands at (cosφ, 0, −sinφ).
        let dir = Vec3::new(angle.cos(), 0.0, -angle.sin());
        let cardinal = tick % (RING_TICKS / 4) == 0;
        let (len_frac, color) = if cardinal {
            (RING_TICK_FRAC * 2.0, cardinal_color())
        } else {
            (RING_TICK_FRAC, aid_color())
        };
        let outer = dir * r;
        let inner = dir * (r * (1.0 - len_frac));
        gizmos.line(outer, inner, color);
    }
}

/// Draw a small axes triad at the camera's orbit pivot ([`CameraFocus`]) so the
/// X/Y/Z directions are always on screen. `gizmos.axes` colours them R/G/B. Gated by
/// [`OrientationAids`]. Length is a small fraction of the major radius so the triad
/// stays a reference marker, not scene clutter.
fn draw_focus_axes(
    aids: Res<OrientationAids>,
    focus: Res<CameraFocus>,
    params: Res<AppParams>,
    mut gizmos: Gizmos<AidGizmos>,
) {
    if !aids.0 {
        return;
    }
    let len = params.0.winding_r0 as f32 * AXES_FRAC;
    gizmos.axes(Transform::from_translation(focus.0), len);
}

/// Axes triad length as a fraction of the major radius.
const AXES_FRAC: f32 = 0.25;

/// Radius of the cut-plane indicator disk, as a multiple of the major radius — large
/// enough to bound the machine so the whole section plane is shown.
const CUT_PLANE_RADIUS_FRAC: f32 = 1.4;
/// Faint fill colour for the cut-plane disk (the outline reuses [`cardinal_color`]).
fn cut_plane_fill() -> Color {
    Color::srgba(0.36, 0.61, 1.0, 0.10)
}

/// Draw the active cutaway plane: a disk outline + a faint translucent radial fan at
/// the plane, so the slider's effect is visible. Mirrors `cutaway::clip_plane`'s math
/// (that fn is private to `cutaway.rs`; the math is small and read-not-imported):
/// - `Off`: nothing.
/// - `Equatorial`: horizontal plane at `y = (position-0.5)*0.8`, normal +Y.
/// - `Toroidal`: vertical plane through the origin, normal `(cos a, 0, sin a)`,
///   `a = position·2π`.
///
/// Drawn in [`AidGizmos`] so it reads through the vessel.
fn draw_cut_plane(state: Res<CutawayState>, params: Res<AppParams>, mut gizmos: Gizmos<AidGizmos>) {
    let radius = params.0.winding_r0 as f32 * CUT_PLANE_RADIUS_FRAC;
    let Some((center, normal)) = cut_plane_pose(&state) else {
        return;
    };
    // Orient a unit +Z disk onto the plane: rotate local +Z → the plane normal.
    let rotation = Quat::from_rotation_arc(Vec3::Z, normal);
    let iso = Isometry3d::new(center, rotation);
    gizmos
        .circle(iso, radius, cardinal_color())
        .resolution(RING_RESOLUTION);
    draw_plane_fill(&mut gizmos, center, rotation, radius);
}

/// The cut-plane `(center, normal)` in the render frame for the current state, or
/// `None` when the cutaway is `Off`. Mirrors `cutaway::clip_plane` (kept in lockstep
/// with [`EQUATORIAL_SPAN_M`]).
fn cut_plane_pose(state: &CutawayState) -> Option<(Vec3, Vec3)> {
    match state.mode {
        CutawayMode::Off => None,
        CutawayMode::Equatorial => {
            let y = (state.position - 0.5) * EQUATORIAL_SPAN_M;
            Some((Vec3::new(0.0, y, 0.0), Vec3::Y))
        }
        CutawayMode::Toroidal => {
            let a = state.position * std::f32::consts::TAU;
            Some((Vec3::ZERO, Vec3::new(a.cos(), 0.0, a.sin())))
        }
    }
}

/// Equatorial-cut height span — must match `cutaway::EQUATORIAL_SPAN_M` (private), so
/// the indicator height tracks the actual clip plane. Pinned by a test below.
const EQUATORIAL_SPAN_M: f32 = 0.8;

/// Number of radial spokes in the translucent plane fan.
const PLANE_FILL_SPOKES: usize = 24;

/// A faint translucent fill for the cut plane: a fan of radial spokes from the centre
/// to the disk edge (gizmos draw lines, not filled polys, so a low-alpha radial fan
/// is the cheap stand-in for a quad — reads as a ghosted plane).
fn draw_plane_fill(gizmos: &mut Gizmos<AidGizmos>, center: Vec3, rotation: Quat, radius: f32) {
    let color = cut_plane_fill();
    for spoke in 0..PLANE_FILL_SPOKES {
        let angle = (spoke as f32 / PLANE_FILL_SPOKES as f32) * std::f32::consts::TAU;
        // Spokes live in the disk's local XY plane, then rotate onto the world plane.
        let local = Vec3::new(angle.cos(), angle.sin(), 0.0) * radius;
        gizmos.line(center, center + rotation * local, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_plane_pose_off_is_none() {
        assert!(cut_plane_pose(&CutawayState {
            mode: CutawayMode::Off,
            position: 0.5,
        })
        .is_none());
    }

    #[test]
    fn equatorial_plane_height_matches_clip_math() {
        // Mid-slider sits the plane at the machine centre (y = 0); the math must
        // match `cutaway::clip_plane`'s `(position-0.5)*0.8`, normal +Y.
        let (center, normal) = cut_plane_pose(&CutawayState {
            mode: CutawayMode::Equatorial,
            position: 0.5,
        })
        .expect("equatorial plane");
        assert!(center.y.abs() < 1e-6);
        assert_eq!(normal, Vec3::Y);

        let (high, _) = cut_plane_pose(&CutawayState {
            mode: CutawayMode::Equatorial,
            position: 0.75,
        })
        .expect("equatorial plane");
        assert!((high.y - 0.2).abs() < 1e-6, "y = (0.75-0.5)*0.8 = 0.2");
    }

    #[test]
    fn toroidal_plane_normal_rotates_with_position() {
        // a = position*2π: at 0 the normal is +X (through origin); a quarter turn → +Z.
        let (center, n0) = cut_plane_pose(&CutawayState {
            mode: CutawayMode::Toroidal,
            position: 0.0,
        })
        .expect("toroidal plane");
        assert_eq!(center, Vec3::ZERO);
        assert!((n0.x - 1.0).abs() < 1e-6 && n0.z.abs() < 1e-6);

        let (_, n_quarter) = cut_plane_pose(&CutawayState {
            mode: CutawayMode::Toroidal,
            position: 0.25,
        })
        .expect("toroidal plane");
        assert!(n_quarter.x.abs() < 1e-6 && (n_quarter.z - 1.0).abs() < 1e-6);
    }

    #[test]
    fn ring_has_four_cardinal_ticks() {
        // One tick every 30° (12 total), with the 4 cardinals (every 90°) flagged for
        // the brighter/longer treatment. Pins the tick spacing the ring relies on.
        let cardinals = (0..RING_TICKS)
            .filter(|tick| tick % (RING_TICKS / 4) == 0)
            .count();
        assert_eq!(cardinals, 4);
        assert!((RING_TICK_DEG - 30.0).abs() < 1e-6);
    }
}
