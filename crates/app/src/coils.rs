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
//! Meshes are built for every LOADED coil, not just the shown ones, and
//! [`rebuild_coils`] keeps the ones whose inputs have not moved: showing or hiding a
//! design is a `Visibility` flip in [`apply_view`], never a re-mesh. The sweeps that
//! do run are handed to the async pool ([`CoilBuildQueue`]) and committed by a later
//! frame, so a newly loaded design fills in while the window keeps drawing rather
//! than freezing it. What is *drawn*
//! is therefore the intersection of three independent rules — the owning design is
//! shown, the geometry kind is active in the current view, and hit-isolation (if
//! engaged) admits the coil — all resolved in one place by [`coil_visible`].
//!
//! Lengths are in metres (the core/geom contract). Colours are sRGB hex, matching
//! the HTML palette byte-for-byte.

use bevy::asset::RenderAssetUsages;
use bevy::ecs::system::SystemParam;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::tasks::{block_on, AsyncComputeTaskPool, Task};

use hbt_clearance_core::geom;
use hbt_clearance_core::{
    coil_frames, parting_rings, Coil, CoilFamily, CoilPairSeverity, CoilSet, Params, SectionShape,
    Status, MEASURED,
};

use crate::coil_pairs::{CoilPairKey, CoilPairRow, CoilPairView, FocusedCoilPair, HoveredCoilPair};
use crate::materials::{clip_material, ClipMaterial};
use crate::orient::AidGizmos;
use crate::palette::Severity;
use crate::scene::gap_ramp_color;
use crate::state::{
    coil_id_for_solid, hit_coil_ids, AppParams, Clearance, CoilDisplayInputs, CoilKind,
    CoilSolidTag, CoilTag, Coils, CoilsChanged, ColorMode, DimNonOverlapping, HardwareContacts,
    LoadedJsonDesigns, MachineRoot, ViewMode, ViolationFilter,
};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Spawns the coil tubes + frames under `MachineRoot`, keeps their visibility and
/// colour in sync with `ViewMode`/`ColorMode`, and draws the active pair callout.
pub struct CoilsPlugin;

impl Plugin for CoilsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PartingSeams>();
        app.init_resource::<CoilBuildQueue>();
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

/// Rebuild on the first frame the coils exist, whenever they change, and on every
/// frame a display build is still in flight — [`rebuild_coils`] both enqueues and
/// drains the build queue, so it has to keep being ticked until that queue settles.
fn needs_rebuild(
    coils: Res<Coils>,
    mut changed: MessageReader<CoilsChanged>,
    queue: Res<CoilBuildQueue>,
) -> bool {
    // Read the messages unconditionally. `||` short-circuits, so putting the queue
    // test first would leave changes unread while a build runs and then fire a
    // redundant pass for them once it drains.
    let inputs_moved = coils.is_added() || changed.read().count() > 0;
    inputs_moved || !queue.is_idle()
}

/// `apply_view` runs when the view mode changes, a design is shown/hidden/removed,
/// freshly rebuilt coils appear, or hit-isolation could change which coils are shown
/// (the isolate toggle flips or a new contact report lands).
fn view_dirty(
    mode: Res<ViewMode>,
    filter: Res<ViolationFilter>,
    hardware: Res<HardwareContacts>,
    designs: Res<LoadedJsonDesigns>,
    fresh: Query<(), Added<CoilTag>>,
) -> bool {
    mode.is_changed()
        || filter.is_changed()
        || hardware.is_changed()
        || designs.is_changed()
        || !fresh.is_empty()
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
///
/// Smooth shading is right for a surface that really is curved everywhere — the
/// round conductor tube, a flux surface, a shell segment. A sweep with real edges
/// takes [`to_bevy_mesh_edge_split`] instead.
pub(crate) fn to_bevy_mesh(src: geom::Mesh) -> Mesh {
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, src.positions)
    .with_inserted_indices(Indices::U32(src.indices))
    .with_computed_normals()
}

/// [`to_bevy_mesh`] for a sweep whose profile has corners (the as-built pack /
/// U-channel and its clamps): the same triangles, but a shared vertex is split
/// wherever the faces meeting there turn by more than [`SHARP_EDGE_DEG`], so each
/// side of a corner carries its own normal. Curved runs — along the sweep, around
/// the section's fillets — keep their shared vertices and stay smooth.
///
/// `geom::sweep_closed_profile` shares each profile vertex between the two faces
/// that meet at a corner, so smooth normals average a 90° edge into a gradient and
/// the 9000-lux key light rakes it as grey specular bands along the sweep.
/// Render-only: the clearance audit reads core trimeshes
/// (`scene::build_cached_audit`), never these.
pub(crate) fn to_bevy_mesh_edge_split(src: geom::Mesh) -> Mesh {
    let (positions, normals, indices) = split_sharp_edges(&src.positions, &src.indices);
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_indices(Indices::U32(indices))
}

/// How far two faces sharing a vertex may turn before the vertex is split and the
/// edge between them renders hard.
///
/// Along the sweep the choice is easy: a 1024-station coil turns ~0.4° per ring, so
/// that direction never splits at any plausible threshold. Around the section it is
/// a judgement call — the measured outline is curvature-adaptively decimated (mean
/// segment ~0.79 mm, median chord ~0.62 mm; the pitch is not uniform), and its turn
/// per segment is a continuum from 0° up to ~90° with no gap
/// between "fillet" and "corner" to drop a threshold into (measured over the shipped
/// profile: of the ~32% of outline corners that turn measurably at all, about a fifth
/// pass 40°). 40° reads the channel's stepped corners as hard — they turn 70-90° at
/// the end stations and ~55° at mid-span, where the scan rounds them most — while
/// leaving the rounded runs shared and smooth. The cost stays bounded: the shipped
/// assembly sweep goes from 26.7k shared vertices to 33.0k (1.23×), against the ~6×
/// de-indexing every triangle would cost.
///
/// An internally-owned rendering decision, not a knob.
const SHARP_EDGE_DEG: f32 = 40.0;

/// Duplicate every vertex whose incident faces fall into more than one smoothing
/// group — faces within [`SHARP_EDGE_DEG`] of each other — and give each copy the
/// area-weighted mean normal of its own group. (Bevy's own smooth path,
/// `with_computed_normals`, weights by corner angle instead, so shared runs shade
/// fractionally differently from the un-split builder; the intended visible change
/// is the corners.) Returns `(positions, normals, indices)`; `indices` is the input stream re-pointed at the split vertices, so
/// the triangle set is unchanged and only the normals (and vertex count) move.
///
/// Splitting only at real corners is what keeps this affordable: de-indexing every
/// triangle instead would cost six vertices per shared one (~29 MB of buffer per
/// measured 1024-station coil, against ~10 MB today), and would facet the smooth
/// sweep direction as well.
fn split_sharp_edges(
    positions: &[[f32; 3]],
    indices: &[u32],
) -> (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<u32>) {
    let cos_limit = SHARP_EDGE_DEG.to_radians().cos();
    // One output vertex per (input vertex, smoothing group). A vertex's groups form
    // an intrusive chain — `first_group[v]` into `next_group` — so grouping costs no
    // per-vertex allocation; chains are 1-3 long on a swept solid.
    let mut first_group = vec![u32::MAX; positions.len()];
    let mut next_group: Vec<u32> = Vec::new();
    let mut group_dir: Vec<Vec3> = Vec::new();
    let mut out_positions: Vec<[f32; 3]> = Vec::with_capacity(positions.len());
    let mut normal_sum: Vec<Vec3> = Vec::with_capacity(positions.len());
    let mut out_indices: Vec<u32> = Vec::with_capacity(indices.len());

    for triangle in indices.chunks_exact(3) {
        let corner = |k: usize| Vec3::from_array(positions[triangle[k] as usize]);
        // Length 2·area, so the mean below weights each face by how much surface it
        // contributes; a degenerate face has no direction and joins any group.
        let weighted = (corner(1) - corner(0)).cross(corner(2) - corner(0));
        let direction = weighted.try_normalize();
        for &vertex in triangle {
            let vertex = vertex as usize;
            let mut group = first_group[vertex];
            while group != u32::MAX {
                let smooth = direction
                    .is_none_or(|direction| group_dir[group as usize].dot(direction) >= cos_limit);
                if smooth {
                    break;
                }
                group = next_group[group as usize];
            }
            if group == u32::MAX {
                group = out_positions.len() as u32;
                out_positions.push(positions[vertex]);
                normal_sum.push(Vec3::ZERO);
                group_dir.push(direction.unwrap_or(Vec3::Z));
                next_group.push(first_group[vertex]);
                first_group[vertex] = group;
            }
            normal_sum[group as usize] += weighted;
            out_indices.push(group);
        }
    }

    let normals = normal_sum
        .into_iter()
        .map(|sum| sum.try_normalize().unwrap_or(Vec3::Z).to_array())
        .collect();
    (out_positions, normals, out_indices)
}

// --- rebuild ---------------------------------------------------------------

/// One coil's display build, running on the async pool.
struct PendingCoilBuild {
    /// The inputs this task is building from. Its result is committed only while
    /// [`LoadedJsonDesigns::display_coils`] still asks for exactly these, so a build
    /// the scene has already moved past is dropped instead of drawn.
    /// Shared with the running task rather than cloned for each, so enqueuing a
    /// coil copies its centerline once.
    inputs: Arc<CoilDisplayInputs>,
    task: Task<CoilGeometry>,
}

/// The per-coil display builds currently in flight.
///
/// Keyed by coil id, so a coil has at most one build outstanding by construction. A
/// coil whose inputs move mid-build is left to finish, its result then discarded and
/// the coil re-enqueued at what it now is. Cancelling instead would not actually
/// save the work: `build_coil_geometry` has no await points, so a task that has
/// started runs to completion whether or not its `Task` handle still exists —
/// dropping the handle would only lose the ability to observe that it has.
#[derive(Resource, Default)]
pub(crate) struct CoilBuildQueue(HashMap<String, PendingCoilBuild>);

impl CoilBuildQueue {
    /// No display build is outstanding, so the spawned coil entities are the whole
    /// scene rather than a prefix of it.
    ///
    /// Read by the camera's one-shot fit ([`crate::camera`]) and the headless
    /// screenshot ([`crate::build_app`]), both of which would otherwise frame or
    /// capture a half-built machine now that coils arrive over several frames.
    pub(crate) fn is_idle(&self) -> bool {
        self.0.is_empty()
    }

    /// How many coils are mid-build. Only this module's tests need the count;
    /// everything in the app asks the yes/no question [`Self::is_idle`] answers.
    #[cfg(test)]
    pub(crate) fn pending(&self) -> usize {
        self.0.len()
    }

    /// A queue holding one build that never finishes, so a test of something that
    /// gates on [`Self::is_idle`] can hold the display mid-build without running —
    /// or having to out-wait — a real sweep. The task is cancelled when the queue
    /// is dropped at the end of the test.
    #[cfg(test)]
    pub(crate) fn stuck_for_test() -> Self {
        init_display_build_pool();
        let mut queue = Self::default();
        queue.0.insert(
            "test:building".to_string(),
            PendingCoilBuild {
                inputs: Arc::new(CoilDisplayInputs {
                    coil: Coil::new(
                        "test:building".to_string(),
                        vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
                    ),
                    params: Params::default(),
                }),
                task: AsyncComputeTaskPool::get().spawn(std::future::pending::<CoilGeometry>()),
            },
        );
        queue
    }
}

/// Initialise the pool [`rebuild_coils`] builds on. The real app gets it from
/// Bevy's `TaskPoolPlugin`; a test `App` has no plugins, so it has to be created
/// here or `AsyncComputeTaskPool::get()` panics. Global and idempotent.
#[cfg(test)]
pub(crate) fn init_display_build_pool() {
    AsyncComputeTaskPool::get_or_init(|| {
        bevy::tasks::TaskPoolBuilder::default()
            .num_threads(2)
            .thread_name("coil-display-test".to_string())
            .build()
    });
}

/// Step `app` until the coil display has settled: nothing left to trigger a
/// rebuild, no build in flight, and the `Added<CoilTag>` passes that follow the last
/// commit have run.
///
/// The display is asynchronous, so a fixed number of `update()` calls no longer says
/// anything about whether the meshes a test is about to assert on exist. Nor is an
/// empty build queue on its own enough: a caller that has just dropped a file has
/// not reached the enqueue yet — the drop handler ingests on one frame and
/// `rebuild_coils` enqueues on the next — so a helper watching only the queue can
/// count its idle frames through that gap and return having done nothing at all.
///
/// So it waits on BOTH halves of the trigger: an outstanding `CoilsChanged` (work
/// announced but not yet started) and a non-empty queue (work started but not yet
/// finished). Only when neither has been true for [`IDLE_FRAMES`] consecutive frames
/// is the display actually quiet. Three frames because a commit reaches `apply_view`
/// through the FOLLOWING frame's `Added<CoilTag>`; two is the true minimum and the
/// third is deliberate slack.
///
/// Returns whether the pipeline was ever seen with work outstanding. A caller whose
/// change MUST re-mesh something should go through
/// [`settle_display_expecting_build`] instead of discarding that: waiting on a
/// trigger can only observe work that has been ANNOUNCED, so if some future change
/// makes design ingest span frames the way the sweep now does, this would settle
/// through the gap and every assertion after it would pass vacuously.
#[cfg(test)]
pub(crate) fn settle_display(app: &mut App) -> bool {
    /// A headless `update()` costs microseconds while even the small 64-point
    /// measured-section fixture sweeps in ~17.6 ms (instrumented), so the wait has to
    /// be on the clock: a frame budget spins through hundreds of updates before the
    /// first build could possibly land. Bounded only so a regression that stops the
    /// queue draining fails by name instead of hanging the suite; a settling app
    /// never approaches it.
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
    const IDLE_FRAMES: usize = 3;

    let deadline = std::time::Instant::now() + TIMEOUT;
    let mut idle = 0;
    let mut observed_work = false;
    while idle < IDLE_FRAMES {
        app.update();
        let world = app.world();
        let building = !world.resource::<CoilBuildQueue>().is_idle();
        // `Messages` keeps a message readable for two frames, which is exactly the
        // window `rebuild_coils` has to pick it up in.
        let announced = !world.resource::<Messages<CoilsChanged>>().is_empty();
        if building || announced {
            idle = 0;
            observed_work = true;
            assert!(
                std::time::Instant::now() < deadline,
                "the coil display never settled within {TIMEOUT:?}"
            );
            if building {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        } else {
            idle += 1;
        }
    }
    observed_work
}

/// [`settle_display`] for a caller whose change must produce a display build —
/// loading a design, moving a section. Fails loudly if the pipeline never woke,
/// rather than letting every assertion that follows pass against a scene nothing
/// ever built.
#[cfg(test)]
pub(crate) fn settle_display_expecting_build(app: &mut App) {
    assert!(
        settle_display(app),
        "the display settled without ever having work to do: the change this test \
         makes was supposed to re-mesh something, so everything asserted after this \
         point would be vacuous"
    );
}

/// Bring the spawned coil meshes in line with the loaded coils: despawn the ones no
/// coil asks for any more, sweep the ones that are new or whose inputs moved, and
/// leave every other coil's tube + pack exactly as they are — same entities, same
/// mesh handles, same materials. Reuse is decided by comparing the whole
/// [`CoilDisplayInputs`] the meshes were built from against the one
/// [`LoadedJsonDesigns::display_coils`] now asks for, so a change that reaches the
/// swept geometry always rebuilds and nothing else does. Showing or hiding a design
/// moves no inputs, so it does no mesh work at all.
///
/// The sweep itself does not happen here. Each rebuilding coil is handed to the
/// async pool ([`CoilBuildQueue`]) and its meshes are committed by a later run of
/// this same system, once the build finishes: on native, ~42 ms of sweep + clash
/// probe per measured-section coil never blocks the schedule, so the window keeps
/// drawing and responding while a freshly loaded design fills in over a few frames
/// (measured on the ten-coil shipping scene: this system costs 0.07 ms on the frame
/// that enqueues and 0.11 ms on the frame that commits all ten, against 170 ms when
/// it swept them itself). Until a coil's replacement lands it keeps the meshes it
/// already had, so re-sweeping an existing coil never blinks a hole in the machine.
///
/// Two things that claim does NOT cover. On wasm32 `Task::wrap_future` is
/// `spawn_local`, so a "task" is a main-thread microtask and the work still lands on
/// the browser's main thread — correct, but not concurrent. And the pool is shared
/// with the swept-solid report job (`scene::start_report_job`), which Bevy sizes at
/// a quarter of the cores, clamped to [1, 4]: on a machine with 7 cores or fewer
/// that is a single thread, the report job is spawned from `PreUpdate` and so gets
/// it first, and the display builds queue behind its ~0.6 s. There the trade is a
/// longer wait for the first coil in exchange for a schedule that never stalls.
///
/// The display source is every loaded coil, hidden designs included; a hidden coil
/// spawns already `Hidden` so it never flashes for the frame before [`apply_view`]
/// takes ownership of its visibility. Each coil is swept — and its clash verdict
/// resolved — at ITS OWN design's `Params` (the resolution `scene::start_report_job`
/// audits under; path-less CSV coils fall back to `AppParams`), so a multi-design
/// scene draws each design at the section it declares and the display's verdict
/// probes share the audit's cache keys. Freshly spawned entities are picked up by the
/// `Added<CoilTag>` run conditions next frame, which drives the view + colour passes.
///
/// The pass repeats every frame until the queue drains, so while a design is
/// building it re-derives `wanted` — one clone of each loaded coil's centerline and
/// params — per frame. That is ~60 kB a frame for the ten-coil shipping scene, for
/// the handful of frames a build window lasts, and it is what keeps the commit test
/// reading live state rather than a snapshot that could go stale under it.
///
/// Coils are committed in completion order, not scene order. Nothing downstream
/// reads coil entities positionally — `apply_view`, `apply_color`, picking, the
/// selection and emphasis passes and the callouts all resolve a coil by its id, and
/// the camera fit takes an order-independent union of AABBs — so the drawn scene is
/// the same set whichever order it assembles in.
#[allow(clippy::too_many_arguments)] // Bevy system: each param is an ECS binding
fn rebuild_coils(
    mut commands: Commands,
    coils: Res<Coils>,
    params: Res<AppParams>,
    designs: Res<LoadedJsonDesigns>,
    audit_cache: Res<crate::scene::CoilAuditCache>,
    mut queue: ResMut<CoilBuildQueue>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ClipMaterial>>,
    existing: Query<(Entity, &CoilTag, &CoilDisplayInputs)>,
    root: Query<Entity, With<MachineRoot>>,
) {
    let Ok(root) = root.single() else {
        return;
    };

    let wanted = designs.display_coils(&coils.0, &params.0);
    let wanted_by_id: HashMap<&str, &CoilDisplayInputs> = wanted
        .iter()
        .map(|display| (display.coil.id.as_str(), display))
        .collect();

    // A coil nobody asks for any more loses its meshes now, not when some build
    // finishes: these entities are the only thing still drawing a removed design.
    for (entity, tag, _) in &existing {
        if !wanted_by_id.contains_key(tag.id.as_str()) {
            commands.entity(entity).despawn();
        }
    }

    let committed = commit_finished_builds(
        &mut commands,
        root,
        &designs,
        &wanted_by_id,
        &mut queue,
        &mut meshes,
        &mut materials,
        &existing,
    );

    // Everything still short of its meshes goes to the pool. Distinct coils hash to
    // distinct audit-cache keys (ids are design-namespaced by `scene_coil_id`), so
    // concurrent probes normally miss on different keys and contend only on the
    // cache's brief get/insert; two probes colliding would merely recompute one
    // verdict and insert the same value twice — a cost, not a wrong answer.
    let reusable = reusable_coil_ids(&existing, &wanted);
    for display in &wanted {
        let id = display.coil.id.as_str();
        // `committed` first: those entities were spawned through `Commands` this
        // frame, so `existing` — and therefore `reusable` — cannot see them yet.
        if committed.contains(id) || reusable.contains(id) || queue.0.contains_key(id) {
            continue;
        }
        // Build the entry `wanted_by_id` holds, not this iteration's. They are the
        // same object unless `wanted` repeats a coil id, and then they are not: the
        // map keeps the last, this loop reaches the first, and the build would carry
        // inputs its own commit test — which reads the map — could never match, so
        // the coil would be swept and discarded forever. Both this and the reuse
        // test resolve a coil id through the map, so there is one answer to "what is
        // this coil".
        // One `Arc`, shared by the task and the queue entry: the centerline is
        // cloned once per enqueue, not once for each of the two things that need it.
        let inputs = Arc::new(wanted_by_id[id].clone());
        let building = Arc::clone(&inputs);
        let cache = (*audit_cache).clone();
        let task = AsyncComputeTaskPool::get()
            .spawn(async move { build_coil_geometry(&building, &cache) });
        queue
            .0
            .insert(id.to_string(), PendingCoilBuild { inputs, task });
    }
}

/// Commit every display build that has finished, and return the coil ids that got
/// fresh meshes.
///
/// A finished build is committed only if the scene still wants exactly the inputs it
/// was built from; otherwise its geometry is dropped on the floor and the coil is
/// left for the caller to re-enqueue at what it now is. Either way the entry leaves
/// the queue, which is what lets a coil under continuous edit make progress.
#[allow(clippy::too_many_arguments)] // borrows the caller's ECS params, one each
fn commit_finished_builds(
    commands: &mut Commands,
    root: Entity,
    designs: &LoadedJsonDesigns,
    wanted_by_id: &HashMap<&str, &CoilDisplayInputs>,
    queue: &mut CoilBuildQueue,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<ClipMaterial>,
    existing: &Query<(Entity, &CoilTag, &CoilDisplayInputs)>,
) -> HashSet<String> {
    let mut finished: Vec<String> = queue
        .0
        .iter()
        .filter(|(_, pending)| pending.task.is_finished())
        .map(|(id, _)| id.clone())
        .collect();
    // `HashMap` iteration is arbitrary and reseeded per process, so without this two
    // runs of the same scene emit the per-coil clash warnings below in different
    // orders and their logs stop diffing cleanly. Sorting by id is not scene order,
    // but it is stable, which is the property that was worth keeping.
    finished.sort_unstable();

    let mut committed = HashSet::with_capacity(finished.len());
    for id in finished {
        let pending = queue
            .0
            .remove(&id)
            .expect("id was just read from this map, which nothing else has touched since");
        // Already finished, so this returns the geometry without ever parking.
        let geometry = block_on(pending.task);
        if wanted_by_id.get(id.as_str()).copied() != Some(&*pending.inputs) {
            continue;
        }
        // Replace rather than pre-despawn: the coil has carried its previous meshes
        // for the whole build, so re-sweeping never leaves a gap in the machine.
        for (entity, tag, _) in existing {
            if tag.id == id {
                commands.entity(entity).despawn();
            }
        }
        spawn_coil_meshes(
            commands,
            root,
            designs,
            meshes,
            materials,
            &pending.inputs,
            geometry,
        );
        committed.insert(id);
    }
    committed
}

/// Spawn one coil's tube + as-built pack from a finished build.
fn spawn_coil_meshes(
    commands: &mut Commands,
    root: Entity,
    designs: &LoadedJsonDesigns,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<ClipMaterial>,
    display: &CoilDisplayInputs,
    geometry: CoilGeometry,
) {
    let coil = &display.coil;
    let CoilGeometry {
        tube,
        pack,
        clashing,
    } = geometry;
    if !clashing.is_empty() {
        warn!(
            "display {}: accessories replayed into the conductor {:?} (name, penetrating \
             vertices); rendering conductor-only",
            coil.id, clashing
        );
    }
    let tube = meshes.add(tube);
    let pack = meshes.add(pack);

    // A coil whose design is hidden is spawned hidden, so it never flashes for
    // the frame between this spawn and the `apply_view` that then owns it.
    let visibility = if designs.coil_source_shown(&coil.id) {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    // Each coil owns its tube + pack material so per-coil colour is mutable;
    // base colour is set by the first `apply_color` pass (post-rebuild).
    for (mesh, kind) in [(tube, CoilKind::Tube), (pack, CoilKind::Frame)] {
        commands.spawn((
            Mesh3d(mesh),
            MeshMaterial3d(materials.add(clip_material(coil_base_material()))),
            CoilTag {
                id: coil.id.clone(),
                kind,
            },
            display.clone(),
            visibility,
            ChildOf(root),
        ));
    }
}

/// One coil's display meshes, built on the async pool so the committing pass only
/// has to hand them to `Assets` and spawn. Holds Bevy `Mesh`es rather than handles
/// because minting a handle needs the unique `ResMut<Assets<Mesh>>` borrow, which a
/// task running off the schedule cannot hold.
struct CoilGeometry {
    tube: Mesh,
    pack: Mesh,
    /// The accessories this coil's conductor swallows, from the shared audit
    /// cache. Carried out of the worker rather than logged there, so the warning
    /// comes from the committing pass in a stable order (see
    /// [`commit_finished_builds`]) instead of in whatever order the workers finish.
    clashing: Vec<(String, usize)>,
}

/// Sweep one coil's tube and as-built pack, and resolve the clash verdict the pack
/// is built at. Pure: it touches only the coil, its params, and the audit cache
/// (whose `Mutex` it holds just long enough to read or insert, never across the
/// build), so it is safe to run for many coils at once.
///
/// The verdict is shared with the report job through that cache — the params here
/// are the same per-coil params `scene::start_report_job` resolves, so a probe on
/// either side seeds the other. It is also what decides whether the pack carries
/// its accessory solids, which is why the mesh cannot be built before it.
fn build_coil_geometry(
    display: &CoilDisplayInputs,
    audit_cache: &crate::scene::CoilAuditCache,
) -> CoilGeometry {
    let coil = &display.coil;
    let coil_params = &display.params;
    let tube = to_bevy_mesh(geom::tube(
        &coil.points,
        TUBE_RADIUS_M,
        TUBE_RADIAL_SEGMENTS,
    ));
    let clashing = crate::scene::cached_clash_verdict(audit_cache, coil, coil_params);
    let pack = to_bevy_mesh_edge_split(geom::coil_assembly_mesh_with_verdict(
        coil,
        coil_params,
        &clashing,
    ));
    CoilGeometry {
        tube,
        pack,
        clashing,
    }
}

/// The coil ids whose spawned meshes can be left untouched: both of the coil's
/// meshes exist and were built from exactly the inputs `wanted` now asks for.
/// Everything else is enqueued for a rebuild — a coil that is new, one whose
/// geometry or section params moved, and (defensively) one that has somehow lost a
/// mesh. Despawning a coil `wanted` has dropped entirely is a separate job, done by
/// [`rebuild_coils`] against `wanted_by_id` before this is consulted.
///
/// Ids borrow from `wanted`, not from the entities, so the result outlives the
/// query borrow the caller despawns through.
fn reusable_coil_ids<'a>(
    existing: &Query<(Entity, &CoilTag, &CoilDisplayInputs)>,
    wanted: &'a [CoilDisplayInputs],
) -> HashSet<&'a str> {
    let by_id: HashMap<&'a str, &'a CoilDisplayInputs> = wanted
        .iter()
        .map(|display| (display.coil.id.as_str(), display))
        .collect();
    let mut current: HashMap<&'a str, [bool; 2]> = HashMap::new();
    for (_, tag, inputs) in existing {
        let Some((&id, want)) = by_id.get_key_value(tag.id.as_str()) else {
            continue;
        };
        if *want != inputs {
            continue;
        }
        current.entry(id).or_default()[kind_slot(tag.kind)] = true;
    }
    current
        .into_iter()
        .filter(|(_, kinds)| kinds.iter().all(|present| *present))
        .map(|(id, _)| id)
        .collect()
}

/// Position of a coil's mesh kind in the per-coil "both meshes present" record
/// [`reusable_coil_ids`] keeps. Exhaustive, so a third kind cannot silently alias.
fn kind_slot(kind: CoilKind) -> usize {
    match kind {
        CoilKind::Tube => 0,
        CoilKind::Frame => 1,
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
/// Coils of a hidden design stay hidden throughout — their meshes are built and kept,
/// so this is the only thing a design toggle costs. Under
/// `ViolationFilter::isolate_hits` only the coils that overlap hardware stay visible.
/// This system is the single owner of coil visibility (no second writer can fight it);
/// `rebuild_coils` only sets the initial value a coil spawns with. Isolation engages
/// only once a contact report exists.
fn apply_view(
    mode: Res<ViewMode>,
    filter: Res<ViolationFilter>,
    hardware: Res<HardwareContacts>,
    designs: Res<LoadedJsonDesigns>,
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
        let visible = coil_visible(
            tag.kind,
            show_frames,
            isolate,
            hits.contains(&tag.id),
            designs.coil_source_shown(&tag.id),
        );
        let want = if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
        if *visibility != want {
            *visibility = want;
        }
    }
}

/// A coil mesh is shown when the design that owns it is shown, its geometry kind is
/// active in the current view (tubes always, packs only As-built) and, under active
/// hit-isolation, only if it is one of the coils that overlaps hardware. The three
/// rules are independent and all must pass: a hidden design's pack stays hidden
/// through a Filament↔As-built switch, exactly as its tube does. A clear report has
/// no active isolation, so ordinary visibility rules continue to apply.
fn coil_visible(
    kind: CoilKind,
    show_frames: bool,
    isolate: bool,
    is_hit: bool,
    source_shown: bool,
) -> bool {
    let kind_visible = match kind {
        CoilKind::Tube => true,
        CoilKind::Frame => show_frames,
    };
    source_shown && kind_visible && (!isolate || is_hit)
}

// --- colour -----------------------------------------------------------------

/// Recolour every VISIBLE coil's tube + frame material in place. `Pair` colours the
/// whole coil by ±pair group; `Clearance` colours the whole coil by red/amber/green
/// status. Hardware hit/near overlays are drawn separately as local gizmo
/// segments, so the candidate coil keeps its normal pair/clearance colour.
///
/// Coils of a hidden design keep the material they were last painted with: the
/// palette is grouped over the visible set only, so a hidden coil is not in it, and
/// painting it would assign it the absent-id fallback ([`pair_color`]'s first entry)
/// — which it would then wear for one frame when shown again. Skipping does NOT keep
/// the rest of the scene's colours stable: [`pair_palette`] hands out slots
/// positionally over whatever set it is given, so hiding a design can re-slot the
/// coils that remain visible.
fn apply_color(
    inputs: CoilPaintInputs,
    mut materials: ResMut<Assets<ClipMaterial>>,
    tags: Query<(&CoilTag, &MeshMaterial3d<ClipMaterial>)>,
) {
    let colors = CoilColorLookup::new(*inputs.mode, &inputs.coils.0, &inputs.clearance);
    let painted: HashSet<&str> = inputs.coils.0.iter().map(|coil| coil.id.as_str()).collect();

    for (tag, handle) in &tags {
        if !painted.contains(tag.id.as_str()) {
            continue;
        }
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

/// Recolour every coil solid overlay in place, at the translucency its group was
/// spawned with ([`solid_base_alpha`]).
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
        let alpha = solid_base_alpha(solid);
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

/// A coil solid's intended base translucency: its group material's alpha, the one
/// place that value is authored (`Group::material`, which both spawn sites —
/// `scene::spawn_gltf_nodes` and `csv_load::spawn_generated_meshes` — build the
/// solid's material from).
///
/// Deliberately NOT the material's live alpha: a de-emphasised solid is painted at
/// 0.18, so re-reading the material ratchets that dim in permanently — a CAD coil
/// that dimmed once never came back to its 0.72.
fn solid_base_alpha(solid: &CoilSolidTag) -> f32 {
    solid.fallback_group.material().base_color.alpha()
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
///
/// The measured joints belong to the design that declares the measured section, so
/// the shape gate is per coil, at that coil's own `Params` (same resolution as
/// [`rebuild_coils`]) — under one scene-wide `Params` a second, parametric design
/// inherited the first one's seam rings.
///
/// [`parting_seams_dirty`] is deliberately over-eager (it opens on any
/// `LoadedJsonDesigns` touch, which the flux-opacity slider makes on every held frame
/// of a drag), so the two gates below turn the over-eager ticks back into no-ops:
/// [`parting_seam_key`] says nothing a joint depends on moved, and
/// [`scene_declares_measured_section`] says no coil can resolve to the measured shape.
fn rebuild_parting_seams(
    coils: Res<Coils>,
    params: Res<AppParams>,
    designs: Res<LoadedJsonDesigns>,
    mut seams: ResMut<PartingSeams>,
    mut cached_key: Local<Option<u64>>,
) {
    // `Coils` carries the centerlines the rings are swept from, so a touch of it is
    // authoritative on its own — the key below leaves the coordinates out on purpose.
    let key = parting_seam_key(&coils.0, &params.0, &designs);
    if !coils.is_changed() && *cached_key == Some(key) {
        return;
    }
    *cached_key = Some(key);

    seams.0.clear();
    if !MEASURED.parting_line().enabled_by_default {
        return;
    }
    if !scene_declares_measured_section(&params.0, &designs) {
        return;
    }
    let rot = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    let per_coil_params = designs.coil_design_params(&coils.0, &params.0);
    for (coil, coil_params) in coils.0.iter().zip(&per_coil_params) {
        if coil.is_umbilic() || coil_params.section_shape != SectionShape::MeasuredStep52mm {
            continue;
        }
        let fr = coil_frames(coil, coil_params.winding_r0);
        for ring in parting_rings(&MEASURED, &coil.points, &fr) {
            seams
                .0
                .push(ring.into_iter().map(|p| rot * point_to_vec3(p)).collect());
        }
    }
}

/// True when the cached seams *may* no longer describe the current coils/params —
/// including the per-design params the rebuild resolves, which move without
/// `AppParams` moving (a design toggled visible, a design's contract replaced).
///
/// Only a necessary condition, not a sufficient one: `LoadedJsonDesigns` also carries
/// state no joint depends on, so [`rebuild_parting_seams`] re-checks the actual inputs
/// through [`parting_seam_key`] before doing any work.
fn parting_seams_dirty(
    coils: Res<Coils>,
    params: Res<AppParams>,
    designs: Res<LoadedJsonDesigns>,
    seams: Option<Res<PartingSeams>>,
) -> bool {
    seams.is_none_or(|s| s.is_added())
        || coils.is_changed()
        || params.is_changed()
        || designs.is_changed()
}

/// Everything [`rebuild_parting_seams`] resolves that can move while `Coils` does not:
/// which design owns each scene coil (carried by the coil ids), and the section shape
/// and winding radius of every loaded design and of the path-less fallback. Nothing
/// else a design holds reaches a parting joint — a flux surface's opacity above all,
/// which the opacity slider rewrites on every held frame of a drag.
///
/// The coil centerlines are deliberately absent: hashing ~10k coordinates per frame
/// would cost what the cache exists to save, and a moved centerline always arrives
/// with `Coils` marked changed, which the caller treats as authoritative on its own.
fn parting_seam_key(coils: &CoilSet, fallback: &Params, designs: &LoadedJsonDesigns) -> u64 {
    let mut hasher = DefaultHasher::new();
    coils.len().hash(&mut hasher);
    for coil in coils.iter() {
        coil.id.hash(&mut hasher);
    }
    hash_seam_params(&mut hasher, fallback);
    for design in &designs.designs {
        design.id.hash(&mut hasher);
        hash_seam_params(&mut hasher, &design.params);
    }
    hasher.finish()
}

/// The two things [`rebuild_parting_seams`] reads out of a resolved `Params`: whether
/// it selects the measured section, and the winding radius the frames are built at.
fn hash_seam_params(hasher: &mut DefaultHasher, params: &Params) {
    (params.section_shape == SectionShape::MeasuredStep52mm).hash(hasher);
    params.winding_r0.to_bits().hash(hasher);
}

/// Whether any scene coil could resolve to the measured section — the fallback params
/// declare it, or some loaded design does. Conservative (it never says no where a
/// per-coil resolution would say yes) and O(designs) with no `Params` clones, so the
/// per-coil pass, which clones one `Params` per coil, can be skipped outright.
fn scene_declares_measured_section(fallback: &Params, designs: &LoadedJsonDesigns) -> bool {
    fallback.section_shape == SectionShape::MeasuredStep52mm
        || designs
            .designs
            .iter()
            .any(|design| design.params.section_shape == SectionShape::MeasuredStep52mm)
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
    use bevy::math::DVec3;
    use hbt_clearance_core::{Contact, Frame, PairContact, Witness};

    const SAMPLE_CSV: &str = include_str!("../../../assets/sample_coils.csv");

    #[test]
    fn coil_visible_obeys_view_kind_then_hit_isolation() {
        // Not isolating: tubes always show, frames only As-built — `is_hit` ignored.
        assert!(coil_visible(CoilKind::Tube, false, false, false, true));
        assert!(coil_visible(CoilKind::Tube, false, false, true, true));
        assert!(!coil_visible(CoilKind::Frame, false, false, true, true));
        assert!(coil_visible(CoilKind::Frame, true, false, false, true));

        // Isolating: only hitting coils survive, still subject to the kind rule.
        assert!(coil_visible(CoilKind::Tube, false, true, true, true));
        assert!(!coil_visible(CoilKind::Tube, false, true, false, true));
        assert!(coil_visible(CoilKind::Frame, true, true, true, true));
        assert!(!coil_visible(CoilKind::Frame, true, true, false, true));
        // A hitting coil's frame still stays hidden in Filament view.
        assert!(!coil_visible(CoilKind::Frame, false, true, true, true));
    }

    #[test]
    fn a_hidden_designs_coils_stay_hidden_whatever_the_view_says() {
        // Every combination that would otherwise show the mesh — As-built pack, plain
        // tube, an isolated hitting coil — still yields hidden once the owning design
        // is off, so a design toggle can never be undone by a view-mode switch.
        for (kind, show_frames, isolate, is_hit) in [
            (CoilKind::Tube, false, false, false),
            (CoilKind::Frame, true, false, false),
            (CoilKind::Tube, false, true, true),
            (CoilKind::Frame, true, true, true),
        ] {
            assert!(
                coil_visible(kind, show_frames, isolate, is_hit, true),
                "{kind:?} should be visible while its design is shown"
            );
            assert!(
                !coil_visible(kind, show_frames, isolate, is_hit, false),
                "{kind:?} must stay hidden while its design is hidden"
            );
        }
    }

    /// Hit-isolation must not blank the coils it is isolating TO. The coil id here is
    /// deliberately prefix-less: this test's subject is isolation, not design
    /// ownership, and a `jsonN:` id would additionally have to name a design in
    /// [`LoadedJsonDesigns`] — [`LoadedJsonDesigns::coil_source_shown`] hides a scene
    /// id whose design is not loaded. Keep it prefix-less, or seed the design too.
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
                    coil: "banana_001".to_string(),
                    targets: Vec::new(),
                },
            ])))
            .init_resource::<LoadedJsonDesigns>()
            .add_systems(Update, apply_view);
        let tube = app
            .world_mut()
            .spawn((
                CoilTag {
                    id: "banana_001".to_string(),
                    kind: CoilKind::Tube,
                },
                Visibility::Hidden,
            ))
            .id();
        let frame = app
            .world_mut()
            .spawn((
                CoilTag {
                    id: "banana_001".to_string(),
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

    // --- per-coil display params ---------------------------------------------

    /// Four points at one cylindrical radius, so every swept vertex sits within
    /// half a section of r = 0.9 and the mesh's radial span IS the section depth.
    /// The same coil the `state` envelope tests sweep.
    fn square_coil(id: &str) -> Coil {
        Coil::new(
            id.to_string(),
            vec![
                [0.9, 0.0, 0.0],
                [0.0, 0.9, 0.0],
                [-0.9, 0.0, 0.0],
                [0.0, -0.9, 0.0],
            ],
        )
    }

    /// Two visible designs, each holding one identically-shaped coil, differing
    /// only in the `Params` they declare, plus the scene coil set they produce.
    /// The coils come from `visible_coils` so their ids carry the real design
    /// prefixes the per-coil params resolution keys off.
    fn two_designs(
        first: hbt_clearance_core::Params,
        second: hbt_clearance_core::Params,
    ) -> (LoadedJsonDesigns, Coils) {
        let mut designs = LoadedJsonDesigns::default();
        for params in [first, second] {
            designs.add(
                crate::state::LoadedDesignInfo::none(),
                params,
                CoilSet::from_coils(vec![square_coil("banana_001")]),
                None,
            );
        }
        let coils = Coils(designs.visible_coils());
        (designs, coils)
    }

    /// Max minus min cylindrical radius over a display mesh's vertices — the swept
    /// section's radial depth for a coil whose points all sit at one radius.
    fn radial_span_m(mesh: &Mesh) -> f64 {
        let positions = mesh
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .and_then(|values| values.as_float3())
            .expect("display meshes carry float3 positions");
        let radii = positions
            .iter()
            .map(|p| (p[0] as f64).hypot(p[1] as f64))
            .collect::<Vec<_>>();
        let lo = radii.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = radii.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        hi - lo
    }

    /// Two designs declaring different section depths must each be DRAWN at their
    /// own. Before this the display swept every coil at `AppParams` — the last
    /// visible design's — so design 1's coil was rendered wearing design 2's metal
    /// (and probed the audit cache under the wrong key, so the ~160 ms/coil clash
    /// check re-ran on the main thread every rebuild). Old behaviour fails the
    /// first assertion: both spans came out 13.0821 mm.
    #[test]
    fn rebuild_coils_sweeps_each_coil_at_its_own_design_section() {
        let (designs, coils) = two_designs(
            hbt_clearance_core::Params {
                bracket_d_mm: 16.256,
                ..Default::default()
            },
            hbt_clearance_core::Params {
                bracket_d_mm: 13.0821,
                ..Default::default()
            },
        );
        let ids: Vec<String> = coils.0.iter().map(|coil| coil.id.clone()).collect();

        init_display_build_pool();
        let mut app = App::new();
        app.insert_resource(coils)
            .insert_resource(AppParams(hbt_clearance_core::Params::default()))
            .insert_resource(designs)
            .insert_resource(crate::scene::CoilAuditCache::default())
            .insert_resource(Assets::<Mesh>::default())
            .insert_resource(Assets::<ClipMaterial>::default())
            .add_message::<CoilsChanged>()
            .init_resource::<CoilBuildQueue>()
            .add_systems(Update, rebuild_coils.run_if(needs_rebuild));
        app.world_mut().spawn(MachineRoot);

        settle_display(&mut app);

        let packs: Vec<(String, f64)> = {
            let mut query = app.world_mut().query::<(&CoilTag, &Mesh3d)>();
            let world = app.world();
            let meshes = world.resource::<Assets<Mesh>>();
            query
                .iter(world)
                .filter(|(tag, _)| tag.kind == CoilKind::Frame)
                .map(|(tag, mesh)| {
                    let mesh = meshes.get(&mesh.0).expect("pack mesh was inserted");
                    (tag.id.clone(), radial_span_m(mesh))
                })
                .collect()
        };
        let span_of = |id: &str| {
            packs
                .iter()
                .find(|(coil_id, _)| coil_id == id)
                .map(|(_, span)| *span)
                .unwrap_or_else(|| panic!("no as-built pack spawned for coil {id}"))
        };

        let first = span_of(&ids[0]);
        let second = span_of(&ids[1]);
        assert!(
            (first - 0.016256).abs() < 1e-6,
            "design 1's coil must be drawn at its own 16.256 mm depth, got {first:.6} m"
        );
        assert!(
            (second - 0.0130821).abs() < 1e-6,
            "design 2's coil must be drawn at its own 13.0821 mm depth, got {second:.6} m"
        );
    }

    // --- incremental rebuild ---------------------------------------------------

    /// The two scene coil ids [`two_designs`] produces, in load order.
    const FIRST_COIL: &str = "json1:banana_001";
    const SECOND_COIL: &str = "json2:banana_001";

    /// One spawned coil mesh as a test observes it: which coil and geometry it is,
    /// the entity carrying it, the mesh asset it draws, and whether it is drawn.
    #[derive(Debug, Clone, PartialEq)]
    struct CoilMeshRow {
        id: String,
        kind: CoilKind,
        entity: Entity,
        mesh: bevy::asset::AssetId<Mesh>,
        visibility: Visibility,
    }

    /// The coil display wired the way the app wires it: `Coils` is the visible set,
    /// `AppParams` the path-less fallback, and the rebuild + view passes are both
    /// installed, unordered, exactly as [`CoilsPlugin`] adds them.
    /// [`settle_display`] runs it out, because the sweeps happen off the schedule
    /// and a rebuild's spawns only reach `apply_view` through a later frame's
    /// `Added<CoilTag>`.
    fn coil_display_app(designs: LoadedJsonDesigns, coils: Coils) -> App {
        let mut app = coil_display_app_unsettled(designs, coils);
        settle_display_expecting_build(&mut app);
        app
    }

    /// [`coil_display_app`] before its first frame, for the tests that need to
    /// observe the pipeline mid-build rather than after it.
    fn coil_display_app_unsettled(designs: LoadedJsonDesigns, coils: Coils) -> App {
        init_display_build_pool();
        let mut app = App::new();
        app.insert_resource(coils)
            .insert_resource(AppParams(hbt_clearance_core::Params::default()))
            .insert_resource(designs)
            .insert_resource(crate::scene::CoilAuditCache::default())
            .insert_resource(Assets::<Mesh>::default())
            .insert_resource(Assets::<ClipMaterial>::default())
            .add_message::<CoilsChanged>()
            .init_resource::<CoilBuildQueue>()
            .init_resource::<ViewMode>()
            .init_resource::<ViolationFilter>()
            .init_resource::<HardwareContacts>()
            .add_systems(
                Update,
                (
                    rebuild_coils.run_if(needs_rebuild),
                    apply_view.run_if(view_dirty),
                ),
            );
        app.world_mut().spawn(MachineRoot);
        app
    }

    fn coil_meshes(app: &mut App) -> Vec<CoilMeshRow> {
        let mut query = app
            .world_mut()
            .query::<(Entity, &CoilTag, &Mesh3d, &Visibility)>();
        let mut rows: Vec<CoilMeshRow> = query
            .iter(app.world())
            .map(|(entity, tag, mesh, visibility)| CoilMeshRow {
                id: tag.id.clone(),
                kind: tag.kind,
                entity,
                mesh: mesh.0.id(),
                visibility: *visibility,
            })
            .collect();
        rows.sort_by(|a, b| (&a.id, kind_slot(a.kind)).cmp(&(&b.id, kind_slot(b.kind))));
        rows
    }

    /// The half of a snapshot a visibility change must NOT touch: which entity holds
    /// which coil's mesh, and which mesh asset it holds. Comparing this across a
    /// toggle is what proves nothing was despawned and nothing was re-swept.
    fn mesh_identity(
        rows: &[CoilMeshRow],
    ) -> Vec<(String, CoilKind, Entity, bevy::asset::AssetId<Mesh>)> {
        rows.iter()
            .map(|row| (row.id.clone(), row.kind, row.entity, row.mesh))
            .collect()
    }

    fn visibility_of(rows: &[CoilMeshRow], id: &str, kind: CoilKind) -> Visibility {
        rows.iter()
            .find(|row| row.id == id && row.kind == kind)
            .unwrap_or_else(|| panic!("no {kind:?} mesh spawned for coil {id}"))
            .visibility
    }

    /// Show or hide a design the way the design list does: flip the flag, recompute
    /// the visible `Coils` from it (`csv_load::apply_visible_dataset`), announce it.
    fn set_design_visible(app: &mut App, index: usize, visible: bool) {
        let id = app.world().resource::<LoadedJsonDesigns>().designs[index].id;
        app.world_mut()
            .resource_mut::<LoadedJsonDesigns>()
            .set_visible(id, visible);
        let coils = app.world().resource::<LoadedJsonDesigns>().visible_coils();
        app.world_mut().resource_mut::<Coils>().0 = coils;
        app.world_mut().write_message(CoilsChanged);
        settle_display(app);
    }

    fn two_visible_designs_app() -> App {
        let (designs, coils) = two_designs(
            hbt_clearance_core::Params {
                bracket_d_mm: 16.256,
                ..Default::default()
            },
            hbt_clearance_core::Params {
                bracket_d_mm: 13.0821,
                ..Default::default()
            },
        );
        coil_display_app(designs, coils)
    }

    /// Hiding a design and showing it again must cost a `Visibility` flip and nothing
    /// else — same entities, same mesh assets, both times.
    ///
    /// Old behaviour despawned EVERY coil entity on each toggle and re-swept the whole
    /// visible set (~400k triangles per measured pack, on the main thread), so both
    /// halves of the identity moved: the respawned entities got fresh ids and the
    /// re-added meshes fresh asset ids. The first `assert_eq!` fails against it, and
    /// so does the hidden design's `Hidden` assertion — under the old code the hidden
    /// design had no entity at all and `visibility_of` panics.
    #[test]
    fn toggling_a_design_moves_no_coil_entity_and_builds_no_mesh() {
        let mut app = two_visible_designs_app();
        let built = coil_meshes(&mut app);
        assert_eq!(built.len(), 4, "two designs × (tube + pack)");

        set_design_visible(&mut app, 1, false);
        let hidden = coil_meshes(&mut app);
        assert_eq!(
            mesh_identity(&hidden),
            mesh_identity(&built),
            "hiding a design must not despawn or re-mesh anything"
        );
        assert_eq!(
            visibility_of(&hidden, SECOND_COIL, CoilKind::Tube),
            Visibility::Hidden,
            "the hidden design's coil is kept but not drawn"
        );
        assert_eq!(
            visibility_of(&hidden, FIRST_COIL, CoilKind::Tube),
            Visibility::Visible,
            "the shown design is untouched by its neighbour hiding"
        );

        set_design_visible(&mut app, 1, true);
        let shown = coil_meshes(&mut app);
        assert_eq!(
            mesh_identity(&shown),
            mesh_identity(&built),
            "showing a design back must reuse the meshes that were never thrown away"
        );
        assert_eq!(
            visibility_of(&shown, SECOND_COIL, CoilKind::Tube),
            Visibility::Visible
        );
    }

    /// Removing a design despawns exactly its own coil meshes. Old behaviour despawned
    /// every coil entity and respawned the survivors, so the surviving design's entity
    /// and mesh ids both changed — the identity assertion fails against it.
    #[test]
    fn removing_a_design_despawns_only_its_own_coils() {
        let mut app = two_visible_designs_app();
        let built = coil_meshes(&mut app);

        let doomed = app.world().resource::<LoadedJsonDesigns>().designs[1].id;
        app.world_mut()
            .resource_mut::<LoadedJsonDesigns>()
            .remove(doomed);
        let coils = app.world().resource::<LoadedJsonDesigns>().visible_coils();
        app.world_mut().resource_mut::<Coils>().0 = coils;
        app.world_mut().write_message(CoilsChanged);
        settle_display(&mut app);

        let left = coil_meshes(&mut app);
        assert!(
            left.iter().all(|row| row.id == FIRST_COIL),
            "the removed design's meshes are gone, got {:?}",
            left.iter().map(|row| &row.id).collect::<Vec<_>>()
        );
        let survivors: Vec<_> = built
            .iter()
            .filter(|row| row.id == FIRST_COIL)
            .cloned()
            .collect();
        assert_eq!(
            mesh_identity(&left),
            mesh_identity(&survivors),
            "the surviving design must keep the entities and meshes it already had"
        );
    }

    /// A CSV load carries plain coil ids and belongs to no design, so it has no
    /// visibility toggle and must always be drawn. Regression guard rather than a
    /// fail-on-old test: the bundled boot scene behaved this way before, and the
    /// point is that routing the display through the design list did not break it.
    #[test]
    fn csv_coils_with_no_loaded_designs_spawn_and_stay_visible() {
        let coils = Coils(CoilSet::from_coils(vec![
            square_coil("1"),
            square_coil("2"),
        ]));
        let mut app = coil_display_app(LoadedJsonDesigns::default(), coils);

        let rows = coil_meshes(&mut app);

        assert_eq!(rows.len(), 4, "two CSV coils × (tube + pack)");
        assert_eq!(
            visibility_of(&rows, "1", CoilKind::Tube),
            Visibility::Visible
        );
        assert_eq!(
            visibility_of(&rows, "2", CoilKind::Tube),
            Visibility::Visible
        );
    }

    /// A hidden design must stay hidden through a view-mode switch: As-built reveals
    /// the packs of the SHOWN designs only. Old behaviour had no entity to reveal, so
    /// an "is not visible" assertion would have passed vacuously — this test asserts
    /// the pack EXISTS and is `Hidden`, which the old code cannot satisfy.
    #[test]
    fn as_built_does_not_reveal_a_hidden_designs_pack() {
        let mut app = two_visible_designs_app();
        set_design_visible(&mut app, 1, false);

        *app.world_mut().resource_mut::<ViewMode>() = ViewMode::AsBuilt;
        app.update();

        let rows = coil_meshes(&mut app);
        assert_eq!(
            visibility_of(&rows, FIRST_COIL, CoilKind::Frame),
            Visibility::Visible,
            "As-built shows the shown design's winding pack"
        );
        assert_eq!(
            visibility_of(&rows, SECOND_COIL, CoilKind::Frame),
            Visibility::Hidden,
            "a hidden design's pack must stay hidden in As-built too"
        );
    }

    /// Reuse is keyed on the whole sweep input, params included, so re-declaring one
    /// design's section re-meshes that design and leaves the other alone. Old
    /// behaviour re-meshed both (it rebuilt the entire set), failing the first
    /// assertion; a reuse key that ignored params would fail the second.
    #[test]
    fn changing_one_designs_section_remeshes_only_that_design() {
        let mut app = two_visible_designs_app();
        let built = coil_meshes(&mut app);

        app.world_mut().resource_mut::<LoadedJsonDesigns>().designs[1]
            .params
            .bracket_d_mm = 20.0;
        app.world_mut().write_message(CoilsChanged);
        settle_display_expecting_build(&mut app);

        let after = coil_meshes(&mut app);
        let untouched = |rows: &[CoilMeshRow], id: &str| {
            mesh_identity(
                &rows
                    .iter()
                    .filter(|row| row.id == id)
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            untouched(&after, FIRST_COIL),
            untouched(&built, FIRST_COIL),
            "the design whose section did not move must keep its meshes"
        );
        assert_ne!(
            untouched(&after, SECOND_COIL),
            untouched(&built, SECOND_COIL),
            "the re-sectioned design must be swept again"
        );
        assert_eq!(
            after.len(),
            4,
            "the re-swept design keeps exactly two meshes"
        );
    }

    // --- asynchronous display builds -------------------------------------------
    //
    // "The build is still in flight one frame later" is STRUCTURAL here, not a race
    // these tests happen to win: a queue entry is removed only by
    // `commit_finished_builds`, which runs only inside `rebuild_coils`, which runs at
    // most once per `update()`. So `pending_builds() == 1` after exactly one update
    // holds however fast the sweep is. The measured section is used because it is
    // the shipping geometry, not to buy time — it sweeps in ~17.6 ms at the 64-point
    // fixture size, and nothing below depends on that number.

    /// A single measured-section design, un-run, plus the id of its one coil.
    fn measured_display_app() -> (App, String) {
        let coil = measured_ring("banana_001", 64);
        let (designs, coils) = one_design(coil, measured_ring_params());
        let id = coils.0.iter().next().expect("one coil").id.clone();
        (coil_display_app_unsettled(designs, coils), id)
    }

    fn pending_builds(app: &App) -> usize {
        app.world().resource::<CoilBuildQueue>().pending()
    }

    /// The `CoilDisplayInputs` every spawned coil entity was built from.
    fn spawned_inputs(app: &mut App) -> Vec<CoilDisplayInputs> {
        let mut query = app.world_mut().query::<&CoilDisplayInputs>();
        query.iter(app.world()).cloned().collect()
    }

    /// The point of the whole pipeline: asking for a coil does not sweep it. The
    /// frame that discovers a new coil enqueues a build and returns, so the ~100 ms
    /// sweep never lands on the schedule and the window keeps drawing. The
    /// synchronous predecessor fails this — it spawned the meshes in that frame.
    #[test]
    fn a_coil_is_not_swept_on_the_frame_that_asks_for_it() {
        let (mut app, _) = measured_display_app();

        app.update();

        assert_eq!(
            pending_builds(&app),
            1,
            "the frame that discovers a coil must hand its sweep to the pool"
        );
        assert!(
            coil_meshes(&mut app).is_empty(),
            "no mesh can exist yet — if one does, the sweep ran on the schedule"
        );

        settle_display(&mut app);
        assert_eq!(
            coil_meshes(&mut app).len(),
            2,
            "and the tube + pack land once the build completes"
        );
    }

    /// Re-sweeping a coil must not blink a hole in the machine: the old meshes stay
    /// on screen for the whole build and are replaced only when the new ones exist.
    /// A pipeline that despawned up front — as the synchronous one did, because its
    /// replacement landed in the same frame — leaves the coil missing for however
    /// many frames the sweep takes.
    #[test]
    fn a_re_swept_coil_keeps_its_old_meshes_until_the_new_one_lands() {
        let (mut app, id) = measured_display_app();
        settle_display(&mut app);
        let before = coil_meshes(&mut app);
        assert_eq!(before.len(), 2, "the coil starts with its tube + pack");

        app.world_mut().resource_mut::<LoadedJsonDesigns>().designs[0]
            .params
            .bracket_d_mm = 20.0;
        app.world_mut().write_message(CoilsChanged);
        app.update();

        assert_eq!(pending_builds(&app), 1, "the re-sweep is in flight");
        assert_eq!(
            mesh_identity(&coil_meshes(&mut app)),
            mesh_identity(&before),
            "the coil must still be drawn by its previous meshes while it re-sweeps"
        );

        settle_display(&mut app);
        let after = coil_meshes(&mut app);
        assert_eq!(after.len(), 2, "and ends with exactly one tube + pack");
        assert_ne!(
            mesh_identity(&after),
            mesh_identity(&before),
            "which are the new sweep's, not the old ones"
        );
        assert!(
            spawned_inputs(&mut app)
                .iter()
                .all(|inputs| inputs.params.bracket_d_mm == 20.0),
            "and are built from the section the scene now declares"
        );
        assert_eq!(app.world().resource::<CoilBuildQueue>().pending(), 0);
        assert_eq!(id, after[0].id, "the same coil throughout");
    }

    /// A build the scene has moved past is discarded and the coil re-enqueued at
    /// what it now is. Dropping the result without following up would leave the coil
    /// with no meshes at all and no further `CoilsChanged` to ever correct it, since
    /// the change that superseded it has already been consumed.
    #[test]
    fn inputs_that_move_mid_build_land_the_current_ones_not_the_stale_ones() {
        let (mut app, _) = measured_display_app();
        app.update();
        assert_eq!(pending_builds(&app), 1, "the first sweep is in flight");

        // Move the section while that sweep is still running.
        app.world_mut().resource_mut::<LoadedJsonDesigns>().designs[0]
            .params
            .bracket_d_mm = 20.0;
        app.world_mut().write_message(CoilsChanged);
        settle_display_expecting_build(&mut app);

        let inputs = spawned_inputs(&mut app);
        assert_eq!(inputs.len(), 2, "exactly one tube + pack survive");
        assert!(
            inputs
                .iter()
                .all(|inputs| inputs.params.bracket_d_mm == 20.0),
            "both must be built from the inputs the scene ended on, got {:?}",
            inputs
                .iter()
                .map(|inputs| inputs.params.bracket_d_mm)
                .collect::<Vec<_>>()
        );
    }

    /// Inputs that move and come back must cost nothing. The build the excursion
    /// started is discarded when it lands, because the scene no longer wants it — so
    /// the meshes already on screen, which describe exactly what it does want, are
    /// left alone. Committing that stale build instead would draw a section nobody
    /// asked for and then pay a second sweep to undo it.
    #[test]
    fn a_section_change_that_is_reverted_mid_build_re_meshes_nothing() {
        let (mut app, _) = measured_display_app();
        settle_display(&mut app);
        let original = coil_meshes(&mut app);
        let bracket_d_mm = app.world().resource::<LoadedJsonDesigns>().designs[0]
            .params
            .bracket_d_mm;

        app.world_mut().resource_mut::<LoadedJsonDesigns>().designs[0]
            .params
            .bracket_d_mm = 20.0;
        app.world_mut().write_message(CoilsChanged);
        app.update();
        assert_eq!(
            pending_builds(&app),
            1,
            "the excursion's sweep is in flight"
        );

        app.world_mut().resource_mut::<LoadedJsonDesigns>().designs[0]
            .params
            .bracket_d_mm = bracket_d_mm;
        app.world_mut().write_message(CoilsChanged);
        settle_display(&mut app);

        assert_eq!(
            mesh_identity(&coil_meshes(&mut app)),
            mesh_identity(&original),
            "the coil must still be drawn by the meshes it already had — same entities, \
             same mesh assets"
        );
    }

    /// A design removed while its coil is still building leaves nothing behind. The
    /// finished geometry has no wanted inputs to match, so it is dropped rather than
    /// spawned — otherwise a removed design's coil would appear seconds after the
    /// user removed it, with no list row left to control it.
    #[test]
    fn a_design_removed_mid_build_spawns_nothing_when_its_sweep_finishes() {
        let (mut app, _) = measured_display_app();
        app.update();
        assert_eq!(pending_builds(&app), 1, "the sweep is in flight");

        let doomed = app.world().resource::<LoadedJsonDesigns>().designs[0].id;
        app.world_mut()
            .resource_mut::<LoadedJsonDesigns>()
            .remove(doomed);
        let coils = app.world().resource::<LoadedJsonDesigns>().visible_coils();
        app.world_mut().resource_mut::<Coils>().0 = coils;
        app.world_mut().write_message(CoilsChanged);
        settle_display(&mut app);

        assert!(
            coil_meshes(&mut app).is_empty(),
            "the removed design's sweep must not spawn anything when it lands"
        );
    }

    /// The manufacturing joints belong to the design that declares the measured
    /// section. Old behaviour gated on the single `AppParams`, so with the measured
    /// design loaded last BOTH coils got seam rings (4, not 2); with it loaded
    /// first, none did.
    #[test]
    fn parting_seams_follow_each_designs_section_shape() {
        let (designs, coils) = two_designs(
            hbt_clearance_core::Params {
                section_shape: SectionShape::Parametric,
                ..Default::default()
            },
            hbt_clearance_core::Params {
                section_shape: SectionShape::MeasuredStep52mm,
                ..Default::default()
            },
        );
        let rings_per_measured_coil = MEASURED.parting_line().s.len();
        assert!(
            rings_per_measured_coil > 0 && MEASURED.parting_line().enabled_by_default,
            "the measured profile must declare drawn joints for this test to mean anything"
        );

        let mut app = App::new();
        app.insert_resource(coils)
            .insert_resource(AppParams(hbt_clearance_core::Params::default()))
            .insert_resource(designs)
            .init_resource::<PartingSeams>()
            .add_systems(Update, rebuild_parting_seams);

        app.update();

        let seams = app.world().resource::<PartingSeams>();
        assert_eq!(
            seams.0.len(),
            rings_per_measured_coil,
            "only the measured-section design's coil should carry parting joints"
        );
        assert!(
            seams.0.iter().all(|ring| ring.len() > 2),
            "each joint is a closed section outline, not a stub"
        );
    }

    /// The parting-seam cache wired the way [`CoilsPlugin`] wires it — run condition
    /// included — plus a probe that records whether the cache was rewritten on the
    /// frame just run. `PartingSeams` is only ever written by `rebuild_parting_seams`,
    /// so `Changed<PartingSeams>` IS "the rings were re-derived this frame".
    #[derive(Resource, Default)]
    struct SawSeamRebuild(bool);

    fn parting_seam_app(designs: LoadedJsonDesigns, coils: Coils) -> App {
        fn watch_seams(seams: Res<PartingSeams>, mut seen: ResMut<SawSeamRebuild>) {
            seen.0 = seams.is_changed();
        }

        let mut app = App::new();
        app.insert_resource(coils)
            .insert_resource(AppParams(hbt_clearance_core::Params::default()))
            .insert_resource(designs)
            .init_resource::<PartingSeams>()
            .init_resource::<SawSeamRebuild>()
            .add_systems(
                Update,
                (
                    rebuild_parting_seams.run_if(parting_seams_dirty),
                    watch_seams,
                )
                    .chain(),
            );
        // First update derives the rings; the second settles the inserted resources'
        // "just added" ticks so a later assertion on `SawSeamRebuild` means something.
        app.update();
        app.update();
        app
    }

    fn measured_and_parametric_designs() -> (LoadedJsonDesigns, Coils) {
        two_designs(
            hbt_clearance_core::Params {
                section_shape: SectionShape::MeasuredStep52mm,
                ..Default::default()
            },
            hbt_clearance_core::Params {
                section_shape: SectionShape::Parametric,
                ..Default::default()
            },
        )
    }

    /// A `LoadedJsonDesigns` touch that moves nothing a joint depends on — the flux
    /// opacity slider makes one on every held frame of a drag — must leave the cached
    /// rings alone. Fails against the widened `parting_seams_dirty` alone: it opens on
    /// any `designs.is_changed()`, and the rebuild's first act was `seams.0.clear()`,
    /// so every such frame re-derived `coil_frames` + `parting_rings` for every coil
    /// (0.67 ms per ten 1024-point coils) to reproduce identical geometry.
    #[test]
    fn a_content_free_designs_touch_does_not_re_derive_seams() {
        let (designs, coils) = measured_and_parametric_designs();
        let mut app = parting_seam_app(designs, coils);
        let derived = app.world().resource::<PartingSeams>().0.clone();
        assert!(
            !derived.is_empty(),
            "the measured design must carry joints for this test to mean anything"
        );
        assert!(
            !app.world().resource::<SawSeamRebuild>().0,
            "the settle frame must already be quiet"
        );

        app.world_mut()
            .resource_mut::<LoadedJsonDesigns>()
            .set_changed();
        app.update();

        assert!(
            !app.world().resource::<SawSeamRebuild>().0,
            "a designs touch that changes no seam input must not re-derive the rings"
        );
        assert_eq!(
            app.world().resource::<PartingSeams>().0,
            derived,
            "and the cached rings must survive it intact"
        );
    }

    /// The correctness the noisy gate bought, kept: a design's own section params are
    /// a seam input, so re-declaring one design's section — and, separately, moving
    /// the winding radius its frames are built at — must re-derive the rings.
    #[test]
    fn a_designs_own_section_params_still_re_derive_seams() {
        let (designs, coils) = measured_and_parametric_designs();
        let mut app = parting_seam_app(designs, coils);
        let one_measured_design = app.world().resource::<PartingSeams>().0.clone();

        // The second (parametric) design opts into the measured section too.
        app.world_mut().resource_mut::<LoadedJsonDesigns>().designs[1]
            .params
            .section_shape = SectionShape::MeasuredStep52mm;
        app.update();

        let both_measured = app.world().resource::<PartingSeams>().0.clone();
        assert!(
            app.world().resource::<SawSeamRebuild>().0,
            "a design's own section shape is a seam input"
        );
        assert_eq!(
            both_measured.len(),
            one_measured_design.len() * 2,
            "both designs' coils should now carry joints"
        );

        // Same shapes, different winding radius: the frames the rings ride on move.
        app.world_mut().resource_mut::<LoadedJsonDesigns>().designs[0]
            .params
            .winding_r0 *= 0.5;
        app.update();

        assert!(
            app.world().resource::<SawSeamRebuild>().0,
            "a design's winding radius is a seam input"
        );
        assert_ne!(
            app.world().resource::<PartingSeams>().0,
            both_measured,
            "halving the winding radius must move the ring geometry"
        );
    }

    // --- alpha ----------------------------------------------------------------

    /// A dim episode must not be permanent. `apply_solid_color` used to re-read the
    /// alpha it had itself written, so the first `Deemphasized` pass (0.18) became
    /// the solid's new base and the CAD gold never came back to 0.72. Old behaviour
    /// fails the restore assertion with alpha 0.18.
    #[test]
    fn deemphasized_solid_returns_to_its_group_alpha() {
        let parsed = hbt_clearance_core::parse_coil_csv(SAMPLE_CSV)
            .expect("bundled sample_coils.csv must parse");
        let mut materials = Assets::<ClipMaterial>::default();
        let solid = materials.add(clip_material(Group::CadCoil.material()));
        let base_alpha = Group::CadCoil.material().base_color.alpha();

        let mut app = App::new();
        app.insert_resource(ColorMode::Pair)
            .insert_resource(Coils(parsed.coils))
            .insert_resource(Clearance(None))
            .insert_resource(CoilPairView::default())
            .insert_resource(FocusedCoilPair::default())
            .insert_resource(HoveredCoilPair::default())
            .insert_resource(DimNonOverlapping::default())
            .insert_resource(materials)
            .add_systems(Update, apply_solid_color);
        app.world_mut().spawn((
            CoilSolidTag {
                mesh_id: "banana_coil_1".to_string(),
                design_id: None,
                fallback_group: Group::CadCoil,
            },
            MeshMaterial3d(solid.clone()),
        ));
        let alpha_of = |app: &App| {
            app.world()
                .resource::<Assets<ClipMaterial>>()
                .get(&solid)
                .expect("test material exists")
                .base
                .base_color
                .alpha()
        };

        // Focus a pair this solid is not part of: it de-emphasises to 0.18.
        app.world_mut()
            .resource_mut::<FocusedCoilPair>()
            .set("3", "5");
        app.update();
        assert!(
            (alpha_of(&app) - 0.18).abs() < 1e-6,
            "an unfocused solid should dim, got alpha {}",
            alpha_of(&app)
        );

        // Drop the focus: the solid returns to the translucency its group declares.
        app.world_mut().resource_mut::<FocusedCoilPair>().clear();
        app.update();
        assert!(
            (alpha_of(&app) - base_alpha).abs() < 1e-6,
            "clearing the focus should restore the CAD solid's {base_alpha} alpha, got {}",
            alpha_of(&app)
        );
    }

    // --- flat shading ----------------------------------------------------------

    /// A unit cube with the topology the core's sweeps emit: one shared vertex per
    /// corner, so each corner is a genuine 90° edge between three faces.
    fn shared_vertex_cube() -> geom::Mesh {
        geom::Mesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 1.0, 1.0],
            ],
            indices: vec![
                0, 2, 1, 0, 3, 2, // -Z
                4, 5, 6, 4, 6, 7, // +Z
                0, 1, 5, 0, 5, 4, // -Y
                1, 2, 6, 1, 6, 5, // +X
                2, 3, 7, 2, 7, 6, // +Y
                3, 0, 4, 3, 4, 7, // -X
            ],
        }
    }

    /// Every corner of a shared-vertex box must render as a real edge: each triangle
    /// carries one axis-aligned face normal on all three of its corners. Old
    /// behaviour (`to_bevy_mesh`, asserted below as the contrast) averaged the three
    /// faces meeting at each cube corner into a (±0.577, ±0.577, ±0.577) diagonal —
    /// the smeared corner that reads as grey specular banding along a swept coil.
    #[test]
    fn edge_split_builder_emits_face_constant_normals_on_a_swept_box() {
        let split = to_bevy_mesh_edge_split(shared_vertex_cube());

        let normals = normals_of(&split);
        let positions = split
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .and_then(|values| values.as_float3())
            .expect("positions survive the split");
        assert_eq!(
            positions.len(),
            24,
            "each of the 8 corners splits into one vertex per face it touches"
        );
        let Some(Indices::U32(indices)) = split.indices() else {
            panic!("the split keeps an index buffer");
        };
        assert_eq!(indices.len(), 36, "the triangle set is unchanged");

        for (triangle, corners) in indices.chunks_exact(3).enumerate() {
            let face: Vec<[f32; 3]> = corners.iter().map(|&i| normals[i as usize]).collect();
            assert_eq!(
                [face[0], face[1]],
                [face[0], face[2]],
                "triangle {triangle} must carry one normal on all three corners"
            );
            let axes = face[0].iter().filter(|c| c.abs() > 0.999).count();
            assert_eq!(
                axes, 1,
                "triangle {triangle} normal {:?} should be an axis-aligned box face normal, \
                 not an averaged corner",
                face[0]
            );
        }

        let smooth_normals_of_the_same_box = normals_of(&to_bevy_mesh(shared_vertex_cube()));
        assert!(
            smooth_normals_of_the_same_box
                .iter()
                .all(|n| n.iter().all(|c| c.abs() > 0.1)),
            "the smooth builder still averages shared corners — that is why sharp sweeps \
             need the edge-split one"
        );
    }

    /// The other half of the contract: a gently curved run must NOT split, so a
    /// 1024-station sweep and the section's fillets keep both their smoothness and
    /// their shared vertices (de-indexing everything would cost ~6× the buffer).
    #[test]
    fn edge_split_leaves_a_gently_folded_quad_shared_and_smooth() {
        // Two triangles over a quad folded ~16° about the shared diagonal — well
        // under SHARP_EDGE_DEG.
        let gentle = geom::Mesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.2],
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
        };

        let split = to_bevy_mesh_edge_split(gentle);

        let positions = split
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .and_then(|values| values.as_float3())
            .expect("positions survive the split");
        assert_eq!(
            positions.len(),
            4,
            "a fold well under the sharp-edge threshold must keep its shared vertices"
        );
        let normals = normals_of(&split);
        assert_ne!(
            normals[0], normals[1],
            "the shared vertices average both faces; the flat-only corner does not"
        );
    }

    /// Two triangles over the unit quad, folded by `fold_deg` about their shared
    /// diagonal. The lift that produces the fold is solved from the fold itself, so
    /// the caller states the angle it means rather than a magic height.
    fn folded_quad(fold_deg: f32) -> geom::Mesh {
        let lift = ((1.0 / fold_deg.to_radians().cos().powi(2) - 1.0) / 2.0).sqrt();
        geom::Mesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, lift],
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
        }
    }

    /// Brackets [`SHARP_EDGE_DEG`] itself rather than only the (16°, 90°) extremes the
    /// two tests above pin: the measured outline turns by every angle in between, so
    /// moving the constant to 25° or 60° would change how the shipped section renders
    /// while leaving those tests green. Fails on either move.
    #[test]
    fn edge_split_brackets_the_sharp_edge_threshold() {
        let shared_vertex_count = |fold_deg: f32| {
            to_bevy_mesh_edge_split(folded_quad(fold_deg))
                .attribute(Mesh::ATTRIBUTE_POSITION)
                .and_then(|values| values.as_float3())
                .expect("positions survive the split")
                .len()
        };

        // Literal angles on purpose: expressing them as `SHARP_EDGE_DEG ± 10` would
        // follow the constant wherever it moved and pin nothing.
        assert_eq!(
            shared_vertex_count(30.0),
            4,
            "a 30° fold must stay one shared, smooth run"
        );
        assert_eq!(
            shared_vertex_count(50.0),
            6,
            "a 50° fold must split both vertices of the shared diagonal"
        );
    }

    fn normals_of(mesh: &Mesh) -> Vec<[f32; 3]> {
        mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
            .and_then(|values| values.as_float3())
            .expect("normals were computed")
            .to_vec()
    }
    // --- what the drawn pack owes the rest of the app ---------------------------
    //
    // The pack the app SPAWNS and the solid the audit MEASURES
    // (`scene::build_cached_audit`) are two consumers of one sweep. These tests pin
    // the three things the display owes — hard corners, a pickable triangle list,
    // and parting seams that sit on the surface it draws — and the one thing the
    // audit owes, its full station fidelity.

    /// A circular coil of `n` stations at the radius the MEASURED table was
    /// measured at, so the sweep exercises the real stepped outline. A circle has
    /// constant centerline curvature, which is deliberate: it isolates the
    /// outline-interpolation error (the term that carries the steps) from the
    /// centerline chord error.
    fn measured_ring(id: &str, n: usize) -> Coil {
        let r0 = MEASURED.frame_winding_r0_m();
        let points = (0..n)
            .map(|i| {
                let t = std::f64::consts::TAU * i as f64 / n as f64;
                [r0 * t.cos(), r0 * t.sin(), 0.1]
            })
            .collect();
        Coil::new(id.to_string(), points)
    }

    fn measured_ring_params() -> Params {
        Params {
            bracket_w_mm: hbt_clearance_core::STEP_52MM_WIDTH_MM,
            bracket_d_mm: hbt_clearance_core::STEP_52MM_DEPTH_MM,
            section_shape: SectionShape::MeasuredStep52mm,
            winding_r0: MEASURED.frame_winding_r0_m(),
            ..Params::default()
        }
    }

    /// One visible design holding one coil, plus the scene coil set it produces —
    /// [`two_designs`] for the two-design case.
    fn one_design(coil: Coil, params: Params) -> (LoadedJsonDesigns, Coils) {
        let mut designs = LoadedJsonDesigns::default();
        designs.add(
            crate::state::LoadedDesignInfo::none(),
            params,
            CoilSet::from_coils(vec![coil]),
            None,
        );
        let coils = Coils(designs.visible_coils());
        (designs, coils)
    }

    fn positions_of(mesh: &Mesh) -> Vec<[f32; 3]> {
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)
            .and_then(|values| values.as_float3())
            .expect("display meshes carry float3 positions")
            .to_vec()
    }

    fn indices_of(mesh: &Mesh) -> Vec<u32> {
        let Some(Indices::U32(indices)) = mesh.indices() else {
            panic!("display meshes keep a u32 index buffer");
        };
        indices.clone()
    }

    /// The one spawned as-built pack mesh of a single-design app, as an asset.
    fn spawned_pack(app: &mut App) -> Mesh {
        let mut query = app.world_mut().query::<(&CoilTag, &Mesh3d)>();
        let world = app.world();
        let meshes = world.resource::<Assets<Mesh>>();
        let mut packs: Vec<Mesh> = query
            .iter(world)
            .filter(|(tag, _)| tag.kind == CoilKind::Frame)
            .map(|(_, mesh)| meshes.get(&mesh.0).expect("pack mesh inserted").clone())
            .collect();
        assert_eq!(packs.len(), 1, "the single-design app spawns one pack");
        packs.remove(0)
    }

    /// How many positions in `mesh` carry more than one distinct normal — the
    /// signature of edge-splitting, which is the only thing that puts two vertices
    /// with different normals at one point in space.
    fn creased_position_count(mesh: &Mesh) -> usize {
        let normals = normals_of(mesh);
        let mut by_position: HashMap<[u32; 3], HashSet<[u32; 3]>> = HashMap::new();
        for (position, normal) in positions_of(mesh).iter().zip(&normals) {
            by_position
                .entry([
                    position[0].to_bits(),
                    position[1].to_bits(),
                    position[2].to_bits(),
                ])
                .or_default()
                .insert([
                    normal[0].to_bits(),
                    normal[1].to_bits(),
                    normal[2].to_bits(),
                ]);
        }
        by_position
            .values()
            .filter(|normals| normals.len() > 1)
            .count()
    }

    /// The as-built pack the app SPAWNS must still go through
    /// [`to_bevy_mesh_edge_split`], so the section's corners render hard instead of
    /// being averaged into the grey specular banding the split builder exists to
    /// remove. Nothing else asserts which builder the spawn path picks: a refactor
    /// could route the pack through the smooth [`to_bevy_mesh`] and leave every
    /// other test in this module green.
    ///
    /// Anchored on the two things only the split can produce — a vertex count ABOVE
    /// the source sweep's, and positions carrying more than one normal — rather than
    /// on a per-crease rule: [`split_sharp_edges`] assigns smoothing groups greedily
    /// against each group's first face, so a fan of faces around one vertex can share
    /// a group even where two of its members turn more than [`SHARP_EDGE_DEG`] apart.
    /// Both assertions fail if the display is ever routed through the smooth
    /// [`to_bevy_mesh`], which leaves the vertex set exactly as the sweep emitted it.
    /// The threshold's own semantics are pinned separately, on synthetic folds, by
    /// [`edge_split_brackets_the_sharp_edge_threshold`].
    #[test]
    fn the_spawned_as_built_pack_still_renders_its_corners_hard() {
        let coil = measured_ring("banana_001", 64);
        let params = measured_ring_params();
        let (designs, coils) = one_design(coil.clone(), params.clone());
        let mut app = coil_display_app(designs, coils);
        let pack = spawned_pack(&mut app);

        // The same sweep the spawn path builds from, through the OTHER builder. The
        // clash verdict is resolved the way `rebuild_coils` resolves it, so both
        // meshes carry the same accessories and the vertex counts compare like for
        // like — on this ring the verdict is non-empty, and a reference built at an
        // assumed-empty one would be a different solid.
        let verdict = crate::scene::cached_clash_verdict(
            &crate::scene::CoilAuditCache::default(),
            &coil,
            &params,
        );
        let smooth = to_bevy_mesh(geom::coil_assembly_mesh_with_verdict(
            &coil, &params, &verdict,
        ));
        assert!(
            positions_of(&pack).len() > positions_of(&smooth).len(),
            "the spawned pack has {} vertices against the sweep's own {} — the split added \
             none, so the display is being smooth-shaded rather than edge-split",
            positions_of(&pack).len(),
            positions_of(&smooth).len()
        );
        assert!(
            creased_position_count(&pack) > 0,
            "no position in the spawned pack carries two normals; its corners are averaged, \
             not creased"
        );
        assert_eq!(
            creased_position_count(&smooth),
            0,
            "the smooth builder must be the contrast here — if it also creases, this test \
             proves nothing about which builder the display uses"
        );
    }

    /// The picker raycasts the drawn mesh, so the display pack must stay a
    /// positions + `u32` indices triangle list that `ray_mesh_intersection` can hit,
    /// and it must be the AS-BUILT SOLID it claims to be.
    ///
    /// Anchored on the distance to a reference sweep of the same coil rather than on
    /// a range: "somewhere between the ray origin and the coil" is satisfied by any
    /// geometry at all in that 5 m, and the plain centerline [`geom::tube`] passes it
    /// (measured 4.894 against the pack's 4.8934603 — a 5.4e-4 m separation, so the
    /// 1e-4 tolerance has ~5x margin, not the 100x a looser reading would suggest).
    /// Equality with the reference is what
    /// makes the assertion about the pack. It deliberately does NOT separate the
    /// smooth from the edge-split builder — both carry the same positions, and picking
    /// reads no normals, so both measure 4.8934603; which builder the display uses is
    /// [`the_spawned_as_built_pack_still_renders_its_corners_hard`]'s subject.
    ///
    /// Not covered: `RenderAssetUsages`. Both builders ask for `default()` (RENDER +
    /// MAIN world), and narrowing either to `RENDER_WORLD` would drop the positions
    /// the picker reads on a real frame while leaving this test green — the asset it
    /// pulls out of `Assets<Mesh>` is the pre-upload copy either way.
    #[test]
    fn the_spawned_as_built_pack_is_still_ray_pickable() {
        use bevy::picking::mesh_picking::ray_cast::{ray_mesh_intersection, Backfaces};

        let coil = measured_ring("banana_001", 64);
        let params = measured_ring_params();
        let (designs, coils) = one_design(coil.clone(), params.clone());
        let mut app = coil_display_app(designs, coils);
        let pack = spawned_pack(&mut app);

        assert_eq!(
            pack.primitive_topology(),
            PrimitiveTopology::TriangleList,
            "the picker walks index triples as triangles; any other topology silently \
             misreads the buffer"
        );

        let r0 = MEASURED.frame_winding_r0_m() as f32;
        // Straight down the -Z axis at the ring's crown, which sits at z = 0.1.
        let ray = Ray3d::new(Vec3::new(r0, 0.0, 5.0), Dir3::NEG_Z);
        let cast = |mesh: &Mesh| {
            ray_mesh_intersection(
                ray,
                &bevy::math::Affine3A::IDENTITY,
                &positions_of(mesh),
                None,
                Some(&indices_of(mesh)),
                None,
                Backfaces::Include,
            )
        };

        // The same solid `rebuild_coils` sweeps, at the verdict it resolves.
        let verdict = crate::scene::cached_clash_verdict(
            &crate::scene::CoilAuditCache::default(),
            &coil,
            &params,
        );
        let reference = to_bevy_mesh_edge_split(geom::coil_assembly_mesh_with_verdict(
            &coil, &params, &verdict,
        ));
        let expected = cast(&reference)
            .expect("the reference sweep is hit by the same ray")
            .distance;
        let hit = cast(&pack).expect("a ray through the coil must hit the drawn pack");
        assert!(
            (hit.distance - expected).abs() <= 1e-4,
            "the ray reaches the drawn pack at {} m but the as-built sweep's own surface at \
             {expected} m — the display is spawning some other solid (the bare centerline tube \
             measures 4.894 here, 5.4e-4 m away)",
            hit.distance
        );
    }

    /// Squared distance from `p` to the triangle `abc` (Ericson, *Real-Time Collision
    /// Detection*, §5.1.5): the Voronoi-region walk, so a point off a vertex or an
    /// edge is measured against that feature rather than the face plane.
    fn point_triangle_dist2(p: DVec3, a: DVec3, b: DVec3, c: DVec3) -> f64 {
        let (ab, ac, ap) = (b - a, c - a, p - a);
        let (d1, d2) = (ab.dot(ap), ac.dot(ap));
        if d1 <= 0.0 && d2 <= 0.0 {
            return (p - a).length_squared();
        }
        let bp = p - b;
        let (d3, d4) = (ab.dot(bp), ac.dot(bp));
        if d3 >= 0.0 && d4 <= d3 {
            return (p - b).length_squared();
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            let v = d1 / (d1 - d3);
            return (p - (a + ab * v)).length_squared();
        }
        let cp = p - c;
        let (d5, d6) = (ab.dot(cp), ac.dot(cp));
        if d6 >= 0.0 && d5 <= d6 {
            return (p - c).length_squared();
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            let w = d2 / (d2 - d6);
            return (p - (a + ac * w)).length_squared();
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
            let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
            return (p - (b + (c - b) * w)).length_squared();
        }
        let denom = 1.0 / (va + vb + vc);
        let v = vb * denom;
        let w = vc * denom;
        (p - (a + ab * v + ac * w)).length_squared()
    }

    /// Largest distance, in mm, from any parting-seam ring vertex to the SURFACE of
    /// `pack` — how far the drawn seams float off the drawn solid.
    ///
    /// Measured against the triangles, not the vertices: a nearest-vertex metric
    /// would grow with the station pitch for reasons that have nothing to do with
    /// the seam leaving the surface. Only candidate triangles near each ring are
    /// tested (the mesh is a tube; a ring's neighbourhood is a short band of it),
    /// which is what keeps this affordable on a 1024-station coil.
    fn seam_float_mm(coil: &Coil, params: &Params, pack: &geom::Mesh) -> f64 {
        const BAND_M: f64 = 0.06;
        let frames = coil_frames(coil, params.winding_r0);
        let vertices: Vec<DVec3> = pack
            .positions
            .iter()
            .map(|p| DVec3::new(p[0] as f64, p[1] as f64, p[2] as f64))
            .collect();

        let mut worst: f64 = 0.0;
        for ring in parting_rings(&MEASURED, &coil.points, &frames) {
            let ring: Vec<DVec3> = ring.iter().map(|p| DVec3::from(*p)).collect();
            let centroid = ring.iter().fold(DVec3::ZERO, |acc, p| acc + *p) / ring.len() as f64;
            // The band of the tube around this joint, as triangle indices.
            let near: Vec<[u32; 3]> = pack
                .indices
                .chunks_exact(3)
                .filter(|t| {
                    t.iter()
                        .any(|&v| (vertices[v as usize] - centroid).length() < BAND_M)
                })
                .map(|t| [t[0], t[1], t[2]])
                .collect();
            assert!(
                !near.is_empty(),
                "no pack triangles within {BAND_M} m of a seam ring — the band filter is wrong, \
                 not the geometry"
            );
            for point in &ring {
                let nearest = near
                    .iter()
                    .map(|t| {
                        point_triangle_dist2(
                            *point,
                            vertices[t[0] as usize],
                            vertices[t[1] as usize],
                            vertices[t[2] as usize],
                        )
                    })
                    .fold(f64::INFINITY, f64::min)
                    .sqrt();
                worst = worst.max(nearest);
            }
        }
        worst * 1000.0
    }

    /// The largest distance, in mm, that the joint-to-station snap can put between a
    /// seam ring and the sweep's own ring at that station — the whole of what the
    /// float is made of, re-derived here from the section table alone.
    ///
    /// `parting_rings` snaps each joint's `s` to the nearest centerline station `i`
    /// and draws `section_at(s_joint)` at that station's origin and frame; the sweep
    /// plants its ring at the SAME origin and frame but at `section_at(fractions[i])`.
    /// The two outlines are the same table read `|s_joint - fractions[i]|` apart, so
    /// vertex `k` of the seam sits exactly that far from vertex `k` of a ring the
    /// surface passes through — and no farther from the surface than that.
    fn seam_snap_residue_mm(coil: &Coil) -> f64 {
        let fractions = hbt_clearance_core::step_shape::arc_fractions(&coil.points);
        MEASURED
            .parting_line()
            .s
            .iter()
            .flat_map(|&s| {
                let target = s.rem_euclid(1.0);
                let station = (0..fractions.len())
                    .min_by(|&a, &b| {
                        let gap = |i: usize| {
                            let raw = (fractions[i] - target).abs();
                            raw.min(1.0 - raw)
                        };
                        gap(a).total_cmp(&gap(b))
                    })
                    .expect("a coil with points has stations");
                let drawn = MEASURED.section_at(s);
                let swept = MEASURED.section_at(fractions[station]);
                drawn
                    .into_iter()
                    .zip(swept)
                    .map(|(a, b)| ((a.0 - b.0).hypot(a.1 - b.1)) * 1000.0)
                    .collect::<Vec<f64>>()
            })
            .fold(0.0, f64::max)
    }

    /// The parting seams are drawn as an overlay on the pack surface, so they have to
    /// stay registered with the solid underneath them.
    ///
    /// They do NOT sit exactly on it, and that is not a bug — it is entirely the
    /// joint-to-station snap residue [`seam_snap_residue_mm`] derives. The float is
    /// therefore a property of how far each joint's `s` happens to land from a
    /// station's arc fraction, NOT of mesh resolution, and it is not monotone in
    /// station count. Measured on [`measured_ring`], in mm:
    ///
    /// | stations | 256  | 512  | 1000 | 1023 | 1024 | 1025 | 1100 | 1200 | 2048 | 4096 |
    /// | float    | 1.12 | 0.17 | 0.09 | 0.13 | 0.17 | 0.21 | 0.26 | 0.15 | 0.17 | 0.01 |
    ///
    /// 1000 stations floats less than 1024, so this does not shrink with density. The
    /// equal readings at 512/1024/2048 are a dyadic coincidence rather than a plateau:
    /// each of those counts has a station at the same dyadic fraction 0.943359375
    /// (483/512, 966/1024, 1932/2048), so `nearest_fraction` snaps the dominant
    /// s = 0.943133 joint to the identical place and holds its gap at 2.26375e-4 in all
    /// three. Pinned at **256 stations, the density of the `o32_*.viewer.json` sidecars**,
    /// where the seams float ~1.12 mm — 6.8x what a 1024-station coil would suggest.
    /// There is no single delivered density to pin to: `assets/sample_coils.csv` and
    /// DATABASE `biot_savart_opt.json` carry 128 stations, the sidecars 256. 128 floats
    /// MORE, not less (its snap gap is 2.18e-3 against 256's 1.73e-3), so this fixture
    /// is the milder of the two real cases, not a worst case.
    ///
    /// Asserted as a BOUND against the mechanism rather than as a constant: unifying
    /// the two `section_at` evaluations would drive the float toward 0, which is the
    /// seams getting BETTER, and an equality pin would have failed on it just as loudly
    /// as on a regression.
    ///
    /// What that bound does and does not separate, measured by mutating
    /// [`hbt_clearance_core::step_shape::parting_rings`] at 256 stations against a
    /// 1.4884 mm residue. Caught: anything that takes the seam OFF the tube — swapping
    /// the frame's tangential and radial axes puts it 25.8442 mm out. Not caught, and
    /// deliberately so: anything that slides it ALONG the tube, because the seam is
    /// then still registered with the solid, which is all this claims. Snapping the
    /// joint to the next station over, reading the table 0.02 in `s` away, and lifting
    /// the ring 1 mm along the tangent all stay under the residue. Sweep coarsening is
    /// in that second group too — a circle decimates onto the same circle, so drawing
    /// 256-station seams over a 64-station pack measures 1.0861 mm, BELOW the
    /// full-density reading.
    #[test]
    fn parting_seams_stay_registered_with_the_drawn_pack() {
        let coil = measured_ring("banana_001", 256);
        let params = measured_ring_params();

        // The verdict `rebuild_coils` resolves, not an assumed-empty one: an empty
        // verdict makes the builder append the accessory solids, which is a different
        // solid from the conductor-only pack the app draws for this ring (nine of its
        // accessories clash). It happens not to move this number — the nearest
        // accessory sits 0.104 m of arc from the nearest joint, well outside
        // `seam_float_mm`'s 0.06 m band, and both readings are 1.122773 mm — but the
        // reference has to be the solid under the seams regardless.
        let verdict = crate::scene::cached_clash_verdict(
            &crate::scene::CoilAuditCache::default(),
            &coil,
            &params,
        );
        let pack = geom::coil_assembly_mesh_with_verdict(&coil, &params, &verdict);
        let float = seam_float_mm(&coil, &params, &pack);
        let residue = seam_snap_residue_mm(&coil);

        assert!(
            float <= residue + F32_POSITION_SLACK_MM,
            "parting seams float {float:.4} mm off the swept pack, past the {residue:.4} mm the \
             joint-to-station snap can account for: the seams and the surface are no longer \
             built from the same stations, origins, frames and section table. (A float BELOW \
             the residue is fine — 0 would mean the two `section_at` evaluations had been \
             unified, and the seams now sit exactly on the solid.)"
        );
    }

    /// Slack for comparing a distance derived from the pack's f32 render positions
    /// against an f64 bound derived from the section table. Each f32 coordinate at the
    /// ~0.9 m radius these coils live at carries up to ~1.1e-4 mm of representation
    /// error, and the point-triangle walk combines a handful of them; 0.005 mm is ~45x
    /// that, and two orders below the ~1.1 mm the residue itself is at shipping
    /// density, so it cannot mask a real divergence. The margin it guards is not tight
    /// in practice — the measured float is ~75% of the residue — so this only has to
    /// keep f32 noise from turning an exact tie into a failure.
    const F32_POSITION_SLACK_MM: f64 = 0.005;

    /// The audit must not have moved. The audited trimesh reaches
    /// [`geom::coil_assembly_mesh_with_verdict`] by one of two routes, and this pins
    /// the sweep both of them open on:
    ///
    /// - DEGRADED coils (a non-empty clash verdict — which is every measured-shape
    ///   banana coil measured so far, this ring included at nine clashing accessories):
    ///   `scene::build_cached_audit` takes `coil_assembly_from_params_framed`'s
    ///   `oriented`, the conductor trimesh the clash check already built.
    /// - Every other coil — parametric, umbilic, or measured-shape with accessories
    ///   that seat clear: that constructor returns `oriented: None`, so
    ///   `scene::build_audit_coils` backfills the trimesh itself from
    ///   `coil_assembly_mesh_with_verdict(coil, params, &entry.clashing)`.
    ///
    /// The station-count guarantee holds either way, because both constructors open on
    /// the same [`geom::u_channel_from_params_framed`] call and neither thins it: the
    /// verdict decides only whether the accessory solids are appended.
    ///
    /// What this pins is that SHARED sweep. A display-only level of detail applied at
    /// a display call site — decimating the mesh `rebuild_coils` spawns, say — would
    /// not trip it; the guard is against thinning the sweep both consumers read, which
    /// is the version of that change that would silently move a clearance number.
    #[test]
    fn the_audited_solid_still_sweeps_every_station() {
        let stations = 1024;
        let coil = measured_ring("banana_001", stations);
        let params = measured_ring_params();

        // Conductor only (a non-empty verdict), so the count is the sweep's alone and
        // the appended accessory solids cannot mask a thinned sweep.
        let degraded = [("inlet".to_string(), 1usize)];
        let audited = geom::coil_assembly_mesh_with_verdict(&coil, &params, &degraded);

        assert_eq!(
            audited.positions.len(),
            stations * MEASURED.vertex_count(),
            "the audited sweep must still carry one full {}-vertex ring per station",
            MEASURED.vertex_count()
        );
    }
}
