//! Force-arrow overlay: one immediate-mode gizmo arrow per banana coil showing
//! its precomputed VACUUM-ONLY net electromagnetic load.
//!
//! The arrow emanates from the coil's centroid along its net force vector,
//! scaled by a schematic metres-per-newton factor (the arrow indicates direction
//! and relative magnitude, NOT a physical length or any clearance quantity). The
//! forces ride on the loaded design as [`crate::state::LoadedDesignInfo::forces`]
//! (bundled by the producer), so — exactly like the mounting struts — arrows draw
//! only for an eligible banana-tip design, are grouped per source design, and
//! never cross-connect coils belonging to different designs.
//!
//! Unlike the struts (persistent `ChildOf(MachineRoot)` meshes authored in the
//! Z-up frame), a gizmo renders in WORLD space, so both the anchor point and the
//! force direction are mapped through [`zup_to_render64`] before drawing.

use crate::mounting::{banana_scope_groups, mounting_source_is_eligible, MountingScope};
use crate::orient::AidGizmos;
use crate::scene::zup_to_render64;
use crate::state::{Coils, LoadedDesignInfo, LoadedJsonDesigns};
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use hbt_clearance_core::coils::{Coil, CoilFamily};
use hbt_clearance_core::CoilForce;

/// Metres of arrow drawn per newton of net force — a SCHEMATIC display scale, not
/// a physical length. It carries NO clearance meaning; the arrow shows force
/// direction and relative magnitude only. ~490 N (a champion banana coil) → ~0.15 m,
/// readable against the ~0.2–0.4 m coil spacing.
const FORCE_ARROW_M_PER_N: f64 = 3.0e-4;

/// Arrowhead length as a fraction of the shaft, set explicitly (the gizmo default
/// of length/10 reads too small at this scale).
const FORCE_ARROW_TIP_FRACTION: f32 = 0.2;

/// Azure — distinct from the crimson mounting bars, green posts, the amber/red
/// clearance severities, and the white pair callout.
const FORCE_ARROW_COLOR: Color = Color::srgb(0.15, 0.65, 1.0);

pub struct ForceArrowsPlugin;

impl Plugin for ForceArrowsPlugin {
    fn build(&self, app: &mut App) {
        // Immediate-mode gizmos must be re-emitted every frame; the system is
        // cheap and early-returns when no eligible design carries a force map, so
        // it needs no `run_if` gate and no despawn bookkeeping.
        app.add_systems(Update, draw_force_arrows);
    }
}

#[derive(SystemParam)]
struct ForceSources<'w> {
    coils: Res<'w, Coils>,
    loaded_design: Res<'w, LoadedDesignInfo>,
    loaded_jsons: Res<'w, LoadedJsonDesigns>,
}

fn draw_force_arrows(sources: ForceSources, mut gizmos: Gizmos<AidGizmos>) {
    let bananas: Vec<&Coil> = sources
        .coils
        .0
        .iter()
        .filter(|coil| coil.family() == CoilFamily::Banana)
        .collect();
    for (start, end) in
        force_arrow_segments(&bananas, &sources.loaded_design, &sources.loaded_jsons)
    {
        let tip = (end - start).length() * FORCE_ARROW_TIP_FRACTION;
        gizmos
            .arrow(start, end, FORCE_ARROW_COLOR)
            .with_tip_length(tip);
    }
}

/// The force-arrow segments `(start, end)` to draw for the loaded design, in
/// world/render space. Pure: gates on the SAME eligibility as the mounting
/// overlay, resolves each scope's forces, pairs each coil to its load by the
/// canonical banana index, and applies the frame transform + schematic scale. The
/// draw system is a thin wrapper that emits these as gizmo arrows. A near-zero net
/// force has no direction, so its (degenerate) arrow is dropped.
pub(crate) fn force_arrow_segments(
    bananas: &[&Coil],
    loaded_design: &LoadedDesignInfo,
    loaded_jsons: &LoadedJsonDesigns,
) -> Vec<(Vec3, Vec3)> {
    let mut segments = Vec::new();
    for (scope, coils) in banana_scope_groups(bananas) {
        if !mounting_source_is_eligible(scope, loaded_design, loaded_jsons) {
            continue;
        }
        let Some(forces) = scope_forces(scope, loaded_design, loaded_jsons) else {
            continue;
        };
        for (index, &coil) in coils.iter().enumerate() {
            // `coils` is canonical order (index i == banana i); a valid force map is
            // a bijection onto 0..COUNT, so this resolves for a well-formed artifact.
            let Some(force) = forces.iter().find(|force| force.coil as usize == index) else {
                continue;
            };
            let (start, end) = arrow_endpoints(coil, force.net_force_n);
            if (end - start).length() > f32::EPSILON {
                segments.push((start, end));
            }
        }
    }
    segments
}

/// The forces bundled for a given scope: the CSV design's own forces, or the
/// visible JSON design's forces resolved by id (per-design isolation).
fn scope_forces<'a>(
    scope: MountingScope,
    loaded_design: &'a LoadedDesignInfo,
    loaded_jsons: &'a LoadedJsonDesigns,
) -> Option<&'a [CoilForce]> {
    match scope {
        MountingScope::Csv => loaded_design.forces.as_deref(),
        MountingScope::Json(design_id) => loaded_jsons
            .designs
            .iter()
            .find(|design| design.id == design_id && design.visible)
            .and_then(|design| design.info.forces.as_deref()),
    }
}

/// `(start, end)` of one coil's force arrow, in world/render space: from the coil
/// centroid along the net force, scaled by [`FORCE_ARROW_M_PER_N`]. Both anchor
/// and force are mapped Z-up→render with [`zup_to_render64`] (`MachineRoot` is
/// rotation-only, so the same map transforms a point and a direction).
fn arrow_endpoints(coil: &Coil, net_force_n: [f64; 3]) -> (Vec3, Vec3) {
    let centroid = coil_centroid(coil);
    let start = zup_to_render64(centroid);
    let end = zup_to_render64([
        centroid[0] + FORCE_ARROW_M_PER_N * net_force_n[0],
        centroid[1] + FORCE_ARROW_M_PER_N * net_force_n[1],
        centroid[2] + FORCE_ARROW_M_PER_N * net_force_n[2],
    ]);
    (start, end)
}

/// Mean of a coil's centerline points, in the Z-up metre frame (the anchor the
/// force arrow emanates from). Centerlines are non-empty by construction (closed
/// polylines), matching the assumption `mounting::coil_tips` already relies on.
fn coil_centroid(coil: &Coil) -> [f64; 3] {
    let count = coil.points.len() as f64;
    let sum = coil.points.iter().fold([0.0_f64; 3], |mut acc, point| {
        acc[0] += point[0];
        acc[1] += point[1];
        acc[2] += point[2];
        acc
    });
    [sum[0] / count, sum[1] / count, sum[2] / count]
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbt_clearance_core::coils::Coil;
    use hbt_clearance_core::{CoilForce, Params};

    const LAYOUT: &str = hbt_clearance_core::BANANA_TIP_MOUNTING_LAYOUT;

    /// Ten banana coils `banana_001..banana_010`, each a two-point centerline whose
    /// centroid sits at `x == n` (n = trailing number), so a segment can be traced
    /// back to the coil that produced it.
    fn ten_banana_coils(prefix: &str) -> Vec<Coil> {
        (1..=10)
            .map(|n| {
                let x = n as f64;
                Coil::new(
                    format!("{prefix}banana_{n:03}"),
                    vec![[x, 0.0, 1.0], [x, 0.0, -1.0]],
                )
            })
            .collect()
    }

    /// A force map where coil `i` pushes along +Z with magnitude `i + 1`, so each
    /// segment's length is distinguishable and keyed to the canonical index.
    fn ramp_forces() -> Vec<CoilForce> {
        (0..10)
            .map(|i| CoilForce {
                coil: i,
                net_force_n: [0.0, 0.0, (i + 1) as f64],
            })
            .collect()
    }

    fn eligible_csv(forces: Option<Vec<CoilForce>>) -> LoadedDesignInfo {
        LoadedDesignInfo::csv("design.viewer.json", 10)
            .with_mounting_layout(Some(LAYOUT.to_string()))
            .with_forces(forces)
    }

    fn as_refs(coils: &[Coil]) -> Vec<&Coil> {
        coils.iter().collect()
    }

    #[test]
    fn coil_centroid_is_the_mean_of_points() {
        let coil = Coil::new(
            "b".to_string(),
            vec![[0.0, 0.0, 2.0], [2.0, 4.0, 0.0], [1.0, 2.0, 1.0]],
        );
        assert_eq!(coil_centroid(&coil), [1.0, 2.0, 1.0]);
    }

    #[test]
    fn arrow_endpoints_apply_schematic_scale_and_zup_frame() {
        // Force of 1000 N along +Z (Z-up) → a 0.3 m displacement (3e-4 m/N), which
        // the -pi/2 X rotation maps onto +Y in render space. Proves both the scale
        // (units) and the frame transform.
        let coil = Coil::new("b".to_string(), vec![[1.0, 2.0, 3.0]]);
        let (start, end) = arrow_endpoints(&coil, [0.0, 0.0, 1000.0]);
        let delta = end - start;
        assert!(delta.x.abs() < 1e-5, "no x displacement: {delta:?}");
        assert!(
            (delta.y - 0.3).abs() < 1e-5,
            "+Z(zup)->+Y(render) at scale: {delta:?}"
        );
        assert!(delta.z.abs() < 1e-5, "no z displacement: {delta:?}");
    }

    #[test]
    fn segments_pair_every_eligible_coil_and_gate_on_forces() {
        let coils = ten_banana_coils("");
        let jsons = LoadedJsonDesigns::default();

        // Eligible design carrying a full force map → one segment per coil.
        let eligible = eligible_csv(Some(ramp_forces()));
        let segments = force_arrow_segments(&as_refs(&coils), &eligible, &jsons);
        assert_eq!(segments.len(), 10, "one arrow per banana coil");

        // Eligible but no force map → no arrows.
        let no_forces = eligible_csv(None);
        assert!(
            force_arrow_segments(&as_refs(&coils), &no_forces, &jsons).is_empty(),
            "no force map => no arrows"
        );

        // Force map present but design ineligible (no mounting layout) → no arrows,
        // matching the mounting-strut gate exactly.
        let ineligible =
            LoadedDesignInfo::csv("plain.viewer.json", 10).with_forces(Some(ramp_forces()));
        assert!(
            force_arrow_segments(&as_refs(&coils), &ineligible, &jsons).is_empty(),
            "ineligible design draws no force arrows even with forces present"
        );
    }

    #[test]
    fn segments_pair_by_canonical_index_not_input_order() {
        // Guard BOTH position traps at once: feed the coils reversed AND the forces
        // reversed. Pairing is `find(force.coil == canonical_index)`, so banana_001
        // (canonical index 0) must carry coil-0's force (magnitude 1) regardless of
        // where coil 0 sits in either array. A naive `coils[i]` (unsorted) or
        // `forces[i]` (unsorted) simplification would attach banana_010's force
        // here and fail the magnitude assertion.
        let coils = ten_banana_coils("");
        let reversed: Vec<&Coil> = coils.iter().rev().collect();
        let reversed_forces: Vec<CoilForce> = ramp_forces().into_iter().rev().collect();
        let eligible = eligible_csv(Some(reversed_forces));
        let jsons = LoadedJsonDesigns::default();

        let segments = force_arrow_segments(&reversed, &eligible, &jsons);
        assert_eq!(segments.len(), 10);

        // banana_001: centroid x=1 → start = zup_to_render64([1,0,0]); force coil 0
        // has magnitude 1 → shaft length 3e-4 m (NOT coil 9's magnitude 10 = 3e-3 m).
        let start_b1 = zup_to_render64([1.0, 0.0, 0.0]);
        let (_, end) = segments
            .iter()
            .find(|(start, _)| (*start - start_b1).length() < 1e-5)
            .expect("a segment anchored at banana_001");
        let length = (*end - start_b1).length();
        assert!(
            (length - FORCE_ARROW_M_PER_N as f32).abs() < 1e-6,
            "banana_001 carries coil-0 force (mag 1 => {} m), got {length}",
            FORCE_ARROW_M_PER_N
        );
    }

    /// Ten banana coils whose centroids sit at `x == n + x_offset`, so a design's
    /// arrows can be told apart from another design's by their anchor x.
    fn ten_banana_coils_offset(prefix: &str, x_offset: f64) -> Vec<Coil> {
        (1..=10)
            .map(|n| {
                let x = n as f64 + x_offset;
                Coil::new(
                    format!("{prefix}banana_{n:03}"),
                    vec![[x, 0.0, 1.0], [x, 0.0, -1.0]],
                )
            })
            .collect()
    }

    #[test]
    fn json_scoped_forces_resolve_per_design() {
        // Two JSON designs: only the first carries forces. Its coils (json1:) draw
        // arrows; the second design's coils (json2:) draw none — per-design
        // isolation, forces never leak across scopes. The second design sits far
        // away in x so we can assert it is DESIGN 1 (not 2) that drew, not merely
        // that ten arrows appeared.
        let mut jsons = LoadedJsonDesigns::default();
        jsons.add(
            eligible_csv(Some(ramp_forces())),
            Params::default(),
            hbt_clearance_core::CoilSet::from_coils(ten_banana_coils("")),
            None,
        );
        jsons.add(
            eligible_csv(None),
            Params::default(),
            hbt_clearance_core::CoilSet::from_coils(ten_banana_coils("")),
            None,
        );

        let first: Vec<Coil> = ten_banana_coils("json1:");
        let second: Vec<Coil> = ten_banana_coils_offset("json2:", 100.0);
        let mut all: Vec<&Coil> = first.iter().collect();
        all.extend(second.iter());

        // The global loaded_design is irrelevant for JSON scopes; use a bundled one.
        let bundled = LoadedDesignInfo::bundled_default(20);
        let segments = force_arrow_segments(&all, &bundled, &jsons);
        assert_eq!(
            segments.len(),
            10,
            "only the design carrying forces draws arrows"
        );
        // Every anchor must be design 1's geometry (x∈1..10, so render-space anchor
        // magnitude < ~11), never design 2's far-away coils (x≥101).
        for (start, _) in &segments {
            assert!(
                start.length() < 20.0,
                "arrow anchored on design-2 geometry leaked across scope: {start:?}"
            );
        }
    }
}
