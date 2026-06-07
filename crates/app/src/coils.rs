//! Coil tube + as-built U-channel rendering.
//!
//! Ports the viewer's `rebuildCoils`/`applyView`/`applyColor`/`drawCallout`. Each
//! coil spawns two meshes under `MachineRoot` — a display tube and the as-built
//! U-channel frame — both with their own `ClipMaterial` handle so the cutaway
//! clips them and per-coil colour can be mutated in place. Tubes are always shown;
//! frames only in `ViewMode::AsBuilt`. Colour follows `ColorMode` (±pair grouping
//! by circular-mean φ, or red/amber/green clearance status). The worst-pair
//! callout is drawn each frame from `Clearance.cc_loc`.
//!
//! Lengths are in metres (the core/geom contract). Colours are sRGB hex, matching
//! the HTML palette byte-for-byte.

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;

use hbt_clearance_core::geom;
use hbt_clearance_core::{Coil, Status};

use crate::materials::{clip_material, ClipMaterial};
use crate::state::{
    hardware_contact_emissive, hardware_contact_red, AppParams, Clearance, CoilKind, CoilTag,
    Coils, CoilsChanged, ColorMode, HardwareContacts, MachineRoot, ViewMode,
};

/// Spawns the coil tubes + frames under `MachineRoot`, keeps their visibility and
/// colour in sync with `ViewMode`/`ColorMode`, and draws the worst-pair callout.
pub struct CoilsPlugin;

impl Plugin for CoilsPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            (
                rebuild_coils.run_if(needs_rebuild),
                apply_view.run_if(view_dirty),
                apply_color.run_if(color_dirty),
                draw_callout,
            ),
        );
    }
}

// --- Constants (ported from the HTML) --------------------------------------

/// Tube sweep radius (m) and radial-segment count — the HTML `TubeGeometry(...,
/// 0.006, 12, true)`.
const TUBE_RADIUS_M: f64 = 0.006;
const TUBE_RADIAL_SEGMENTS: usize = 12;

/// ±pair palette (HTML `PAL`), in assignment order.
const PAIR_PALETTE: [u32; 7] = [
    0xff5a5a, 0xffb020, 0x47d17a, 0x4aa9ff, 0xc06bff, 0xff8ad0, 0x66e0d0,
];

/// Neutral grey for frames in `Pair` mode (HTML `0x9aa6b6`).
const FRAME_GREY: u32 = 0x9aa6b6;

/// Two coils whose |circular-mean φ| differ by less than this (rad) share a
/// palette colour — the HTML's `< 0.04` ± pair tolerance.
const PAIR_PHI_TOL: f64 = 0.04;

/// Clearance-status colours (HTML `STATUSCOL`).
const STATUS_GREEN: u32 = 0x33d17a;
const STATUS_AMBER: u32 = 0xe8b13a;
const STATUS_RED: u32 = 0xef5b5b;

/// Callout end-marker radius (m), matching the HTML `SphereGeometry(0.008, …)`.
const CALLOUT_MARKER_RADIUS_M: f32 = 0.008;

// --- Run conditions ---------------------------------------------------------
//
// `rebuild_coils` spawns through `Commands`, so the new entities only exist after
// the schedule's command flush — i.e. the *next* frame. The apply passes
// therefore key off `Added<CoilTag>` (true the frame the spawns land) rather than
// the rebuild frame, so they always run against the real entities. This is also
// why the systems are unordered: rebuild and apply never need to run together.

/// Rebuild on the first frame the coils exist and whenever they change.
fn needs_rebuild(coils: Res<Coils>, mut changed: MessageReader<CoilsChanged>) -> bool {
    coils.is_added() || changed.read().count() > 0
}

/// `apply_view` runs when the view mode changes or freshly rebuilt coils appear.
fn view_dirty(mode: Res<ViewMode>, fresh: Query<(), Added<CoilTag>>) -> bool {
    mode.is_changed() || !fresh.is_empty()
}

/// `apply_color` runs when the colour mode changes, the clearance report changes
/// (so `Clearance` recolouring stays live), the hardware-contact report changes (so
/// the red contact override lands when the async job finishes), or freshly rebuilt
/// coils appear.
fn color_dirty(
    mode: Res<ColorMode>,
    clearance: Res<Clearance>,
    hardware: Res<HardwareContacts>,
    fresh: Query<(), Added<CoilTag>>,
) -> bool {
    mode.is_changed() || clearance.is_changed() || hardware.is_changed() || !fresh.is_empty()
}

// --- geom::Mesh → Bevy Mesh -------------------------------------------------

/// Build a renderable Bevy mesh from a core `geom::Mesh`: a triangle list with
/// the f32 positions, a `u32` index buffer, and computed smooth normals. Mirrors
/// the GLB-mesh contract `scene` consumes (same topology + attribute set).
pub(crate) fn to_bevy_mesh(src: geom::Mesh) -> Mesh {
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, src.positions)
    .with_inserted_indices(Indices::U32(src.indices))
    .with_computed_normals()
}

// --- rebuild ---------------------------------------------------------------

/// Despawn the existing coil entities and respawn a tube + frame per coil under
/// `MachineRoot`, each with its own `ClipMaterial` handle. The fresh entities are
/// picked up by the `Added<CoilTag>` run conditions next frame, which drives the
/// view + colour passes.
fn rebuild_coils(
    mut commands: Commands,
    coils: Res<Coils>,
    params: Res<AppParams>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ClipMaterial>>,
    existing: Query<Entity, With<CoilTag>>,
    root: Query<Entity, With<MachineRoot>>,
) {
    let Ok(root) = root.single() else {
        return;
    };
    for entity in &existing {
        commands.entity(entity).despawn();
    }

    for coil in coils.0.iter() {
        let tube = meshes.add(to_bevy_mesh(geom::tube(
            &coil.points,
            TUBE_RADIUS_M,
            TUBE_RADIAL_SEGMENTS,
        )));
        let frame = meshes.add(to_bevy_mesh(geom::u_channel_from_params(
            &coil.points,
            &params.0,
        )));

        // Each coil owns its tube + frame material so per-coil colour is mutable;
        // base colour is set by the first `apply_color` pass (post-rebuild).
        commands.spawn((
            Mesh3d(tube),
            MeshMaterial3d(materials.add(clip_material(coil_base_material()))),
            CoilTag {
                id: coil.id.clone(),
                kind: CoilKind::Tube,
            },
            Visibility::default(),
            ChildOf(root),
        ));
        commands.spawn((
            Mesh3d(frame),
            MeshMaterial3d(materials.add(clip_material(coil_base_material()))),
            CoilTag {
                id: coil.id.clone(),
                kind: CoilKind::Frame,
            },
            Visibility::default(),
            ChildOf(root),
        ));
    }
}

/// Base PBR look for a coil mesh (HTML metalness 0.45 / roughness 0.4); the
/// `base_color` is overwritten every `apply_color` pass.
fn coil_base_material() -> StandardMaterial {
    StandardMaterial {
        base_color: Color::WHITE,
        metallic: 0.45,
        perceptual_roughness: 0.4,
        ..default()
    }
}

// --- view -------------------------------------------------------------------

/// Tubes are always visible; frames only in `ViewMode::AsBuilt` (HTML `applyView`).
fn apply_view(mode: Res<ViewMode>, mut coils: Query<(&CoilTag, &mut Visibility)>) {
    let show_frames = matches!(*mode, ViewMode::AsBuilt);
    for (tag, mut visibility) in &mut coils {
        let visible = match tag.kind {
            CoilKind::Tube => true,
            CoilKind::Frame => show_frames,
        };
        *visibility = if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
}

// --- colour -----------------------------------------------------------------

/// Recolour every coil's tube + frame material in place (HTML `applyColor`):
/// `Pair` colours tubes by ±pair group and frames neutral grey; `Clearance`
/// colours both tube and frame by the coil's red/amber/green status. A coil
/// touching static hardware overrides both modes with the emissive alarm red
/// (see [`coil_contacts_hardware`]) — the glow is what distinguishes contact
/// from the non-emissive pair-palette red and clearance red.
fn apply_color(
    mode: Res<ColorMode>,
    coils: Res<Coils>,
    clearance: Res<Clearance>,
    hardware: Res<HardwareContacts>,
    mut materials: ResMut<Assets<ClipMaterial>>,
    tags: Query<(&CoilTag, &MeshMaterial3d<ClipMaterial>)>,
) {
    let pair = pair_palette(coils.0.iter());

    for (tag, handle) in &tags {
        let Some(material) = materials.get_mut(&handle.0) else {
            continue;
        };
        // Hardware contact is the top-priority signal, regardless of colour mode.
        let contacting = coil_contacts_hardware(&hardware, &tag.id);
        material.base.base_color = if contacting {
            hardware_contact_red()
        } else {
            srgb_hex(match *mode {
                ColorMode::Pair => match tag.kind {
                    CoilKind::Tube => pair_color(&pair, &tag.id),
                    CoilKind::Frame => FRAME_GREY,
                },
                ColorMode::Clearance => status_color(status_of(&clearance, &tag.id)),
            })
        };
        material.base.emissive = if contacting {
            hardware_contact_emissive()
        } else {
            LinearRgba::BLACK
        };
    }
}

/// Whether a coil id is flagged as touching static hardware in the latest report.
/// `None` (not computed yet, or reset while a recompute is pending) means no
/// override, so coils fall back to their colour-mode hue.
fn coil_contacts_hardware(hardware: &HardwareContacts, id: &str) -> bool {
    hardware
        .0
        .as_ref()
        .is_some_and(|contacts| contacts.iter().any(|c| c.overlapping() && c.coil == id))
}

/// The HTML `pairColors`: group coils by |circular-mean φ| (φ = atan2(y, x)),
/// merging two coils into one palette slot when their means differ by less than
/// [`PAIR_PHI_TOL`]. Pure over coil φ so it is unit-tested in isolation. Returns
/// `(id, palette_hex)` pairs assigned in sorted-id order, matching the reference.
fn pair_palette<'a>(coils: impl Iterator<Item = &'a Coil>) -> Vec<(String, u32)> {
    let mut keyed: Vec<(String, f64)> = coils
        .map(|c| (c.id.clone(), abs_circular_mean_phi(&c.points)))
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));

    let mut groups: Vec<f64> = Vec::new();
    keyed
        .into_iter()
        .map(|(id, phi)| {
            let slot = groups
                .iter()
                .position(|&g| (g - phi).abs() < PAIR_PHI_TOL)
                .unwrap_or_else(|| {
                    groups.push(phi);
                    groups.len() - 1
                });
            (id, PAIR_PALETTE[slot % PAIR_PALETTE.len()])
        })
        .collect()
}

/// |Circular mean of φ = atan2(y, x)| over a coil's points (HTML `aphi`): robust
/// to the ±π wrap and the φ = 0 crossing because it averages unit vectors.
fn abs_circular_mean_phi(points: &[[f64; 3]]) -> f64 {
    let (sx, sy) = points.iter().fold((0.0, 0.0), |(sx, sy), p| {
        let a = p[1].atan2(p[0]);
        (sx + a.cos(), sy + a.sin())
    });
    sy.atan2(sx).abs()
}

/// Look up a coil's ±pair colour, falling back to the first palette entry if the
/// id is absent (an empty coil set never reaches a spawned tag).
fn pair_color(palette: &[(String, u32)], id: &str) -> u32 {
    palette
        .iter()
        .find(|(coil_id, _)| coil_id == id)
        .map(|(_, hex)| *hex)
        .unwrap_or(PAIR_PALETTE[0])
}

/// The clearance `Status` for a coil id, defaulting to `Green` if absent.
fn status_of(clearance: &Clearance, id: &str) -> Status {
    clearance
        .0
        .per
        .iter()
        .find(|(coil_id, _)| coil_id == id)
        .map(|(_, pc)| pc.status)
        .unwrap_or(Status::Green)
}

/// Map a clearance `Status` to its HTML `STATUSCOL` hex.
fn status_color(status: Status) -> u32 {
    match status {
        Status::Green => STATUS_GREEN,
        Status::Amber => STATUS_AMBER,
        Status::Red => STATUS_RED,
    }
}

/// `Color` from a packed `0xRRGGBB` sRGB hex.
fn srgb_hex(hex: u32) -> Color {
    Color::srgb_u8(
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    )
}

// --- callout ----------------------------------------------------------------

/// Draw the worst-pair callout (HTML `drawCallout`): a white line between the two
/// nearest centerline points plus a small white sphere at each end. The HTML
/// callout lives under the Z-up→Y-up `MachineRoot`; gizmos render in world space,
/// so we apply that same −π/2 X rotation to put the line in the rendered frame.
fn draw_callout(clearance: Res<Clearance>, mut gizmos: Gizmos) {
    let Some([a, b]) = clearance.0.cc_loc else {
        return;
    };
    let rot = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    let a = rot * point_to_vec3(a);
    let b = rot * point_to_vec3(b);
    gizmos.line(a, b, Color::WHITE);
    gizmos.sphere(a, CALLOUT_MARKER_RADIUS_M, Color::WHITE);
    gizmos.sphere(b, CALLOUT_MARKER_RADIUS_M, Color::WHITE);
}

/// `[f64; 3]` metre point → `Vec3` (rendering is f32; sub-mm rounding is below any
/// visible scale).
fn point_to_vec3(p: [f64; 3]) -> Vec3 {
    Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A coil whose points all sit at one toroidal angle `phi` (unit ring), so its
    /// circular-mean φ is exactly `phi` — lets us drive the grouping deterministically.
    fn coil_at_phi(id: &str, phi: f64) -> Coil {
        let points = (0..8)
            .map(|_| [phi.cos(), phi.sin(), 0.0])
            .collect::<Vec<_>>();
        Coil {
            id: id.to_string(),
            points,
        }
    }

    #[test]
    fn abs_circular_mean_handles_pi_wrap() {
        // Points straddling +π/−π average to ±π, whose |.| is π (no 0-crossing blowup).
        let near_pi = std::f64::consts::PI - 0.01;
        let points = [
            [near_pi.cos(), near_pi.sin(), 0.0],
            [(-near_pi).cos(), (-near_pi).sin(), 0.0],
        ];
        assert!((abs_circular_mean_phi(&points) - std::f64::consts::PI).abs() < 1e-6);
    }

    #[test]
    fn pair_grouping_merges_near_means_and_splits_far_ones() {
        // Two coils at +φ and −φ share |mean| = φ → same colour (the ± pair). A third
        // coil far away gets the next palette slot. Mirror coils within tol also merge.
        let phi = 0.8;
        let coils = [
            coil_at_phi("a", phi),
            coil_at_phi("b", -phi), // |mean| == phi → pairs with "a"
            coil_at_phi("c", phi + PAIR_PHI_TOL / 2.0), // 0.82, |0.82-0.8|=0.02 < tol → "a" group
            coil_at_phi("d", 0.1),  // distinct group
        ];
        let palette = pair_palette(coils.iter());

        let color = |id: &str| pair_color(&palette, id);
        assert_eq!(color("a"), PAIR_PALETTE[0]);
        assert_eq!(color("b"), PAIR_PALETTE[0]);
        assert_eq!(color("c"), PAIR_PALETTE[0]);
        assert_eq!(color("d"), PAIR_PALETTE[1]);
        assert_ne!(color("a"), color("d"));
    }

    #[test]
    fn pair_grouping_assigns_in_sorted_id_order() {
        // Slots are assigned in sorted-id order regardless of input order, so the
        // first distinct group (by id) always takes palette slot 0.
        let coils = [coil_at_phi("z", 0.1), coil_at_phi("a", 1.5)];
        let palette = pair_palette(coils.iter());
        // "a" sorts first and is the first distinct mean → slot 0.
        assert_eq!(pair_color(&palette, "a"), PAIR_PALETTE[0]);
        assert_eq!(pair_color(&palette, "z"), PAIR_PALETTE[1]);
    }

    #[test]
    fn pair_palette_wraps_past_seven_groups() {
        // An 8th distinct group wraps to palette slot 0 (HTML `% PAL.length`).
        let coils: Vec<Coil> = (0..8)
            .map(|i| coil_at_phi(&format!("c{i}"), 0.2 * (i as f64 + 1.0)))
            .collect();
        let palette = pair_palette(coils.iter());
        assert_eq!(pair_color(&palette, "c0"), PAIR_PALETTE[0]);
        assert_eq!(pair_color(&palette, "c7"), PAIR_PALETTE[0]); // 8th group wraps
    }

    #[test]
    fn srgb_hex_unpacks_channels() {
        assert_eq!(srgb_hex(0xff5a5a), Color::srgb_u8(0xff, 0x5a, 0x5a));
        assert_eq!(srgb_hex(0x9aa6b6), Color::srgb_u8(0x9a, 0xa6, 0xb6));
    }

    #[test]
    fn coil_contacts_hardware_gates_the_red_override() {
        use hbt_clearance_core::HardwareContact;

        let contact = |coil: &str, touching: &[&str]| HardwareContact {
            coil: coil.to_string(),
            touching: touching.iter().map(|t| t.to_string()).collect(),
        };

        // Not computed yet (or reset while a recompute is pending) → no override.
        assert!(!coil_contacts_hardware(&HardwareContacts(None), "json1:c1"));

        let report = HardwareContacts(Some(vec![
            contact("json1:c1", &["Vacuum vessel"]),
            contact("json1:c2", &[]),
        ]));
        // Only an overlapping entry whose id matches reds the coil.
        assert!(coil_contacts_hardware(&report, "json1:c1"));
        // A present-but-clear coil is not overridden.
        assert!(!coil_contacts_hardware(&report, "json1:c2"));
        // An id absent from the report is not overridden.
        assert!(!coil_contacts_hardware(&report, "json9:missing"));
    }
}
