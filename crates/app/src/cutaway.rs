//! Cutaway clip plane (off / toroidal / equatorial).
//!
//! Writes the [`CutawayState`] (mode + slider position) into the clip plane of
//! every [`ClipMaterial`] asset — machine structures and (Wave-3) coils alike,
//! since both render with `ClipMaterial`, so this clips them all automatically.
//! The plane math is a port of the HTML `updateClip`; the planes are in the
//! WORLD/display frame (post the `MachineRoot` −π/2 X rotation), which is exactly
//! what the shader's `world_position` carries. The discard itself lives in
//! `assets/shaders/clip.wgsl`.

use bevy::prelude::*;

use crate::materials::ClipMaterial;
use crate::state::{CutawayMode, CutawayState};

/// Installs the system that mirrors `CutawayState` into every `ClipMaterial`.
pub struct CutawayPlugin;

impl Plugin for CutawayPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, sync_clip_planes);
    }
}

/// Equatorial-cut height span (HTML `updateClip`: constant = (position-0.5)*0.8),
/// i.e. the slider sweeps the horizontal cut over ±0.4 m about the machine centre.
const EQUATORIAL_SPAN_M: f32 = 0.8;

/// Stamp the current clip plane into every `ClipMaterial` asset. Runs when the
/// `CutawayState` changes OR when new `ClipMaterial`s are created — machine
/// materials are added only after the GLB finishes loading, and coil materials
/// are recreated on every CSV reload, so a change-only gate would leave those
/// late/rebuilt meshes uncut while a cutaway is active. Idempotent and cheap (a
/// few dozen assets). Only `Added` is watched: the `iter_mut` re-stamp emits
/// `Modified` events, so reacting to those too would self-trigger every frame.
fn sync_clip_planes(
    state: Res<CutawayState>,
    mut new_materials: MessageReader<AssetEvent<ClipMaterial>>,
    mut mats: ResMut<Assets<ClipMaterial>>,
) {
    let material_added = new_materials
        .read()
        .any(|e| matches!(e, AssetEvent::Added { .. }));
    if !state.is_changed() && !material_added {
        return;
    }
    let (plane, enabled) = clip_plane(&state);
    for (_, mat) in mats.iter_mut() {
        mat.extension.clip.plane = plane;
        mat.extension.clip.params = Vec4::new(enabled, 0.0, 0.0, 0.0);
    }
}

/// The HTML `updateClip` plane math, returning `(plane, enabled)` where `plane`
/// packs `xyz` = world-space normal and `w` = plane constant (plane is
/// `dot(p, normal) + w = 0`); a fragment is culled on the negative side, matching
/// three.js `clippingPlanes` (clip where signed distance < 0).
///
/// - `Off`: disabled (`enabled = 0`); the plane value is unused.
/// - `Equatorial` (top-down horizontal cut): normal `(0, -1, 0)`, constant
///   `(position - 0.5) * 0.8`.
/// - `Toroidal` (rotating poloidal cut): with `a = position·2π`, normal
///   `(cos a, 0, sin a)`, constant `0`.
fn clip_plane(state: &CutawayState) -> (Vec4, f32) {
    match state.mode {
        CutawayMode::Off => (Vec4::ZERO, 0.0),
        CutawayMode::Equatorial => {
            let constant = (state.position - 0.5) * EQUATORIAL_SPAN_M;
            (Vec4::new(0.0, -1.0, 0.0, constant), 1.0)
        }
        CutawayMode::Toroidal => {
            let a = state.position * std::f32::consts::TAU;
            (Vec4::new(a.cos(), 0.0, a.sin(), 0.0), 1.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(mode: CutawayMode, position: f32) -> (Vec4, f32) {
        clip_plane(&CutawayState { mode, position })
    }

    #[test]
    fn off_is_disabled() {
        let (_, enabled) = at(CutawayMode::Off, 0.5);
        assert_eq!(enabled, 0.0);
    }

    #[test]
    fn equatorial_matches_html_math() {
        // constant = (position - 0.5) * 0.8, normal = (0, -1, 0), enabled.
        let (plane, enabled) = at(CutawayMode::Equatorial, 0.75);
        assert_eq!(enabled, 1.0);
        assert_eq!(plane.truncate(), Vec3::new(0.0, -1.0, 0.0));
        assert!((plane.w - 0.2).abs() < 1e-6, "constant = {}", plane.w);
        // Mid-slider sits the cut at the machine centre (constant 0).
        let (mid, _) = at(CutawayMode::Equatorial, 0.5);
        assert!(mid.w.abs() < 1e-6);
    }

    #[test]
    fn toroidal_normal_rotates_with_position() {
        // a = position*2π; at position 0 the normal is +X, constant 0.
        let (p0, enabled) = at(CutawayMode::Toroidal, 0.0);
        assert_eq!(enabled, 1.0);
        assert!((p0.x - 1.0).abs() < 1e-6 && p0.z.abs() < 1e-6);
        assert_eq!(p0.w, 0.0);
        // Quarter turn → normal +Z.
        let (p_quarter, _) = at(CutawayMode::Toroidal, 0.25);
        assert!(p_quarter.x.abs() < 1e-6 && (p_quarter.z - 1.0).abs() < 1e-6);
    }
}
