//! Mounting-hardware overlay: the 5 diagonal bars + 5 posts that hold the banana
//! coil tips next to the spools (the "banana-coil tip mounting concept").
//!
//! Geometry is the single source of truth from the study `mounting_bars_viz.py`:
//! each banana coil contributes an upper tip (max-Z centerline point) and a lower
//! tip (min-Z). A bar joins the upper tip of one coil to the lower tip of the
//! partner coil; a post joins the inner-tip crossing pair. We render each as a
//! `Cylinder` between the two tip points, so the overlay is derived entirely from
//! the loaded coil geometry — no external artifact needed. Bars/posts are spawned
//! `ChildOf(MachineRoot)` and use `clip_material` so they inherit the Z-up→Y-up
//! frame and honor the cutaway exactly like the coils.

use crate::materials::{clip_material, ClipMaterial};
use crate::state::{trailing_number, Coils, MachineRoot};
use bevy::prelude::*;
use hbt_clearance_core::coils::{Coil, CoilFamily};

/// Bar/post partner pairs, `(upper-tip coil, lower-tip coil)`, indexed into the
/// ordered banana-coil list. From `mounting_bars_viz.py` (`BAR_PAIRS`/`POST_PAIRS`).
const BAR_PAIRS: [(usize, usize); 5] = [(0, 9), (2, 7), (4, 5), (6, 3), (8, 1)];
const POST_PAIRS: [(usize, usize); 5] = [(9, 8), (7, 0), (5, 2), (3, 4), (1, 6)];

/// The banana configuration this overlay is defined for. Mounting hardware is only
/// meaningful for exactly this many banana coils; other designs are left untouched.
const BANANA_COIL_COUNT: usize = 10;

const BAR_RADIUS_M: f32 = 0.012;
const POST_RADIUS_M: f32 = 0.010;

/// Marker for every spawned bar/post entity (one despawn query, future toggle).
#[derive(Component)]
struct MountingHardware;

pub struct MountingPlugin;

impl Plugin for MountingPlugin {
    fn build(&self, app: &mut App) {
        // Re-derive on every coil change (design load / reload); `Coils::is_changed`
        // is true on first insert and on any mutation.
        app.add_systems(Update, rebuild_mounting_hardware.run_if(coils_changed));
    }
}

fn coils_changed(coils: Option<Res<Coils>>) -> bool {
    coils.map(|c| c.is_changed()).unwrap_or(false)
}

fn rebuild_mounting_hardware(
    mut commands: Commands,
    coils: Res<Coils>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ClipMaterial>>,
    existing: Query<Entity, With<MountingHardware>>,
    root: Query<Entity, With<MachineRoot>>,
) {
    let Ok(root) = root.single() else {
        return;
    };
    for entity in &existing {
        commands.entity(entity).despawn();
    }

    let mut bananas: Vec<&Coil> = coils
        .0
        .iter()
        .filter(|c| c.family() == CoilFamily::Banana)
        .collect();
    // The pair table indexes 0..10; a non-banana design has no defined mounting.
    if bananas.len() != BANANA_COIL_COUNT {
        return;
    }
    // Index by the stable trailing-number id (the repo's cross-artifact
    // correspondence rule, `state::trailing_number`), not raw iteration order, so
    // the pairing stays correct even if a future artifact emits `coils[]` in a
    // different order than the coil numbering.
    bananas.sort_by_key(|c| trailing_number(&c.id));
    let tips: Vec<(Vec3, Vec3)> = bananas.iter().map(|c| coil_tips(c)).collect();

    let bar_mat = materials.add(clip_material(bar_material()));
    let post_mat = materials.add(clip_material(post_material()));
    for &pair in &BAR_PAIRS {
        let (a, b) = strut_endpoints(&tips, pair);
        spawn_strut(
            &mut commands,
            &mut meshes,
            bar_mat.clone(),
            root,
            a,
            b,
            BAR_RADIUS_M,
        );
    }
    for &pair in &POST_PAIRS {
        let (a, b) = strut_endpoints(&tips, pair);
        spawn_strut(
            &mut commands,
            &mut meshes,
            post_mat.clone(),
            root,
            a,
            b,
            POST_RADIUS_M,
        );
    }
}

/// Endpoints of a strut for one `(upper-tip coil, lower-tip coil)` pair: the
/// UPPER tip of the first coil to the LOWER tip of the second — the join the
/// study defines (`mounting_bars_viz.py`: `tips[tc][0] -> tips[bc][1]`).
fn strut_endpoints(tips: &[(Vec3, Vec3)], pair: (usize, usize)) -> (Vec3, Vec3) {
    let (upper_coil, lower_coil) = pair;
    (tips[upper_coil].0, tips[lower_coil].1)
}

/// `(upper tip, lower tip)` of a coil: the centerline points of maximum and
/// minimum Z, in the Z-up metre frame (same frame as `coil.points`).
fn coil_tips(coil: &Coil) -> (Vec3, Vec3) {
    // Coil centerlines are non-empty by construction (closed polylines); the folds
    // below therefore always yield a value.
    let mut upper = coil.points[0];
    let mut lower = coil.points[0];
    for p in &coil.points {
        if p[2] > upper[2] {
            upper = *p;
        }
        if p[2] < lower[2] {
            lower = *p;
        }
    }
    (zup_point(upper), zup_point(lower))
}

fn zup_point(p: [f64; 3]) -> Vec3 {
    Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32)
}

/// Spawn one cylinder strut spanning `a`..`b` (both in the Z-up parent frame), as
/// a `ChildOf(MachineRoot)` so the shared machine rotation + cutaway apply.
fn spawn_strut(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    material: Handle<ClipMaterial>,
    root: Entity,
    a: Vec3,
    b: Vec3,
    radius: f32,
) {
    let axis = b - a;
    let length = axis.length();
    // A degenerate strut (coincident tips) has no orientation; skip rather than emit
    // a NaN rotation. Real banana tips are ~0.2-0.4 m apart, so this never fires in
    // practice — it is a correctness guard, not a fallback path.
    if length <= f32::EPSILON {
        return;
    }
    let mesh = meshes.add(Cylinder::new(radius, length));
    let transform = Transform {
        translation: 0.5 * (a + b),
        rotation: Quat::from_rotation_arc(Vec3::Y, axis / length),
        scale: Vec3::ONE,
    };
    commands.spawn((
        Mesh3d(mesh),
        MeshMaterial3d(material),
        transform,
        Visibility::default(),
        MountingHardware,
        ChildOf(root),
    ));
}

/// Bar look — crimson, matching the study figure legend.
fn bar_material() -> StandardMaterial {
    StandardMaterial {
        base_color: Color::srgb(0.86, 0.08, 0.24),
        metallic: 0.3,
        perceptual_roughness: 0.5,
        ..default()
    }
}

/// Post look — green, matching the study figure legend.
fn post_material() -> StandardMaterial {
    StandardMaterial {
        base_color: Color::srgb(0.11, 0.50, 0.23),
        metallic: 0.3,
        perceptual_roughness: 0.5,
        ..default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coil_tips_pick_extreme_z() {
        let coil = Coil::new(
            "b0".to_string(),
            vec![[1.0, 0.0, 0.13], [0.9, 0.1, -0.10], [0.95, -0.1, 0.02]],
        );
        let (upper, lower) = coil_tips(&coil);
        assert_eq!(upper, Vec3::new(1.0, 0.0, 0.13));
        assert_eq!(lower, Vec3::new(0.9, 0.1, -0.10));
    }

    #[test]
    fn strut_joins_upper_of_first_to_lower_of_second() {
        // tips[i] = (upper_i, lower_i); a strut for pair (0, 9) must join the
        // UPPER tip of coil 0 to the LOWER tip of coil 9 — guards the upper->upper
        // transcription bug that would silently mount the wrong tips.
        let tips: Vec<(Vec3, Vec3)> = (0..10)
            .map(|i| {
                (
                    Vec3::new(i as f32, 0.0, 0.13),
                    Vec3::new(i as f32, 0.0, -0.10),
                )
            })
            .collect();
        let (a, b) = strut_endpoints(&tips, (0, 9));
        assert_eq!(a, tips[0].0, "start = upper tip of coil 0");
        assert_eq!(b, tips[9].1, "end = lower tip of coil 9");
        assert_ne!(
            b, tips[9].0,
            "end must be the LOWER, not upper, tip of coil 9"
        );
    }

    #[test]
    fn pair_tables_cover_all_ten_coils_once() {
        // Every banana coil must be referenced, so no tip is left unmounted and none
        // is double-mounted within a table.
        let mut bar_refs: Vec<usize> = BAR_PAIRS.iter().flat_map(|&(a, b)| [a, b]).collect();
        bar_refs.sort_unstable();
        assert_eq!(bar_refs, (0..10).collect::<Vec<_>>());
        let mut post_refs: Vec<usize> = POST_PAIRS.iter().flat_map(|&(a, b)| [a, b]).collect();
        post_refs.sort_unstable();
        assert_eq!(post_refs, (0..10).collect::<Vec<_>>());
    }
}
