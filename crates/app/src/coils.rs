//! Coil tube + as-built winding-pack rendering.
//!
//! Ports the viewer's `rebuildCoils`/`applyView`/`applyColor`/`drawCallout`. Each
//! coil spawns two meshes under `MachineRoot` — a display tube and the as-built
//! winding pack — both with their own `ClipMaterial` handle so the
//! cutaway clips them and per-coil colour can be mutated in place. Tubes are always
//! shown; packs only in `ViewMode::AsBuilt`. Colour follows `ColorMode` (±pair
//! grouping by circular-mean φ, or red/amber/green clearance status). The
//! pair callout is drawn each frame from a focused pair, the closest failing
//! banana↔umbilic pair, or the clearance report's `cc_loc`.
//!
//! Lengths are in metres (the core/geom contract). Colours are sRGB hex, matching
//! the HTML palette byte-for-byte.

use bevy::asset::RenderAssetUsages;
use bevy::ecs::system::SystemParam;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;

use hbt_clearance_core::geom;
use hbt_clearance_core::{
    coil_frames, parting_rings, Coil, CoilFamily, CoilPairSeverity, CoilSet, SectionShape, Status,
    MEASURED,
};

use crate::coil_pairs::{CoilPairKey, CoilPairRow, CoilPairView, FocusedCoilPair, HoveredCoilPair};
use crate::materials::{clip_material, ClipMaterial};
use crate::orient::AidGizmos;
use crate::palette::Severity;
use crate::scene::gap_ramp_color;
use crate::state::{
    coil_id_for_solid, hit_coil_ids, AppParams, Clearance, CoilKind, CoilSolidTag, CoilTag, Coils,
    CoilsChanged, ColorMode, DimNonOverlapping, HardwareContacts, MachineRoot, ViewMode,
    ViolationFilter,
};

/// Spawns the coil tubes + frames under `MachineRoot`, keeps their visibility and
/// colour in sync with `ViewMode`/`ColorMode`, and draws the active pair callout.
pub struct CoilsPlugin;

impl Plugin for CoilsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PartingSeams>();
        app.add_systems(
            Update,
            (
                rebuild_coils.run_if(needs_rebuild),
                apply_view.run_if(view_dirty),
                apply_color.run_if(color_dirty),
                apply_solid_color.run_if(solid_color_dirty),
                draw_callout,
                rebuild_parting_seams.run_if(parting_seams_dirty),
                draw_parting_lines,
            ),
        );
    }
}

// --- Constants (ported from the HTML) --------------------------------------

/// Tube sweep radius (m) and radial-segment count. The HTML used 12 segments
/// (`TubeGeometry(..., 0.006, 12, true)`); bumped to 16 here for a rounder
/// silhouette at close zoom. App-render-only — the core clearance/geometry
/// goldens are computed from the centerlines, not this display tube, so the
/// segment count never moves them.
const TUBE_RADIUS_M: f64 = 0.006;
const TUBE_RADIAL_SEGMENTS: usize = 16;

/// ±pair palette (HTML `PAL`), in assignment order.
const PAIR_PALETTE: [u32; 7] = [
    0xff5a5a, 0xffb020, 0x47d17a, 0x4aa9ff, 0xc06bff, 0xff8ad0, 0x66e0d0,
];

/// Two coils whose |circular-mean φ| differ by less than this (rad) share a
/// palette colour — the HTML's `< 0.04` ± pair tolerance.
const PAIR_PHI_TOL: f64 = 0.04;

/// Callout end-marker radius (m), matching the HTML `SphereGeometry(0.008, …)`.
const CALLOUT_MARKER_RADIUS_M: f32 = 0.008;

/// Focus-pair banana endpoint colour, matching the UI accent family.
const ACCENT_BLUE: Color = Color::srgb_u8(0x5b, 0x9d, 0xff);
const BRIDGE_WIDTH_OFFSET_M: f32 = 0.0025;
const FAMILY_GLYPH_CAP_HALF_M: f32 = 0.011;
const OVERLAP_BEACON_RADIUS_M: f32 = 0.035;
const OVERLAP_BEACON_LIFT_M: f32 = 0.050;

/// Vivid red for the per-hit cross-family beacons, deliberately brighter and more
/// saturated than the muted Okabe-Ito vermillion `Severity::Hit` tint. The recolour
/// alone washes out against the orange-heavy machine scene (REMC, the warm pair
/// palette), so the beacon needs a colour that pops rather than blends.
const HIT_MARKER_COLOR: Color = Color::srgb(1.0, 0.16, 0.10);
/// Camera-facing ring radius (m) of a cross-family hit beacon.
const HIT_MARKER_RADIUS_M: f32 = 0.045;
/// Ring tessellation of a hit beacon — enough segments to read as a circle, not a
/// polygon, at typical zoom.
const HIT_MARKER_RING_SEGMENTS: usize = 28;
/// How far (m) a hit beacon floats off the contact toward the camera, so it reads
/// through the translucent vessel instead of z-fighting the coil surfaces it marks.
const HIT_MARKER_LIFT_M: f32 = 0.045;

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

/// `apply_view` runs when the view mode changes, freshly rebuilt coils appear, or
/// hit-isolation could change which coils are shown (the isolate toggle flips or a
/// new contact report lands).
fn view_dirty(
    mode: Res<ViewMode>,
    filter: Res<ViolationFilter>,
    hardware: Res<HardwareContacts>,
    fresh: Query<(), Added<CoilTag>>,
) -> bool {
    mode.is_changed() || filter.is_changed() || hardware.is_changed() || !fresh.is_empty()
}

/// `apply_color` runs when any colour-policy input changes
/// ([`CoilPaintInputs::is_dirty`]) or freshly rebuilt coils appear.
fn color_dirty(inputs: CoilPaintInputs, fresh: Query<(), Added<CoilTag>>) -> bool {
    inputs.is_dirty() || !fresh.is_empty()
}

/// Solid overlays load through `scene`/`csv_load`, not `rebuild_coils`, so they
/// need their own fresh-entity trigger while sharing the coil color policy.
fn solid_color_dirty(inputs: CoilPaintInputs, fresh: Query<(), Added<CoilSolidTag>>) -> bool {
    inputs.is_dirty() || !fresh.is_empty()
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
#[allow(clippy::too_many_arguments)] // Bevy system: each param is an ECS binding
fn rebuild_coils(
    mut commands: Commands,
    coils: Res<Coils>,
    params: Res<AppParams>,
    audit_cache: Res<crate::scene::CoilAuditCache>,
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
        // The clash verdict comes from the shared audit cache: unchanged coils
        // skip the check's dominant trimesh build entirely (a rebuild used to
        // pay ~24 ms per 128-pt coil for a verdict it only logged), and a miss
        // here seeds the cache the report job then hits. NOTE the display
        // sweeps at the single active `AppParams`; in a multi-design scene the
        // audit-side verdicts (logged by `scene::build_audit_coils` under each
        // coil's own design params) are the authoritative ones.
        let clashing = crate::scene::cached_clash_verdict(&audit_cache, coil, &params.0);
        if !clashing.is_empty() {
            warn!(
                "display {}: accessories replayed into the conductor {:?} (name, penetrating \
                 vertices); rendering conductor-only",
                coil.id, clashing
            );
        }
        let pack = meshes.add(to_bevy_mesh(geom::coil_assembly_mesh_with_verdict(
            coil, &params.0, &clashing,
        )));

        // Each coil owns its tube + pack material so per-coil colour is mutable;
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
            Mesh3d(pack),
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

/// Tubes are always visible; packs only in `ViewMode::AsBuilt` (HTML `applyView`).
/// Under `ViolationFilter::isolate_hits` only the coils that overlap hardware stay
/// visible, so this system stays the single owner of coil visibility (no second
/// writer can fight it). Isolation engages only once a contact report exists.
fn apply_view(
    mode: Res<ViewMode>,
    filter: Res<ViolationFilter>,
    hardware: Res<HardwareContacts>,
    mut coils: Query<(&CoilTag, &mut Visibility)>,
) {
    let show_frames = matches!(*mode, ViewMode::AsBuilt);
    let hits = if filter.isolate_hits {
        hit_coil_ids(&hardware)
    } else {
        Default::default()
    };
    let isolate = filter.isolate_hits && !hits.is_empty();
    for (tag, mut visibility) in &mut coils {
        let visible = coil_visible(tag.kind, show_frames, isolate, hits.contains(&tag.id));
        *visibility = if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
}

/// A coil mesh is shown when its geometry kind is active in the current view (tubes
/// always, packs only As-built) and, under active hit-isolation, only if it is one
/// of the coils that overlaps hardware. A clear report has no active isolation, so
/// ordinary visibility rules continue to apply.
fn coil_visible(kind: CoilKind, show_frames: bool, isolate: bool, is_hit: bool) -> bool {
    let kind_visible = match kind {
        CoilKind::Tube => true,
        CoilKind::Frame => show_frames,
    };
    kind_visible && (!isolate || is_hit)
}

// --- colour -----------------------------------------------------------------

/// Recolour every coil's tube + frame material in place. `Pair` colours the whole
/// coil by ±pair group; `Clearance` colours the whole coil by red/amber/green
/// status. Hardware hit/near overlays are drawn separately as local gizmo
/// segments, so the candidate coil keeps its normal pair/clearance colour.
fn apply_color(
    inputs: CoilPaintInputs,
    mut materials: ResMut<Assets<ClipMaterial>>,
    tags: Query<(&CoilTag, &MeshMaterial3d<ClipMaterial>)>,
) {
    let colors = CoilColorLookup::new(*inputs.mode, &inputs.coils.0, &inputs.clearance);

    for (tag, handle) in &tags {
        let Some(material) = materials.get_mut(&handle.0) else {
            continue;
        };
        let (color, emissive) = coil_pair_material(
            &inputs.pair_view,
            &inputs.focused_pair,
            &inputs.hovered_pair,
            inputs.dim_non_overlapping.0,
            &tag.id,
            colors.color(&tag.id),
        );
        paint_material(material, color, emissive);
    }
}

fn apply_solid_color(
    inputs: CoilPaintInputs,
    mut materials: ResMut<Assets<ClipMaterial>>,
    solids: Query<(&CoilSolidTag, &MeshMaterial3d<ClipMaterial>)>,
) {
    let colors = CoilColorLookup::new(*inputs.mode, &inputs.coils.0, &inputs.clearance);

    for (solid, handle) in &solids {
        let Some(material) = materials.get_mut(&handle.0) else {
            continue;
        };
        let alpha = material.base.base_color.alpha();
        let (color, emissive) = if let Some(coil_id) = coil_id_for_solid(&inputs.coils.0, solid) {
            coil_pair_material(
                &inputs.pair_view,
                &inputs.focused_pair,
                &inputs.hovered_pair,
                inputs.dim_non_overlapping.0,
                coil_id,
                colors.color(coil_id).with_alpha(alpha),
            )
        } else {
            (
                solid.fallback_group.material().base_color.with_alpha(alpha),
                LinearRgba::BLACK,
            )
        };
        paint_material(material, color, emissive);
    }
}

/// Shared colour-policy inputs for filament coils and CAD/generated coil solids.
/// Bundled so both paint systems (and their `*_dirty` run conditions, via
/// [`Self::is_dirty`]) stay within the app's clippy argument budget and read the one
/// input set (SSOT — a recolour trigger can never drift from what the recolour reads).
#[derive(SystemParam)]
struct CoilPaintInputs<'w> {
    mode: Res<'w, ColorMode>,
    coils: Res<'w, Coils>,
    clearance: Res<'w, Clearance>,
    pair_view: Res<'w, CoilPairView>,
    focused_pair: Res<'w, FocusedCoilPair>,
    hovered_pair: Res<'w, HoveredCoilPair>,
    dim_non_overlapping: Res<'w, DimNonOverlapping>,
}

impl CoilPaintInputs<'_> {
    /// Whether any colour-policy input changed this frame — the run-condition gate for
    /// the recolour passes. Freshly spawned coil/solid entities are handled separately
    /// by each pass's `Added<…>` query, since a new entity is not a resource change.
    fn is_dirty(&self) -> bool {
        self.mode.is_changed()
            || self.coils.is_changed()
            || self.clearance.is_changed()
            || self.pair_view.is_changed()
            || self.focused_pair.is_changed()
            || self.hovered_pair.is_changed()
            || self.dim_non_overlapping.is_changed()
    }
}

fn paint_material(material: &mut ClipMaterial, color: Color, emissive: LinearRgba) {
    material.base.base_color = color;
    material.base.alpha_mode = if color.alpha() < 1.0 {
        AlphaMode::Blend
    } else {
        AlphaMode::Opaque
    };
    material.base.emissive = emissive;
}

fn coil_pair_material(
    pair_view: &CoilPairView,
    focused_pair: &FocusedCoilPair,
    hovered_pair: &HoveredCoilPair,
    dim_non_overlapping: bool,
    coil_id: &str,
    color: Color,
) -> (Color, LinearRgba) {
    match coil_pair_paint_role(
        pair_view,
        focused_pair,
        hovered_pair,
        dim_non_overlapping,
        coil_id,
    ) {
        CoilPairPaintRole::Hit => (Severity::Hit.color(), coil_pair_hit_glow()),
        CoilPairPaintRole::Active => (color, LinearRgba::BLACK),
        CoilPairPaintRole::Deemphasized => (color.with_alpha(0.18), LinearRgba::BLACK),
        CoilPairPaintRole::Normal => (color, LinearRgba::BLACK),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoilPairPaintRole {
    Hit,
    Active,
    Deemphasized,
    Normal,
}

fn coil_pair_paint_role(
    pair_view: &CoilPairView,
    focused_pair: &FocusedCoilPair,
    hovered_pair: &HoveredCoilPair,
    dim_non_overlapping: bool,
    coil_id: &str,
) -> CoilPairPaintRole {
    // A pair the user hovers or focuses always emphasises its two coils and dims the
    // rest — that is transient, user-driven interaction feedback, so it is not gated
    // by `dim_non_overlapping` (which governs only the always-on automatic dim below).
    if let Some(row) = active_pair_row(pair_view, focused_pair, hovered_pair) {
        if !row.involves(coil_id) {
            return CoilPairPaintRole::Deemphasized;
        }
        return if row.severity == CoilPairSeverity::Hit {
            CoilPairPaintRole::Hit
        } else {
            CoilPairPaintRole::Active
        };
    }
    if let Some(key) = active_pair_key(focused_pair, hovered_pair) {
        return if key.a == coil_id || key.b == coil_id {
            CoilPairPaintRole::Active
        } else {
            CoilPairPaintRole::Deemphasized
        };
    }

    let Some(summary) = pair_view.cross_summary() else {
        return CoilPairPaintRole::Normal;
    };
    if summary.touching == 0 {
        return CoilPairPaintRole::Normal;
    }
    // A coil in a banana↔umbilic overlap always recolours red so the contact reads at
    // a glance. Coils outside it dim only while `dim_non_overlapping` is on; with it
    // off they keep their full-opacity normal colour (the red beacon still marks the
    // overlap), so every coil stays visible.
    if pair_view
        .rows()
        .iter()
        .any(|row| row.cross_type && row.severity == CoilPairSeverity::Hit && row.involves(coil_id))
    {
        CoilPairPaintRole::Hit
    } else if dim_non_overlapping {
        CoilPairPaintRole::Deemphasized
    } else {
        CoilPairPaintRole::Normal
    }
}

fn active_pair_row<'a>(
    pair_view: &'a CoilPairView,
    focused_pair: &FocusedCoilPair,
    hovered_pair: &HoveredCoilPair,
) -> Option<&'a CoilPairRow> {
    let key = active_pair_key(focused_pair, hovered_pair)?;
    pair_view.pair_between(&key.a, &key.b)
}

fn active_pair_key<'a>(
    focused_pair: &'a FocusedCoilPair,
    hovered_pair: &'a HoveredCoilPair,
) -> Option<&'a CoilPairKey> {
    hovered_pair.0.as_ref().or(focused_pair.0.as_ref())
}

fn coil_pair_hit_glow() -> LinearRgba {
    const GLOW_SCALE: f32 = 0.7;
    let hit = Severity::Hit.color().to_linear();
    LinearRgba::rgb(
        hit.red * GLOW_SCALE,
        hit.green * GLOW_SCALE,
        hit.blue * GLOW_SCALE,
    )
}

/// Color lookup shared by filament coils and solid coil overlays. It owns the
/// pair palette for one pass and reads clearance status by coil id.
struct CoilColorLookup<'a> {
    mode: ColorMode,
    pair: Vec<(String, u32)>,
    clearance: &'a Clearance,
}

impl<'a> CoilColorLookup<'a> {
    fn new(mode: ColorMode, coils: &CoilSet, clearance: &'a Clearance) -> Self {
        Self {
            mode,
            pair: pair_palette(coils.iter()),
            clearance,
        }
    }

    fn color(&self, coil_id: &str) -> Color {
        srgb_hex(match self.mode {
            ColorMode::Pair => pair_color(&self.pair, coil_id),
            ColorMode::Clearance => status_color(status_of(self.clearance, coil_id)),
        })
    }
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

/// The clearance `Status` for a coil id, defaulting to `Green` when the id is
/// absent or no clearance report exists yet (the bundled boot scene runs none).
fn status_of(clearance: &Clearance, id: &str) -> Status {
    clearance
        .0
        .as_ref()
        .and_then(|report| {
            report
                .per
                .iter()
                .find(|(coil_id, _)| coil_id == id)
                .map(|(_, pc)| pc.status)
        })
        .unwrap_or(Status::Green)
}

/// Map a clearance `Status` to its severity colour (the SSOT [`Severity`] palette).
fn status_color(status: Status) -> u32 {
    match status {
        Status::Green => Severity::Ok,
        Status::Amber => Severity::Near,
        Status::Red => Severity::Hit,
    }
    .hex()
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

/// Draw the active pair callout. Pair-specific rows use their surface witness when
/// present, and overlapping hit rows fall back to that pair's nearest centerline
/// points because the core contact contract has no overlap witness. The legacy
/// clearance callout uses the report's global `cc_loc`.
///
/// The HTML callout lives under the Z-up→Y-up `MachineRoot`; gizmos render in world
/// space, so we apply that same −π/2 X rotation to put the line in the rendered
/// frame. Drawn in the `AidGizmos` group so the callout reads THROUGH the
/// translucent vessel (the Phase-4 negative `depth_bias` layer).
fn draw_callout(
    clearance: Res<Clearance>,
    coils: Res<Coils>,
    pair_view: Res<CoilPairView>,
    focused_pair: Res<FocusedCoilPair>,
    cameras: Query<&GlobalTransform, With<Camera3d>>,
    mut gizmos: Gizmos<AidGizmos>,
) {
    let camera = cameras.single().ok();
    draw_cross_family_hit_beacons(&pair_view, &coils.0, camera, &mut gizmos);

    if let Some(row) = pair_view.focused_row(&focused_pair) {
        if draw_pair_callout(row, &coils.0, camera, &mut gizmos) {
            return;
        }
    }
    if let Some(summary) = pair_view.cross_summary() {
        if summary.closest.severity != CoilPairSeverity::Clear
            && draw_pair_callout(&summary.closest, &coils.0, camera, &mut gizmos)
        {
            return;
        }
    }

    // No callout for the bundled boot scene (no report) or when the worst pair has
    // no recorded location.
    let Some([a, b]) = clearance.0.as_ref().and_then(|report| report.cc_loc) else {
        return;
    };
    let rot = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    let a = rot * point_to_vec3(a);
    let b = rot * point_to_vec3(b);
    gizmos.line(a, b, Color::WHITE);
    gizmos.sphere(a, CALLOUT_MARKER_RADIUS_M, Color::WHITE);
    gizmos.sphere(b, CALLOUT_MARKER_RADIUS_M, Color::WHITE);
}

fn draw_cross_family_hit_beacons(
    pair_view: &CoilPairView,
    coils: &CoilSet,
    camera: Option<&GlobalTransform>,
    gizmos: &mut Gizmos<AidGizmos>,
) {
    for row in pair_view
        .rows()
        .iter()
        .filter(|row| is_cross_family_hit(row))
    {
        draw_pair_hit_beacon(row, coils, camera, gizmos);
    }
}

fn draw_pair_hit_beacon(
    row: &CoilPairRow,
    coils: &CoilSet,
    camera: Option<&GlobalTransform>,
    gizmos: &mut Gizmos<AidGizmos>,
) {
    let Some([a, b]) = pair_callout_points(row, coils) else {
        return;
    };
    let rot = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    let a = rot * a;
    let b = rot * b;
    draw_hit_marker(gizmos, (a + b) * 0.5, camera);
}

fn draw_pair_callout(
    row: &CoilPairRow,
    coils: &CoilSet,
    camera: Option<&GlobalTransform>,
    gizmos: &mut Gizmos<AidGizmos>,
) -> bool {
    let Some([a, b]) = pair_callout_points(row, coils) else {
        return false;
    };
    let rot = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    let a = rot * a;
    let b = rot * b;
    draw_pair_bridge(gizmos, row.cross_type, row.gap_mm, a, b, camera);
    if draws_pair_overlap_beacon(row) {
        draw_overlap_beacon(gizmos, (a + b) * 0.5, camera, gap_ramp_color(row.gap_mm));
    }
    if let Some(camera) = camera {
        draw_family_glyph_cap(gizmos, a, row.family_a, camera);
        draw_family_glyph_cap(gizmos, b, row.family_b, camera);
    } else {
        gizmos.sphere(
            a,
            CALLOUT_MARKER_RADIUS_M,
            coil_family_marker_color(row.family_a),
        );
        gizmos.sphere(
            b,
            CALLOUT_MARKER_RADIUS_M * 1.25,
            coil_family_marker_color(row.family_b),
        );
    }
    true
}

fn draw_overlap_beacon(
    gizmos: &mut Gizmos<AidGizmos>,
    center: Vec3,
    camera: Option<&GlobalTransform>,
    color: Color,
) {
    if let Some(camera) = camera {
        let center = overlap_beacon_center(center, camera.translation());
        let right = camera.right().as_vec3() * OVERLAP_BEACON_RADIUS_M;
        let up = camera.up().as_vec3() * OVERLAP_BEACON_RADIUS_M;
        let corners = [center + up, center + right, center - up, center - right];
        for index in 0..corners.len() {
            gizmos.line(corners[index], corners[(index + 1) % corners.len()], color);
        }
        gizmos.line(center - right, center + right, color);
        gizmos.line(center - up, center + up, color);
    } else {
        gizmos.sphere(center, OVERLAP_BEACON_RADIUS_M, color);
    }
}

fn overlap_beacon_center(center: Vec3, camera_translation: Vec3) -> Vec3 {
    center + (camera_translation - center).normalize_or_zero() * OVERLAP_BEACON_LIFT_M
}

/// Whether a pair row earns an explicit cross-family hit beacon: a banana↔umbilic
/// (cross-type) pair whose as-built envelopes actually overlap. Intra-family hits and
/// cross-family near-misses are intentionally excluded — they keep the existing
/// pair-colour / callout treatment.
fn is_cross_family_hit(row: &CoilPairRow) -> bool {
    row.cross_type && row.severity == CoilPairSeverity::Hit
}

fn draws_pair_overlap_beacon(row: &CoilPairRow) -> bool {
    row.severity == CoilPairSeverity::Hit && row.witness.is_none() && !is_cross_family_hit(row)
}

/// Draw one cross-family hit beacon: a camera-facing ring + crosshair at `center`,
/// floated toward the camera so it does not z-fight the coils. Falls back to a world
/// sphere when no camera is available (headless / pre-camera frames).
fn draw_hit_marker(gizmos: &mut Gizmos<AidGizmos>, center: Vec3, camera: Option<&GlobalTransform>) {
    let Some(camera) = camera else {
        gizmos.sphere(center, HIT_MARKER_RADIUS_M, HIT_MARKER_COLOR);
        return;
    };
    let center = center + (camera.translation() - center).normalize_or_zero() * HIT_MARKER_LIFT_M;
    let right = camera.right().as_vec3() * HIT_MARKER_RADIUS_M;
    let up = camera.up().as_vec3() * HIT_MARKER_RADIUS_M;

    let mut prev = center + right;
    for segment in 1..=HIT_MARKER_RING_SEGMENTS {
        let theta = segment as f32 / HIT_MARKER_RING_SEGMENTS as f32 * std::f32::consts::TAU;
        let next = center + right * theta.cos() + up * theta.sin();
        gizmos.line(prev, next, HIT_MARKER_COLOR);
        prev = next;
    }
    gizmos.line(center - right, center + right, HIT_MARKER_COLOR);
    gizmos.line(center - up, center + up, HIT_MARKER_COLOR);
}

fn pair_callout_points(row: &CoilPairRow, coils: &CoilSet) -> Option<[Vec3; 2]> {
    if let Some(witness) = row.witness {
        return Some([
            point_to_vec3_f32(witness.on_a),
            point_to_vec3_f32(witness.on_b),
        ]);
    }
    if row.severity == CoilPairSeverity::Clear {
        return None;
    }
    let a = coils.get(&row.a)?;
    let b = coils.get(&row.b)?;
    nearest_centerline_points(a, b).map(|[a, b]| [point_to_vec3(a), point_to_vec3(b)])
}

fn nearest_centerline_points(a: &Coil, b: &Coil) -> Option<[[f64; 3]; 2]> {
    let mut best = None;
    let mut best_d2 = f64::INFINITY;
    for &pa in &a.points {
        for &pb in &b.points {
            let d2 = point_dist2(pa, pb);
            if d2 < best_d2 {
                best_d2 = d2;
                best = Some([pa, pb]);
            }
        }
    }
    best
}

fn point_dist2(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

fn coil_family_marker_color(family: CoilFamily) -> Color {
    match family {
        CoilFamily::Banana => ACCENT_BLUE,
        CoilFamily::Umbilic => Color::WHITE,
    }
}

fn draw_pair_bridge(
    gizmos: &mut Gizmos<AidGizmos>,
    cross_type: bool,
    gap_mm: f32,
    a: Vec3,
    b: Vec3,
    camera: Option<&GlobalTransform>,
) {
    let color = if cross_type {
        gap_ramp_color(gap_mm)
    } else {
        gap_ramp_color(gap_mm).with_alpha(0.55)
    };
    for offset in bridge_offsets(cross_type, camera) {
        gizmos.line(a + offset, b + offset, color);
    }
}

fn bridge_offsets(cross_type: bool, camera: Option<&GlobalTransform>) -> Vec<Vec3> {
    if !cross_type {
        return vec![Vec3::ZERO];
    }
    let right = camera
        .map(|transform| transform.right().as_vec3())
        .unwrap_or(Vec3::X);
    vec![
        Vec3::ZERO,
        right * BRIDGE_WIDTH_OFFSET_M,
        -right * BRIDGE_WIDTH_OFFSET_M,
    ]
}

fn draw_family_glyph_cap(
    gizmos: &mut Gizmos<AidGizmos>,
    center: Vec3,
    family: CoilFamily,
    camera: &GlobalTransform,
) {
    let right = camera.right().as_vec3() * FAMILY_GLYPH_CAP_HALF_M;
    let up = camera.up().as_vec3() * FAMILY_GLYPH_CAP_HALF_M;
    let color = coil_family_marker_color(family);
    let corners = [
        center - right - up,
        center + right - up,
        center + right + up,
        center - right + up,
    ];
    for index in 0..corners.len() {
        gizmos.line(corners[index], corners[(index + 1) % corners.len()], color);
    }
    if matches!(family, CoilFamily::Banana) {
        // Camera-facing filled-square marker (`▪`): outline plus crosshatch.
        gizmos.line(corners[0], corners[2], color);
        gizmos.line(corners[1], corners[3], color);
        gizmos.line(center - right, center + right, color);
        gizmos.line(center - up, center + up, color);
    }
}

/// Cached world-space parting-joint outlines, one polyline per joint per coil,
/// already in render orientation.
///
/// Gizmos are immediate-mode, so the seams must be re-emitted every frame — but
/// *deriving* them must not be. Recomputing `coil_frames` + `parting_rings` per
/// frame cost 0.67 ms for ten 1024-point coils (4% of a 60 fps budget) to
/// reproduce geometry that only changes when the coils or params do, and it
/// scales with however densely the loaded design is sampled.
#[derive(Resource, Debug, Clone, Default)]
pub(crate) struct PartingSeams(pub Vec<Vec<Vec3>>);

/// Rebuild [`PartingSeams`] when the coils or the resolved params change.
fn rebuild_parting_seams(
    coils: Res<Coils>,
    params: Res<AppParams>,
    mut seams: ResMut<PartingSeams>,
) {
    seams.0.clear();
    if params.0.section_shape != SectionShape::MeasuredStep52mm
        || !MEASURED.parting_line().enabled_by_default
    {
        return;
    }
    let rot = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    for coil in coils.0.iter().filter(|c| !c.is_umbilic()) {
        let fr = coil_frames(coil, params.0.winding_r0);
        for ring in parting_rings(&MEASURED, &coil.points, &fr) {
            seams
                .0
                .push(ring.into_iter().map(|p| rot * point_to_vec3(p)).collect());
        }
    }
}

/// True when the cached seams no longer describe the current coils/params.
fn parting_seams_dirty(
    coils: Res<Coils>,
    params: Res<AppParams>,
    seams: Option<Res<PartingSeams>>,
) -> bool {
    seams.is_none_or(|s| s.is_added()) || coils.is_changed() || params.is_changed()
}

/// Draw the `half1`/`half2` parting joints as closed section outlines on every
/// banana coil rendered at the measured shape.
///
/// A seam, not material: the joint is where this particular delivered build was
/// cut in two for manufacture. It is real and worth seeing, but its arc-length
/// position means nothing on a centerline it was never cut for, so it is never
/// swept into the audited solid — see `step_shape::parting_rings`. Coils on the
/// parametric outline have no measured joints and cache nothing.
fn draw_parting_lines(seams: Res<PartingSeams>, mut gizmos: Gizmos<AidGizmos>) {
    for ring in &seams.0 {
        gizmos.linestrip(
            ring.iter().copied().chain(ring.first().copied()),
            crate::palette::seam_color(),
        );
    }
}

/// `[f64; 3]` metre point → `Vec3` (rendering is f32; sub-mm rounding is below any
/// visible scale). `pub(crate)` so the mounting overlay shares this one converter.
pub(crate) fn point_to_vec3(p: [f64; 3]) -> Vec3 {
    Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32)
}

fn point_to_vec3_f32(p: [f32; 3]) -> Vec3 {
    Vec3::from_array(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Group;
    use hbt_clearance_core::{Contact, Frame, PairContact, Witness};

    const SAMPLE_CSV: &str = include_str!("../../../assets/sample_coils.csv");

    #[test]
    fn coil_visible_obeys_view_kind_then_hit_isolation() {
        // Not isolating: tubes always show, frames only As-built — `is_hit` ignored.
        assert!(coil_visible(CoilKind::Tube, false, false, false));
        assert!(coil_visible(CoilKind::Tube, false, false, true));
        assert!(!coil_visible(CoilKind::Frame, false, false, true));
        assert!(coil_visible(CoilKind::Frame, true, false, false));

        // Isolating: only hitting coils survive, still subject to the kind rule.
        assert!(coil_visible(CoilKind::Tube, false, true, true));
        assert!(!coil_visible(CoilKind::Tube, false, true, false));
        assert!(coil_visible(CoilKind::Frame, true, true, true));
        assert!(!coil_visible(CoilKind::Frame, true, true, false));
        // A hitting coil's frame still stays hidden in Filament view.
        assert!(!coil_visible(CoilKind::Frame, false, true, true));
    }

    #[test]
    fn apply_view_does_not_blank_clear_coils_while_isolating() {
        let mut app = App::new();
        app.insert_resource(ViewMode::Filament)
            .insert_resource(ViolationFilter {
                isolate_hits: true,
                ..Default::default()
            })
            .insert_resource(HardwareContacts(Some(vec![
                hbt_clearance_core::HardwareViolation {
                    coil: "json1:banana_001".to_string(),
                    targets: Vec::new(),
                },
            ])))
            .add_systems(Update, apply_view);
        let tube = app
            .world_mut()
            .spawn((
                CoilTag {
                    id: "json1:banana_001".to_string(),
                    kind: CoilKind::Tube,
                },
                Visibility::Hidden,
            ))
            .id();
        let frame = app
            .world_mut()
            .spawn((
                CoilTag {
                    id: "json1:banana_001".to_string(),
                    kind: CoilKind::Frame,
                },
                Visibility::Visible,
            ))
            .id();

        app.update();

        assert_eq!(
            *app.world().get::<Visibility>(tube).unwrap(),
            Visibility::Visible
        );
        assert_eq!(
            *app.world().get::<Visibility>(frame).unwrap(),
            Visibility::Hidden,
            "Filament view still hides winding-pack frames"
        );
    }

    /// A coil whose points all sit at one toroidal angle `phi` (unit ring), so its
    /// circular-mean φ is exactly `phi` — lets us drive the grouping deterministically.
    fn coil_at_phi(id: &str, phi: f64) -> Coil {
        let points = (0..8)
            .map(|_| [phi.cos(), phi.sin(), 0.0])
            .collect::<Vec<_>>();
        Coil::new(id.to_string(), points)
    }

    fn umbilic_at_phi(id: &str, phi: f64) -> Coil {
        let mut coil = coil_at_phi(id, phi);
        coil.frames = Some(vec![
            Frame {
                tangent: [1.0, 0.0, 0.0],
                radial: [0.0, 1.0, 0.0],
                tangential: [0.0, 0.0, 1.0],
            };
            coil.points.len()
        ]);
        coil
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
    fn focused_bridge_uses_thick_cross_type_and_thin_same_type_offsets() {
        assert_eq!(bridge_offsets(false, None), vec![Vec3::ZERO]);

        let cross_offsets = bridge_offsets(true, None);

        assert_eq!(cross_offsets.len(), 3);
        assert!(cross_offsets.contains(&Vec3::ZERO));
        assert!(cross_offsets.contains(&(Vec3::X * BRIDGE_WIDTH_OFFSET_M)));
        assert!(cross_offsets.contains(&(-Vec3::X * BRIDGE_WIDTH_OFFSET_M)));
    }

    #[test]
    fn overlapping_pair_without_witness_uses_pair_specific_centerline_points() {
        let coils = CoilSet::from_coils(vec![
            Coil::new(
                "banana".to_string(),
                vec![[0.0, 0.0, 0.0], [0.20, 0.0, 0.0]],
            ),
            Coil::new(
                "umbilic".to_string(),
                vec![[1.0, 0.0, 0.0], [0.21, 0.0, 0.0]],
            ),
        ]);
        let row = CoilPairRow {
            a: "banana".to_string(),
            b: "umbilic".to_string(),
            family_a: CoilFamily::Banana,
            family_b: CoilFamily::Umbilic,
            pair_family: hbt_clearance_core::CoilPairFamily::CrossType,
            cross_type: true,
            severity: CoilPairSeverity::Hit,
            gap_mm: 0.0,
            overlapping: true,
            witness: None,
            depth_mm: None,
            lower_bound: false,
        };

        let [a, b] = pair_callout_points(&row, &coils).expect("hit pair should draw");

        assert!(
            a.distance(Vec3::new(0.20, 0.0, 0.0)) < 1e-6,
            "banana endpoint should be the nearest point on that pair"
        );
        assert!(
            b.distance(Vec3::new(0.21, 0.0, 0.0)) < 1e-6,
            "umbilic endpoint should be the nearest point on that pair"
        );
    }

    #[test]
    fn overlap_beacon_lifts_toward_camera() {
        let center = Vec3::new(1.0, 2.0, 3.0);
        let camera = Vec3::new(1.0, 2.0, 4.0);

        let lifted = overlap_beacon_center(center, camera);

        assert_eq!(lifted, Vec3::new(1.0, 2.0, 3.0 + OVERLAP_BEACON_LIFT_M));
    }

    #[test]
    fn cross_family_hit_beacons_select_only_cross_type_overlaps() {
        let row = |cross_type, severity, witness| CoilPairRow {
            a: "banana".to_string(),
            b: "umbilic".to_string(),
            family_a: CoilFamily::Banana,
            family_b: CoilFamily::Umbilic,
            pair_family: hbt_clearance_core::CoilPairFamily::CrossType,
            cross_type,
            severity,
            gap_mm: if severity == CoilPairSeverity::Hit {
                0.0
            } else {
                3.0
            },
            overlapping: severity == CoilPairSeverity::Hit,
            witness,
            depth_mm: None,
            lower_bound: false,
        };

        // The banana↔umbilic overlap is the only row that earns a beacon.
        let cross_hit = row(true, CoilPairSeverity::Hit, None);
        assert!(is_cross_family_hit(&cross_hit));
        assert!(
            !draws_pair_overlap_beacon(&cross_hit),
            "cross-family hits use the explicit red marker, not the focused-pair overlap diamond"
        );
        // A cross-family near-miss keeps the callout/colour treatment, no beacon.
        assert!(!is_cross_family_hit(&row(
            true,
            CoilPairSeverity::Near,
            None
        )));
        // An intra-family overlap is out of scope for the cross-family indicator.
        let same_family_hit = row(false, CoilPairSeverity::Hit, None);
        assert!(!is_cross_family_hit(&same_family_hit));
        assert!(
            draws_pair_overlap_beacon(&same_family_hit),
            "non-cross-family overlap callouts keep the existing overlap diamond"
        );
        let witness_hit = row(
            false,
            CoilPairSeverity::Hit,
            Some(Witness {
                on_a: [0.0, 0.0, 0.0],
                on_b: [0.0, 0.0, 0.0],
            }),
        );
        assert!(
            !draws_pair_overlap_beacon(&witness_hit),
            "rows with surface witnesses already draw an explicit pair bridge"
        );
        assert!(!is_cross_family_hit(&row(
            true,
            CoilPairSeverity::Clear,
            None
        )));
    }

    #[test]
    fn bundled_sample_pair_mode_colors_physical_pairs_together() {
        let parsed = hbt_clearance_core::parse_coil_csv(SAMPLE_CSV)
            .expect("bundled sample_coils.csv must parse");
        let palette = pair_palette(parsed.coils.iter());
        let color = |id: &str| pair_color(&palette, id);

        for [first, second] in [["1", "2"], ["3", "4"], ["5", "6"], ["7", "8"], ["9", "10"]] {
            assert_eq!(
                color(first),
                color(second),
                "sample coils {first}/{second} should share a ±pair color"
            );
        }
        for [first, second] in [["1", "3"], ["3", "5"], ["5", "7"], ["7", "9"]] {
            assert_ne!(
                color(first),
                color(second),
                "sample pair groups {first} and {second} should use distinct colors"
            );
        }
    }

    #[test]
    fn pair_mode_colors_frames_with_their_tubes() {
        let parsed = hbt_clearance_core::parse_coil_csv(SAMPLE_CSV)
            .expect("bundled sample_coils.csv must parse");
        let clearance =
            hbt_clearance_core::compute(&parsed.coils, &hbt_clearance_core::Params::default());
        let mut materials = Assets::<ClipMaterial>::default();
        let tube = materials.add(clip_material(coil_base_material()));
        let frame = materials.add(clip_material(coil_base_material()));

        let mut app = App::new();
        app.insert_resource(ColorMode::Pair)
            .insert_resource(Coils(parsed.coils))
            .insert_resource(Clearance(Some(clearance)))
            .insert_resource(CoilPairView::default())
            .insert_resource(FocusedCoilPair::default())
            .insert_resource(HoveredCoilPair::default())
            .insert_resource(DimNonOverlapping::default())
            .insert_resource(materials)
            .add_systems(Update, apply_color);
        for (kind, handle) in [
            (CoilKind::Tube, tube.clone()),
            (CoilKind::Frame, frame.clone()),
        ] {
            app.world_mut().spawn((
                CoilTag {
                    id: "1".to_string(),
                    kind,
                },
                MeshMaterial3d(handle),
            ));
        }

        app.update();

        let color_of = |handle: &Handle<ClipMaterial>| {
            app.world()
                .resource::<Assets<ClipMaterial>>()
                .get(handle)
                .expect("test material exists")
                .base
                .base_color
        };
        assert_eq!(
            color_of(&tube),
            color_of(&frame),
            "Pair mode should color the whole coil, including as-built frames"
        );
    }

    #[test]
    fn automatic_cross_family_hit_colors_involved_coils() {
        let coils = CoilSet::from_coils(vec![
            coil_at_phi("banana_hit", 0.1),
            umbilic_at_phi("umbilic_hit", 0.2),
            coil_at_phi("banana_clear", 1.0),
        ]);
        let pair_view = crate::coil_pairs::build_coil_pair_view(
            &coils,
            vec![PairContact {
                a: "banana_hit".to_string(),
                b: "umbilic_hit".to_string(),
                contact: Contact {
                    gap_mm: 0.0,
                    witness: None,
                    overlapping: true,
                },
                regions: Vec::new(),
            }],
        );
        let mut materials = Assets::<ClipMaterial>::default();
        let banana_hit = materials.add(clip_material(coil_base_material()));
        let umbilic_hit = materials.add(clip_material(coil_base_material()));
        let banana_clear = materials.add(clip_material(coil_base_material()));

        let mut app = App::new();
        app.insert_resource(ColorMode::Pair)
            .insert_resource(Coils(coils))
            .insert_resource(Clearance(None))
            .insert_resource(pair_view)
            .insert_resource(FocusedCoilPair::default())
            .insert_resource(HoveredCoilPair::default())
            .insert_resource(DimNonOverlapping::default())
            .insert_resource(materials)
            .add_systems(Update, apply_color);
        for (id, handle) in [
            ("banana_hit", banana_hit.clone()),
            ("umbilic_hit", umbilic_hit.clone()),
            ("banana_clear", banana_clear.clone()),
        ] {
            app.world_mut().spawn((
                CoilTag {
                    id: id.to_string(),
                    kind: CoilKind::Tube,
                },
                MeshMaterial3d(handle),
            ));
        }

        app.update();

        let material_of = |handle: &Handle<ClipMaterial>| {
            app.world()
                .resource::<Assets<ClipMaterial>>()
                .get(handle)
                .expect("test material exists")
                .base
                .clone()
        };
        assert_eq!(
            material_of(&banana_hit).base_color,
            Severity::Hit.color(),
            "automatic banana-umbilic hits should force the banana coil to the hit swatch"
        );
        assert_eq!(
            material_of(&umbilic_hit).base_color,
            Severity::Hit.color(),
            "automatic banana-umbilic hits should force the umbilic coil to the hit swatch"
        );
        assert!(
            (material_of(&banana_clear).base_color.alpha() - 0.18).abs() < 1e-6,
            "unrelated coils should dim so the overlap is visually discoverable"
        );
        assert_ne!(
            material_of(&banana_hit).emissive,
            LinearRgba::BLACK,
            "hit coils should glow, not rely only on the base material color"
        );
    }

    #[test]
    fn dim_non_overlapping_toggle_gates_only_the_automatic_dim() {
        // A banana↔umbilic overlap plus an unrelated banana coil. With no pair
        // hovered/focused, the automatic cross-family highlight decides each coil's
        // role; the toggle governs only the unrelated coil's dim.
        let coils = CoilSet::from_coils(vec![
            coil_at_phi("banana_hit", 0.1),
            umbilic_at_phi("umbilic_hit", 0.2),
            coil_at_phi("banana_clear", 1.0),
        ]);
        let pair_view = crate::coil_pairs::build_coil_pair_view(
            &coils,
            vec![PairContact {
                a: "banana_hit".to_string(),
                b: "umbilic_hit".to_string(),
                contact: Contact {
                    gap_mm: 0.0,
                    witness: None,
                    overlapping: true,
                },
                regions: Vec::new(),
            }],
        );
        let focused = FocusedCoilPair::default();
        let hovered = HoveredCoilPair::default();
        let role = |dim, id| coil_pair_paint_role(&pair_view, &focused, &hovered, dim, id);

        // Dim ON (default): the overlap coils stay red, the unrelated coil dims.
        assert_eq!(role(true, "banana_hit"), CoilPairPaintRole::Hit);
        assert_eq!(role(true, "umbilic_hit"), CoilPairPaintRole::Hit);
        assert_eq!(role(true, "banana_clear"), CoilPairPaintRole::Deemphasized);

        // Dim OFF: the overlap coils still recolour red (the overlap stays legible),
        // but the unrelated coil keeps its full-opacity normal colour instead of
        // fading out — so every coil remains visible.
        assert_eq!(role(false, "banana_hit"), CoilPairPaintRole::Hit);
        assert_eq!(role(false, "umbilic_hit"), CoilPairPaintRole::Hit);
        assert_eq!(role(false, "banana_clear"), CoilPairPaintRole::Normal);
    }

    #[test]
    fn solid_coil_overlays_follow_pair_color_mode() {
        let parsed = hbt_clearance_core::parse_coil_csv(SAMPLE_CSV)
            .expect("bundled sample_coils.csv must parse");
        let clearance =
            hbt_clearance_core::compute(&parsed.coils, &hbt_clearance_core::Params::default());
        let mut materials = Assets::<ClipMaterial>::default();
        let first = materials.add(clip_material(Group::CadCoil.material()));
        let second = materials.add(clip_material(Group::GeneratedCoil.material()));
        let third = materials.add(clip_material(Group::CadCoil.material()));

        let mut app = App::new();
        app.insert_resource(ColorMode::Pair)
            .insert_resource(Coils(parsed.coils))
            .insert_resource(Clearance(Some(clearance)))
            .insert_resource(CoilPairView::default())
            .insert_resource(FocusedCoilPair::default())
            .insert_resource(HoveredCoilPair::default())
            .insert_resource(DimNonOverlapping::default())
            .insert_resource(materials)
            .add_systems(Update, apply_solid_color);
        for (mesh_id, handle, fallback_group) in [
            ("banana_coil_1", first.clone(), Group::CadCoil),
            ("generated_coil_2", second.clone(), Group::GeneratedCoil),
            ("banana_coil_3", third.clone(), Group::CadCoil),
        ] {
            app.world_mut().spawn((
                CoilSolidTag {
                    mesh_id: mesh_id.to_string(),
                    design_id: None,
                    fallback_group,
                },
                MeshMaterial3d(handle),
            ));
        }

        app.update();

        let color_of = |handle: &Handle<ClipMaterial>| {
            app.world()
                .resource::<Assets<ClipMaterial>>()
                .get(handle)
                .expect("test material exists")
                .base
                .base_color
        };
        let default_color = Group::GeneratedCoil.material().base_color;
        assert_eq!(
            color_of(&first),
            color_of(&second),
            "solid overlays 1/2 should share the visible ±pair color even across CAD/generated groups"
        );
        assert_ne!(
            color_of(&first),
            color_of(&third),
            "solid overlay 3 should move to the next pair color"
        );
        assert_ne!(
            color_of(&first),
            Group::CadCoil.material().base_color,
            "pair mode should visibly recolor CAD solids away from default gold/grey"
        );
        assert_ne!(
            color_of(&second),
            default_color,
            "pair mode should visibly recolor generated solids away from default cyan"
        );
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
}
