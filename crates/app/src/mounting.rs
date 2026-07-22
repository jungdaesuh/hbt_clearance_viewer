//! Mounting-hardware overlay: the 5 diagonal bars + 5 posts that hold the banana
//! coil tips next to the spools (the "banana-coil tip mounting concept").
//!
//! The preserved design-study topology uses each banana coil's upper tip (max-Z
//! centerline point) and lower tip (min-Z). A bar joins the upper tip of one coil
//! to the lower tip of the partner coil; a post joins the inner-tip crossing pair.
//! We render each as a
//! `Cylinder` between the two tip points, so the overlay is derived entirely from
//! the loaded coil geometry — no external artifact needed. Bars/posts are spawned
//! `ChildOf(MachineRoot)` and use `clip_material` so they inherit the Z-up→Y-up
//! frame and honor the cutaway exactly like the coils.

use crate::coils::point_to_vec3;
use crate::materials::{clip_material, ClipMaterial};
use crate::state::{
    split_scene_coil_id, trailing_number, Coils, CoilsChanged, LoadedDesignId, LoadedDesignInfo,
    LoadedJsonDesigns, MachineRoot,
};
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use hbt_clearance_core::coils::{Coil, CoilFamily};

/// Bar/post partner pairs, `(upper-tip coil, lower-tip coil)`, indexed into the
/// ordered banana-coil list, preserved from the mounting design study.
const BAR_PAIRS: [(usize, usize); 5] = [(0, 9), (2, 7), (4, 5), (6, 3), (8, 1)];
const POST_PAIRS: [(usize, usize); 5] = [(9, 8), (7, 0), (5, 2), (3, 4), (1, 6)];

/// The banana configuration this overlay is defined for. Mounting hardware is only
/// meaningful for exactly this many banana coils; other designs are left untouched.
/// Sourced from the core SSOT so the schema's force-map validation (exactly this
/// many entries, bijective onto `0..COUNT`) and this overlay's coil pairing can
/// never disagree on "ten". (Distinct from `boozer_decode`'s banana count, whose
/// authority is the optimization profile, not the viewer overlay.)
const BANANA_COIL_COUNT: usize = hbt_clearance_core::BANANA_TIP_MOUNTING_COIL_COUNT;

// SCHEMATIC display radii ONLY — deliberately thin so a strut reads as an
// indicative rod, never as a hardware cross-section. These are NOT sourced from a
// bar spec (the design study used dimensionless lines, and the real bar section is
// unspecified in this repo; the banana channel a bar must clear
// is a ~46 mm Type-KK section, several times these). They carry NO clearance meaning
// and must never be fed into an interference/keepout computation — the struts are a
// visual overlay, so no clearance may be eyeballed against their fabricated surface.
const BAR_RADIUS_M: f32 = 0.006;
const POST_RADIUS_M: f32 = 0.005;

/// Marker for every spawned bar/post entity (one despawn query, future toggle).
#[derive(Component)]
struct MountingHardware;

pub struct MountingPlugin;

impl Plugin for MountingPlugin {
    fn build(&self, app: &mut App) {
        // Rebuild in lockstep with the coils themselves: same trigger `coils.rs`
        // uses, so mounting hardware never reflects a coil set the meshes don't.
        app.add_systems(Update, rebuild_mounting_hardware.run_if(needs_rebuild));
    }
}

/// Rebuild on the first frame the coils exist and whenever they change — the same
/// `Coils::is_added() || CoilsChanged` signal `coils::needs_rebuild` keys off, so
/// the overlay and the coil meshes rebuild on exactly the same frames.
fn needs_rebuild(coils: Res<Coils>, mut changed: MessageReader<CoilsChanged>) -> bool {
    coils.is_added() || changed.read().count() > 0
}

#[derive(SystemParam)]
struct MountingSources<'w> {
    coils: Res<'w, Coils>,
    loaded_design: Res<'w, LoadedDesignInfo>,
    loaded_jsons: Res<'w, LoadedJsonDesigns>,
}

fn rebuild_mounting_hardware(
    mut commands: Commands,
    sources: MountingSources,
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

    let bananas: Vec<&Coil> = sources
        .coils
        .0
        .iter()
        .filter(|c| c.family() == CoilFamily::Banana)
        .collect();
    let eligible_tip_sets: Vec<Vec<(Vec3, Vec3)>> = mounting_tip_sets(&bananas)
        .into_iter()
        .filter_map(|(scope, tips)| {
            mounting_source_is_eligible(scope, &sources.loaded_design, &sources.loaded_jsons)
                .then_some(tips)
        })
        .collect();
    if eligible_tip_sets.is_empty() {
        return;
    }

    let bar_mat = materials.add(clip_material(bar_material()));
    let post_mat = materials.add(clip_material(post_material()));
    for tips in eligible_tip_sets {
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
}

/// The banana coils in canonical order — index `i` is the coil whose
/// `trailing_number == i + 1`. `None` unless there are exactly the
/// [`BANANA_COIL_COUNT`] the pair tables index, covering 1..=10 once each.
///
/// Callers first group coils by source design, then independently check that
/// design's typed mounting capability. Reached through [`banana_scope_groups`],
/// which both the mounting struts and the force-arrow overlay consume, so both
/// pair coils to the canonical index identically.
fn ordered_bananas<'a>(bananas: &[&'a Coil]) -> Option<Vec<&'a Coil>> {
    if bananas.len() != BANANA_COIL_COUNT {
        return None;
    }
    let mut ordered: Vec<(usize, &Coil)> = bananas
        .iter()
        .map(|&coil| {
            let (_, number) = mounting_identity(&coil.id)?;
            Some((number, coil))
        })
        .collect::<Option<_>>()?;
    ordered.sort_by_key(|(number, _)| *number);
    if !ordered
        .iter()
        .enumerate()
        .all(|(index, (number, _))| *number == index + 1)
    {
        return None;
    }
    Some(ordered.into_iter().map(|(_, coil)| coil).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MountingScope {
    Csv,
    Json(LoadedDesignId),
}

fn mounting_identity(id: &str) -> Option<(MountingScope, usize)> {
    let (scope, local_id) = mounting_scope(id);
    let number = usize::try_from(trailing_number(local_id)?).ok()?;
    (1..=BANANA_COIL_COUNT)
        .contains(&number)
        .then_some((scope, number))
}

fn mounting_scope(id: &str) -> (MountingScope, &str) {
    match split_scene_coil_id(id) {
        Some((design_id, local_id)) => (MountingScope::Json(design_id), local_id),
        None => (MountingScope::Csv, id),
    }
}

/// Group bananas by their source design (scope), each group in canonical
/// ten-coil order; groups that are not a complete canonical ten are dropped, so
/// struts and force arrows never connect coils across different designs. Shared
/// by the mounting-strut and force-arrow overlays.
pub(crate) fn banana_scope_groups<'a>(bananas: &[&'a Coil]) -> Vec<(MountingScope, Vec<&'a Coil>)> {
    let mut groups: Vec<(MountingScope, Vec<&'a Coil>)> = Vec::new();
    for &coil in bananas {
        let (scope, _) = mounting_scope(&coil.id);
        if let Some((_, coils)) = groups.iter_mut().find(|(candidate, _)| *candidate == scope) {
            coils.push(coil);
        } else {
            groups.push((scope, vec![coil]));
        }
    }
    groups
        .into_iter()
        .filter_map(|(scope, coils)| ordered_bananas(&coils).map(|ordered| (scope, ordered)))
        .collect()
}

fn mounting_tip_sets(bananas: &[&Coil]) -> Vec<(MountingScope, Vec<(Vec3, Vec3)>)> {
    banana_scope_groups(bananas)
        .into_iter()
        .map(|(scope, coils)| (scope, coils.iter().map(|&coil| coil_tips(coil)).collect()))
        .collect()
}

pub(crate) fn mounting_source_is_eligible(
    scope: MountingScope,
    loaded_design: &LoadedDesignInfo,
    loaded_jsons: &LoadedJsonDesigns,
) -> bool {
    match scope {
        MountingScope::Csv => {
            loaded_jsons.is_empty() && loaded_design.supports_banana_tip_mounting()
        }
        MountingScope::Json(design_id) => loaded_jsons
            .designs
            .iter()
            .find(|design| design.id == design_id && design.visible)
            .is_some_and(|design| design.info.supports_banana_tip_mounting()),
    }
}

/// Endpoints of a strut for one `(upper-tip coil, lower-tip coil)` pair: the
/// UPPER tip of the first coil to the LOWER tip of the second — the join the
/// preserved design-study topology defines.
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
    (point_to_vec3(upper), point_to_vec3(lower))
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

    fn ten_banana_coils(id_prefix: &str) -> Vec<Coil> {
        (1..=BANANA_COIL_COUNT)
            .map(|n| {
                let x = n as f64;
                Coil::new(
                    format!("{id_prefix}banana_{n:03}"),
                    vec![[x, 0.0, 1.0], [x, 0.0, -1.0]],
                )
            })
            .collect()
    }

    fn ten_numbered_csv_coils() -> Vec<Coil> {
        (1..=BANANA_COIL_COUNT)
            .map(|n| {
                Coil::new(
                    n.to_string(),
                    vec![[n as f64, 0.0, 1.0], [n as f64, 0.0, -1.0]],
                )
            })
            .collect()
    }

    fn eligible_info(source_name: &str) -> LoadedDesignInfo {
        LoadedDesignInfo::csv(source_name, BANANA_COIL_COUNT).with_mounting_layout(Some(
            hbt_clearance_core::BANANA_TIP_MOUNTING_LAYOUT.to_string(),
        ))
    }

    fn mounting_test_app(info: LoadedDesignInfo, coils: Vec<Coil>) -> App {
        mounting_test_app_with_jsons(info, coils, LoadedJsonDesigns::default())
    }

    fn mounting_test_app_with_jsons(
        info: LoadedDesignInfo,
        coils: Vec<Coil>,
        loaded_jsons: LoadedJsonDesigns,
    ) -> App {
        let mut app = App::new();
        app.add_message::<CoilsChanged>()
            .insert_resource(Coils(hbt_clearance_core::CoilSet::from_coils(coils)))
            .insert_resource(info)
            .insert_resource(loaded_jsons)
            .insert_resource(Assets::<Mesh>::default())
            .insert_resource(Assets::<ClipMaterial>::default())
            .add_plugins(MountingPlugin);
        app.world_mut().spawn(MachineRoot);
        app
    }

    fn mounting_entity_count(app: &mut App) -> usize {
        app.update();
        let world = app.world_mut();
        let mut query = world.query_filtered::<Entity, With<MountingHardware>>();
        query.iter(world).count()
    }

    #[test]
    fn mounting_requires_explicit_single_design_provenance() {
        let mut bundled = mounting_test_app(
            LoadedDesignInfo::bundled_default(BANANA_COIL_COUNT),
            ten_banana_coils(""),
        );
        assert_eq!(
            mounting_entity_count(&mut bundled),
            0,
            "the bundled ten-coil reference scene must not acquire mounting hardware"
        );

        let mut unrelated = mounting_test_app(
            LoadedDesignInfo::csv("unrelated.csv", BANANA_COIL_COUNT),
            ten_numbered_csv_coils(),
        );
        assert_eq!(
            mounting_entity_count(&mut unrelated),
            0,
            "an unrelated external ten-coil design has no mounting provenance"
        );

        let all_coils = ten_banana_coils("");
        let (first_five, second_five) = all_coils.split_at(5);
        let mut jsons = LoadedJsonDesigns::default();
        jsons.add(
            eligible_info("first-half.viewer.json"),
            hbt_clearance_core::Params::default(),
            hbt_clearance_core::CoilSet::from_coils(first_five.to_vec()),
            None,
        );
        jsons.add(
            eligible_info("second-half.viewer.json"),
            hbt_clearance_core::Params::default(),
            hbt_clearance_core::CoilSet::from_coils(second_five.to_vec()),
            None,
        );
        let aggregate = jsons.visible_coils().iter().cloned().collect();
        let mut split_across_designs = mounting_test_app_with_jsons(
            LoadedDesignInfo::csv("aggregate", BANANA_COIL_COUNT),
            aggregate,
            jsons,
        );
        assert_eq!(
            mounting_entity_count(&mut split_across_designs),
            0,
            "mounting must never connect coils belonging to different JSON designs"
        );

        let mut canonical = mounting_test_app(
            eligible_info("ten-banana-design.csv"),
            ten_numbered_csv_coils(),
        );
        assert_eq!(
            mounting_entity_count(&mut canonical),
            BAR_PAIRS.len() + POST_PAIRS.len(),
            "an explicitly eligible ten-banana design renders all five bars and five posts"
        );

        let mut jsons = LoadedJsonDesigns::default();
        jsons.add(
            eligible_info("eligible.viewer.json"),
            hbt_clearance_core::Params::default(),
            hbt_clearance_core::CoilSet::default(),
            None,
        );
        let mut eligible_json = mounting_test_app_with_jsons(
            LoadedDesignInfo::csv("unrelated-last-load", BANANA_COIL_COUNT),
            ten_banana_coils("json1:"),
            jsons,
        );
        assert_eq!(
            mounting_entity_count(&mut eligible_json),
            10,
            "JSON eligibility comes from the scoped design, not last-loaded global provenance"
        );

        let mut jsons = LoadedJsonDesigns::default();
        jsons.add(
            LoadedDesignInfo::csv("unrelated.viewer.json", BANANA_COIL_COUNT),
            hbt_clearance_core::Params::default(),
            hbt_clearance_core::CoilSet::default(),
            None,
        );
        let mut unrelated_json = mounting_test_app_with_jsons(
            eligible_info("eligible-last-load"),
            ten_banana_coils("json1:"),
            jsons,
        );
        assert_eq!(
            mounting_entity_count(&mut unrelated_json),
            0,
            "global eligibility cannot authorize an unrelated scoped JSON design"
        );

        let mut jsons = LoadedJsonDesigns::default();
        jsons.add(
            eligible_info("eligible.viewer.json"),
            hbt_clearance_core::Params::default(),
            hbt_clearance_core::CoilSet::from_coils(ten_banana_coils("")),
            None,
        );
        jsons.add(
            LoadedDesignInfo::csv("additional-unrelated.viewer.json", 1),
            hbt_clearance_core::Params::default(),
            hbt_clearance_core::CoilSet::from_coils(vec![Coil::new(
                "banana_001".to_string(),
                vec![[20.0, 0.0, 1.0], [20.0, 0.0, -1.0]],
            )]),
            None,
        );
        let aggregate = jsons.visible_coils().iter().cloned().collect();
        let mut eligible_plus_unrelated =
            mounting_test_app_with_jsons(LoadedDesignInfo::csv("aggregate", 11), aggregate, jsons);
        assert_eq!(
            mounting_entity_count(&mut eligible_plus_unrelated),
            10,
            "an additional visible design must not suppress an eligible design's mounting"
        );

        let mut jsons = LoadedJsonDesigns::default();
        for name in ["first.viewer.json", "second.viewer.json"] {
            jsons.add(
                eligible_info(name),
                hbt_clearance_core::Params::default(),
                hbt_clearance_core::CoilSet::from_coils(ten_banana_coils("")),
                None,
            );
        }
        let aggregate = jsons.visible_coils().iter().cloned().collect();
        let mut two_eligible =
            mounting_test_app_with_jsons(LoadedDesignInfo::csv("aggregate", 20), aggregate, jsons);
        assert_eq!(
            mounting_entity_count(&mut two_eligible),
            20,
            "each eligible visible design receives its own ten mounting struts"
        );
    }

    #[test]
    fn mounting_plugin_tracks_real_to_bundled_to_real_transitions() {
        let mut app =
            mounting_test_app(eligible_info("ten-banana-design.csv"), ten_banana_coils(""));
        assert_eq!(mounting_entity_count(&mut app), 10);

        app.insert_resource(LoadedDesignInfo::bundled_default(BANANA_COIL_COUNT));
        app.world_mut().write_message(CoilsChanged);
        assert_eq!(
            mounting_entity_count(&mut app),
            0,
            "returning to the bundled scene despawns existing mounting hardware"
        );

        app.insert_resource(eligible_info("ten-banana-design.csv"));
        app.world_mut().write_message(CoilsChanged);
        assert_eq!(
            mounting_entity_count(&mut app),
            10,
            "loading the canonical design again restores mounting hardware"
        );
    }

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
    fn pairing_is_canonical_under_shuffled_input() {
        // The pairing must key off coil identity (trailing-number id), not input
        // array order. Build banana_001..banana_010, each tagged in x by its number,
        // feed them in REVERSED order, and assert the canonical order is recovered —
        // this is the regression a deleted `.sort_by_key` would slip past the other
        // tests (which hand-build an already-ordered `tips`).
        let coils = ten_banana_coils("");
        let shuffled: Vec<&Coil> = coils.iter().rev().collect();

        let ordered = ordered_bananas(&shuffled).expect("exactly ten bananas");
        let tips: Vec<(Vec3, Vec3)> = ordered.iter().map(|&coil| coil_tips(coil)).collect();
        // Canonical: index 0 is banana_001 (x=1), index 9 is banana_010 (x=10),
        // regardless of the reversed input order.
        assert_eq!(tips[0].0.x, 1.0, "canonical index 0 must be banana_001");
        assert_eq!(tips[9].0.x, 10.0, "canonical index 9 must be banana_010");
        assert_ne!(
            tips[0].0.x, 10.0,
            "unsorted input would leave banana_010 at index 0"
        );
        // And the first bar, pair (0,9), joins banana_001's upper tip to banana_010's
        // lower tip — the physical join, invariant to input order.
        let (a, b) = strut_endpoints(&tips, BAR_PAIRS[0]);
        assert_eq!(a, tips[0].0, "bar start = upper tip of banana_001");
        assert_eq!(b, tips[9].1, "bar end = lower tip of banana_010");
        assert!(b.z < 0.0, "banana_010 lower tip has min z");
    }

    #[test]
    fn ordered_bananas_requires_exactly_ten_bananas() {
        // The pair tables index 0..10; any other count has no defined mounting.
        let nine: Vec<Coil> = (1..=9)
            .map(|n| {
                Coil::new(
                    format!("banana_{n:03}"),
                    vec![[0.0, 0.0, 1.0], [0.0, 0.0, -1.0]],
                )
            })
            .collect();
        let refs: Vec<&Coil> = nine.iter().collect();
        assert!(
            ordered_bananas(&refs).is_none(),
            "nine bananas: no mounting"
        );
        assert!(ordered_bananas(&[]).is_none(), "empty: no mounting");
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
