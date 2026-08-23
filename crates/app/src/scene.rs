//! GLB load + per-group machine render.
//!
//! The `hbt_assembly.glb` and `bananas_from_step.glb` carry geometry but no app
//! materials, so we walk their named nodes, map each name → `Group`, and spawn the
//! node's mesh under `MachineRoot` with the group's [`ClipMaterial`] (a
//! `StandardMaterial` plus the cutaway clip plane), `GroupTag`, `PartLabel`, and
//! default visibility. We use the named-node path (not bare `SceneRoot`) so the
//! mapping is explicit per node and the node's own transform is applied — the
//! nodes are identity in these assets, but applying the transform keeps us correct
//! regardless.
//!
//! On load we also harvest every static-hardware group's triangle data (in the
//! coils' physical metre frame — the node transform only, NOT the render
//! `MachineRoot` rotation — so the swept-solid interference engine, which assumes
//! coils and structures share one frame, registers them correctly) and prebuild
//! the parry shapes **once** into [`MachineMeshes::shapes`]; every async report
//! job shares them by `Arc`. A PreUpdate system then keeps [`Clearance`] +
//! [`Interference`] in sync with the coils.

use crate::coil_pairs::{build_coil_pair_view, CrossFamilySummary};
use crate::coils::to_bevy_mesh;
use crate::contact_status::{status_measure_text, TargetRowStatus};
use crate::materials::{clip_material, ClipMaterial};
use crate::orient::AidGizmos;
use crate::palette::Severity;
use crate::state::{design_group_of, design_id_of_scene_coil, LoadedDesignId};
use crate::state::{
    hit_target_keys, nice_label, AppParams, CadDeviation, Clearance, CoilSolidTag, Coils,
    CoilsChanged, Group, GroupTag, HardwareContacts, Interference, LoadedDesignInfo,
    LoadedJsonDesigns, MachineMeshes, MachineRoot, PartLabel, ReportComputeStatus, ShellLayout,
    ShellSegment, ViolationFilter,
};
use bevy::ecs::system::SystemParam;
use bevy::gltf::{Gltf, GltfMesh, GltfNode};
use bevy::prelude::*;
use bevy::tasks::{block_on, futures_lite::future, AsyncComputeTaskPool, Task};
use hbt_clearance_core::coils::{coincident_index_pairs, COINCIDENT_CENTERLINE_TOL_M};
use hbt_clearance_core::{
    cad_surface_deviation, compute_grouped, geom, oriented_coil_trimesh, shell_outboard_segments,
    translated_fused_mesh, AuditCoil, CadDeviationError, CadDeviationReport, ClearanceReport, Coil,
    CoilAuditKey, CoilFamily, CoilPairSeverity, CoilSet, HardwareGroup, HardwareSeverity,
    HardwareTarget, HardwareViolation, InterferenceReport, MachineShapes, TriMesh,
    HARDWARE_NEAR_MISS_MM,
};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Spawns the Z-up→Y-up `MachineRoot` and kicks off the GLB load at startup, then
/// skins + spawns each named machine mesh under the root once the asset is ready,
/// harvests the vessel/shell surfaces, and recomputes clearance + interference.
pub struct ScenePlugin;

impl Plugin for ScenePlugin {
    fn build(&self, app: &mut App) {
        let worker = ReportComputeWorker::default();
        app.insert_resource(worker.trimesh_cache.clone());
        app.insert_resource(worker)
            .init_resource::<ViolationMarkerAssets>()
            .init_resource::<CoincidentVisibleDesigns>()
            .add_systems(Startup, setup_root_and_load)
            .add_systems(
                Update,
                (
                    spawn_machine_when_loaded,
                    tint_hardware_on_violations,
                    apply_group_isolation,
                    respawn_violation_markers,
                    draw_nearest_coil_regions,
                ),
            )
            .add_systems(
                PreUpdate,
                (
                    sync_shell_layout,
                    // After picking, so a `CoilsChanged` written by a click
                    // observer (per-design visibility) is read in the frame the
                    // click landed instead of racing the display rebuild.
                    recompute_reports
                        .after(sync_shell_layout)
                        .after(bevy::picking::PickingSystems::Last),
                    flag_coincident_visible_designs.after(bevy::picking::PickingSystems::Last),
                ),
            );
    }
}

/// The coil audit cache as a standalone resource, shared between the report
/// worker (its owner) and the display rebuild in `coils.rs`: whichever side
/// first touches a new (coil, params) pays the constructor once; the other
/// reuses trimesh + verdict.
#[derive(Resource, Clone, Default)]
pub(crate) struct CoilAuditCache(pub(crate) Arc<Mutex<HashMap<u64, CachedAudit>>>);

#[derive(Resource, Default)]
struct ReportComputeWorker {
    next_job_id: u64,
    pending_job_id: Option<u64>,
    /// Inputs the in-flight job was scheduled for. A change that resolves to this
    /// same key needs no second job — the one already running answers it.
    pending_inputs: Option<ReportInputKey>,
    /// A superseded job stops early and yields nothing; see [`superseded`].
    pending_task: Option<Task<Option<ReportComputeResult>>>,
    /// Inputs that ALL FOUR report resources (`Clearance`, `Interference`,
    /// `HardwareContacts`, `CadDeviation`) currently describe, so a change
    /// resolving to the same key is a no-op. `None` while they are empty or
    /// invalidated. Sound because this module is their only runtime writer.
    current_inputs: Option<ReportInputKey>,
    /// Completed report sets, newest last, at most [`REPORT_MEMO_LEN`].
    memo: VecDeque<MemoizedReports>,
    /// Audit results (ORIENTED trimesh + clash verdict) keyed by a content
    /// hash of the INPUTS — coil geometry and envelope params — so a hit
    /// skips the assembly constructor entirely and an incremental design drop
    /// really does rebuild only the new coils (keying on the built mesh was
    /// measured to save only ~8%, because computing the key forced the
    /// constructor). The task prunes entries the latest job did not use, so
    /// the cache never outgrows one scene.
    ///
    /// `Mutex`, not `RwLock`: at most one job is *pending*, but a superseded
    /// job's future has no await points, so once polling starts it runs to
    /// completion even after its `Task` handle is dropped — two job bodies can
    /// overlap. Correctness never depends on the cache (every `AuditCoil`
    /// holds its own `Arc`), but an overlapping stale job's prune could evict
    /// entries the newer job just built, which is why pruning is gated on
    /// `live_job_id`.
    trimesh_cache: CoilAuditCache,
    /// The job whose result is still wanted, published to the running tasks:
    /// any task reading a different id has been superseded, so it stops at its
    /// next checkpoint and skips its prune ([`superseded`]).
    /// [`ReportComputeWorker::abandon_pending`] parks this at `next_job_id`, an
    /// id no running job holds, so an abandoned job stops too.
    live_job_id: Arc<AtomicU64>,
}

/// How many completed report sets are kept for restore. The working loop
/// alternates two designs' visibility (A→B→A→B), so 2 already removes the
/// recompute; 4 also covers those two designs against two shell layouts. Each
/// entry is one scene's reports (bounded by coil count), not its geometry.
const REPORT_MEMO_LEN: usize = 4;

/// One completed report set, restorable when its inputs come back. Held whole —
/// analytic clearance included — so a restore never recomputes part of the answer.
#[derive(Clone)]
struct MemoizedReports {
    key: ReportInputKey,
    clearance: ClearanceReport,
    interference: InterferenceReport,
    hardware: Option<Vec<HardwareViolation>>,
    cad_deviation: Option<Result<CadDeviationReport, CadDeviationError>>,
}

impl ReportComputeWorker {
    /// Abandon the in-flight job: its result no longer describes the scene.
    /// Dropping the `Task` cannot stop the body, so this also parks
    /// `live_job_id` at an id no running job holds.
    fn abandon_pending(&mut self) {
        self.pending_job_id = None;
        self.pending_inputs = None;
        self.pending_task = None;
        self.live_job_id.store(self.next_job_id, Ordering::Release);
    }

    fn memoized(&self, key: ReportInputKey) -> Option<&MemoizedReports> {
        self.memo.iter().find(|entry| entry.key == key)
    }

    /// Keep a completed report set, evicting the oldest past [`REPORT_MEMO_LEN`].
    /// A key already held is dropped rather than re-inserted: the reports are a
    /// pure function of the key, so the two entries are identical, and keeping
    /// the older one preserves insertion-ordered eviction.
    fn remember(&mut self, entry: MemoizedReports) {
        if self.memoized(entry.key).is_some() {
            return;
        }
        if self.memo.len() == REPORT_MEMO_LEN {
            self.memo.pop_front();
        }
        self.memo.push_back(entry);
    }
}

struct ReportComputeResult {
    job_id: u64,
    elapsed: Duration,
    interference: InterferenceReport,
    coil_pair_summary: CoilPairContactSummary,
    cad_deviation: Option<Result<CadDeviationReport, CadDeviationError>>,
    /// Per-coil coil↔hardware violations; always computed, since the shapes the
    /// job runs against are required to carry every static-hardware target.
    hardware_contacts: Option<Vec<HardwareViolation>>,
}

/// Handles to the loading GLBs + a one-shot "already spawned" latch.
#[derive(Resource)]
struct MachineAsset {
    assembly: Handle<Gltf>,
    bananas: Handle<Gltf>,
    generated: Handle<Gltf>,
    spawned: bool,
}

/// The Z-up physical frame → Y-up render frame rotation (`root.rotation.x = -π/2`
/// in the HTML), so the Y-up orbit camera frames the machine upright.
fn root_transform() -> Transform {
    Transform::from_rotation(Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2))
}

/// Spawn the parent `MachineRoot` and start loading the GLB asset.
fn setup_root_and_load(mut commands: Commands, asset_server: Res<AssetServer>) {
    commands.spawn((MachineRoot, root_transform(), Visibility::default()));
    commands.insert_resource(MachineAsset {
        assembly: asset_server.load::<Gltf>("hbt_assembly.glb"),
        bananas: asset_server.load::<Gltf>("bananas_from_step.glb"),
        generated: asset_server.load::<Gltf>("bananas_generated.glb"),
        spawned: false,
    });
}

/// The loaded glTF asset stores the system needs to read while spawning: the
/// `Gltf` graph and the `GltfMesh`/`GltfNode`/`Mesh` asset tables it indexes into.
/// Bundled so `spawn_machine_when_loaded` stays within clippy's argument budget.
#[derive(SystemParam)]
struct GltfAssets<'w> {
    gltfs: Res<'w, Assets<Gltf>>,
    gltf_meshes: Res<'w, Assets<GltfMesh>>,
    nodes: Res<'w, Assets<GltfNode>>,
}

/// Mutable render-asset tables used while the one-shot GLB spawn harvests source
/// meshes and creates the split shell meshes/materials.
#[derive(SystemParam)]
struct RenderAssets<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<ClipMaterial>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HarvestKind {
    Assembly,
    CadBananas,
    /// Sim-generated coil solids: rendered only, no surface harvested (they are
    /// coincident with the simsopt filament by construction, not a vessel/shell).
    Generated,
}

/// Once the `Gltf` is loaded, spawn each named node's mesh as a child of
/// `MachineRoot` with its per-group `ClipMaterial`, tags, and default visibility,
/// and harvest the vessel/shell surfaces into `MachineMeshes`. Runs at most once
/// (guarded by the `spawned` latch).
fn spawn_machine_when_loaded(
    mut commands: Commands,
    mut machine: ResMut<MachineAsset>,
    asset_server: Res<AssetServer>,
    assets: GltfAssets,
    mut render_assets: RenderAssets,
    mut machine_meshes: ResMut<MachineMeshes>,
    roots: Query<Entity, With<MachineRoot>>,
) {
    if machine.spawned {
        return;
    }
    // Wait for each GLB to *settle* — loaded with sub-assets (meshes), or confirmed
    // absent — before the one-shot spawn: the vessel/shell harvest below reads mesh
    // CPU data out of `Assets<Mesh>` directly, and the `spawned` latch means a
    // too-early read never retries. `hbt_assembly.glb` is proprietary CAD staged
    // outside the repo (see `build.rs`) and is legitimately missing on some builds;
    // a `Failed` load must still let the banana coils spawn, not block forever
    // waiting for an asset that will never arrive.
    if !gltf_settled(&asset_server, &machine.assembly)
        || !gltf_settled(&asset_server, &machine.bananas)
        || !gltf_settled(&asset_server, &machine.generated)
    {
        return;
    }
    let assembly = assets.gltfs.get(&machine.assembly);
    let bananas = assets.gltfs.get(&machine.bananas);
    let generated = assets.gltfs.get(&machine.generated);
    let Ok(root) = roots.single() else {
        return;
    };

    // Accumulate every static-hardware group's surface in the coils' physical
    // metre frame; the vessel + shells targets double as the interference
    // engine's structures. The CAD banana solids are accumulated separately for
    // centerline→surface deviation, not for hardware interference.
    let mut harvested = MeshHarvest::default();

    let assembly_nodes = assembly
        .map(|assembly| {
            spawn_gltf_nodes(
                &mut commands,
                assembly,
                &assets,
                &mut render_assets,
                root,
                HarvestKind::Assembly,
                &mut harvested,
            )
        })
        .unwrap_or(0);
    let cad_nodes = bananas
        .map(|bananas| {
            spawn_gltf_nodes(
                &mut commands,
                bananas,
                &assets,
                &mut render_assets,
                root,
                HarvestKind::CadBananas,
                &mut harvested,
            )
        })
        .unwrap_or(0);
    let generated_nodes = generated
        .map(|generated| {
            spawn_gltf_nodes(
                &mut commands,
                generated,
                &assets,
                &mut render_assets,
                root,
                HarvestKind::Generated,
                &mut harvested,
            )
        })
        .unwrap_or(0);

    let MeshHarvest {
        cad_coils,
        mut hardware,
        shell_mesh,
        shell_segments,
    } = harvested;
    machine_meshes.cad_coils = cad_coils;
    // Per-group contact targets in `Group::ALL` order (deterministic labels),
    // prebuilt into parry shapes once; every report job shares them by `Arc`.
    let targets: Vec<HardwareTarget> = HardwareGroup::STATIC_HARDWARE
        .into_iter()
        .filter_map(|group| {
            let scene_group = Group::from_hardware_group(group);
            let mesh = if scene_group == Group::Shells {
                shell_mesh.clone()?
            } else {
                hardware.remove(&scene_group)?.into_mesh()?
            };
            Some(HardwareTarget::new(group.key(), group.label(), mesh))
        })
        .collect();
    machine_meshes.static_hardware_targets = targets;
    machine_meshes.shell_segments = shell_segments;
    rebuild_machine_shapes(&mut machine_meshes, ShellLayout::Nominal);

    machine.spawned = true;
    info!(
        "machine spawned: {assembly_nodes} assembly nodes + {cad_nodes} CAD banana nodes + {generated_nodes} generated nodes; interference meshes ready={}; cad_surfaces={}",
        machine_meshes.ready(),
        machine_meshes.cad_coils.len()
    );
}

/// Whether a GLB handle has settled: loaded with its sub-asset dependencies, or
/// confirmed absent (load failed). A handle still `Loading`/`NotLoaded` has not
/// settled and must keep [`spawn_machine_when_loaded`] waiting.
fn gltf_settled(asset_server: &AssetServer, handle: &Handle<Gltf>) -> bool {
    asset_server.is_loaded_with_dependencies(handle)
        || matches!(
            asset_server.load_state(handle),
            bevy::asset::LoadState::Failed(_)
        )
}

fn spawn_gltf_nodes(
    commands: &mut Commands,
    gltf: &Gltf,
    assets: &GltfAssets,
    render_assets: &mut RenderAssets,
    root: Entity,
    harvest_kind: HarvestKind,
    harvested: &mut MeshHarvest,
) -> usize {
    let mut spawned_nodes = 0usize;

    for (name, node_handle) in gltf.named_nodes.iter() {
        let Some(node) = assets.nodes.get(node_handle) else {
            continue;
        };
        // Skip structural/no-mesh nodes silently (e.g. the trimesh exporter's 'world'
        // root frame). Only a node that actually carries a mesh but maps to no group
        // is a real manifest gap worth warning about.
        let Some(mesh_handle) = node.mesh.as_ref() else {
            continue;
        };
        let Some(group) = Group::from_node_name(name) else {
            warn!("GLB mesh node '{name}' has no group mapping; skipping");
            continue;
        };
        let Some(gltf_mesh) = assets.gltf_meshes.get(mesh_handle) else {
            continue;
        };

        // One material per GLB node (shared by all primitives in that node). Coil
        // solid tinting mutates this handle so each coil node can keep its own color.
        let material = render_assets.materials.add(clip_material(group.material()));
        let visibility = group.default_visibility();
        let label = nice_label(name);
        let mut cad_surface = MeshAccum::default();

        // The source GLB stores its shell solids in one node. Split the runtime
        // components so the selectable layout can move each solid by its own
        // radial/vertical 45° vector without modifying source CAD.
        if group == Group::Shells && harvest_kind == HarvestKind::Assembly {
            let mut shell_surface = MeshAccum::default();
            for primitive in &gltf_mesh.primitives {
                if let Some(mesh) = render_assets.meshes.get(&primitive.mesh) {
                    shell_surface.add(mesh, &node.transform);
                }
            }
            let Some(shell_mesh) = shell_surface.into_mesh() else {
                warn!("conducting-shell node '{name}' has no triangle surface");
                continue;
            };
            let shell_segments = shell_outboard_segments(shell_mesh.clone(), SHELL_TRAVEL_STEP_M);
            for (index, segment) in shell_segments.iter().enumerate() {
                commands.spawn((
                    Mesh3d(render_assets.meshes.add(to_bevy_mesh(segment.mesh.clone()))),
                    MeshMaterial3d(material.clone()),
                    Transform::IDENTITY,
                    visibility,
                    GroupTag(group),
                    PartLabel(format!("{label} {}", index + 1)),
                    ShellSegmentRender {
                        outboard_translation: Vec3::from_array(segment.outboard_translation),
                    },
                    ChildOf(root),
                ));
            }
            harvested.shell_mesh = Some(shell_mesh);
            harvested.shell_segments = shell_segments;
            spawned_nodes += 1;
            continue;
        }

        for primitive in &gltf_mesh.primitives {
            // Harvest triangles in the physical frame (node transform only). The
            // per-group `hardware` surfaces take only the shared static contact
            // inventory; render-only context groups such as `Group::Banana` still
            // map and draw, but are skipped here.
            if group.is_static_hardware() {
                if let Some(mesh) = render_assets.meshes.get(&primitive.mesh) {
                    harvested
                        .hardware
                        .entry(group)
                        .or_default()
                        .add(mesh, &node.transform);
                }
            }
            if group == Group::CadCoil && harvest_kind == HarvestKind::CadBananas {
                if let Some(mesh) = render_assets.meshes.get(&primitive.mesh) {
                    cad_surface.add(mesh, &node.transform);
                }
            }

            let mut entity = commands.spawn((
                Mesh3d(primitive.mesh.clone()),
                MeshMaterial3d(material.clone()),
                node.transform,
                visibility,
                GroupTag(group),
                PartLabel(label.clone()),
            ));
            if matches!(group, Group::CadCoil | Group::GeneratedCoil) {
                entity.insert(CoilSolidTag {
                    mesh_id: name.to_string(),
                    design_id: None,
                    fallback_group: group,
                });
            }
            entity.insert(ChildOf(root));
        }
        if group == Group::CadCoil && harvest_kind == HarvestKind::CadBananas {
            if let Some(mesh) = cad_surface.into_mesh() {
                harvested.cad_coils.push((name.to_string(), mesh));
            }
        }
        spawned_nodes += 1;
    }

    spawned_nodes
}

/// Named machine surfaces harvested from the loaded GLBs for computational
/// geometry. Kept separate from rendering so both outputs stay in the physical
/// metre frame.
#[derive(Default)]
struct MeshHarvest {
    cad_coils: Vec<(String, geom::Mesh)>,
    /// One surface per static-hardware group — the coil↔hardware contact targets.
    /// Accumulated across all GLBs by shared contact-inventory membership; the
    /// per-group split lets the contact report name which hardware a coil touches.
    hardware: HashMap<Group, MeshAccum>,
    /// Nominal combined shell surface, retained separately because the renderer
    /// splits the source node into independently movable solids.
    shell_mesh: Option<geom::Mesh>,
    shell_segments: Vec<ShellSegment>,
}

/// Marks one runtime-rendered shell solid with the translation used by the
/// selectable outboard layout. The mesh itself remains nominal; this transform
/// changes only when the layout resource changes.
#[derive(Component, Debug, Clone, Copy)]
struct ShellSegmentRender {
    outboard_translation: Vec3,
}

/// One outboard shell-travel increment, in metres, measured along the shell's
/// 45° path. The split/translate geometry itself lives in
/// `hbt_clearance_core::shell_layout` (shared with the headless audit CLIs,
/// which take arbitrary travels).
const SHELL_TRAVEL_STEP_M: f32 = 0.005;

fn shell_mesh_for_layout(segments: &[ShellSegment], layout: ShellLayout) -> geom::Mesh {
    translated_fused_mesh(segments, layout.displacement_factor())
}

fn rebuild_machine_shapes(machine_meshes: &mut MachineMeshes, layout: ShellLayout) {
    let mut targets = machine_meshes.static_hardware_targets.clone();
    if let Some(shell_target) = targets
        .iter_mut()
        .find(|target| target.key == HardwareGroup::Shells.key())
    {
        shell_target.mesh = shell_mesh_for_layout(&machine_meshes.shell_segments, layout);
    }
    machine_meshes.shapes = match MachineShapes::build(&targets) {
        Ok(shapes) => Some(Arc::new(shapes)),
        Err(err) => {
            warn!("static hardware shapes unavailable; no interference reports: {err}");
            None
        }
    };
    machine_meshes.applied_shell_layout = Some(layout);
}

/// Apply the selected layout to the render solids and rebuild the shell contact
/// target in the same physical frame, so the scene and swept-solid reports agree.
fn sync_shell_layout(
    layout: Res<ShellLayout>,
    mut machine_meshes: ResMut<MachineMeshes>,
    mut shell_segments: Query<(&ShellSegmentRender, &mut Transform)>,
) {
    if machine_meshes.shell_segments.is_empty()
        || machine_meshes.applied_shell_layout == Some(*layout)
    {
        return;
    }
    for (segment, mut transform) in &mut shell_segments {
        transform.translation = segment.outboard_translation * layout.displacement_factor();
    }
    rebuild_machine_shapes(&mut machine_meshes, *layout);
}

/// Recompute the clearance + interference reports — but only for a real loaded
/// design. On the bundled boot scene (`LoadedDesignInfo::is_bundled_default`) the
/// pipeline stays idle and every report is left empty, so the reference geometry
/// renders without any contact/clearance verdict. Once a design is loaded, runs
/// the analytic clearance every time the coils change (it never needs the machine
/// meshes), and the swept-solid interference once the machine meshes are available
/// and either the coils changed or interference has not yet been computed. Cheap +
/// idempotent: it does nothing on a steady-state frame.
///
/// A change that resolves to a [`ReportInputKey`] already answered costs nothing:
/// the reports on hand stay, an in-flight job for the same key is left to finish,
/// and a previously completed set is restored from the memo. Only genuinely new
/// inputs invalidate and schedule — a hide→show visibility round trip rebuilds
/// byte-identical coils and used to re-run the whole audit.
#[derive(SystemParam)]
struct ReportCtx<'w> {
    /// Per-design `Params` source, so each coil is swept at its own design's
    /// section instead of the whole scene collapsing onto one design's contract.
    loaded_jsons: Res<'w, LoadedJsonDesigns>,
    clearance: ResMut<'w, Clearance>,
    interference: ResMut<'w, Interference>,
    hardware: ResMut<'w, HardwareContacts>,
    cad_deviation: ResMut<'w, CadDeviation>,
    worker: ResMut<'w, ReportComputeWorker>,
    status: ResMut<'w, ReportComputeStatus>,
}

/// Content hash of every input the report pipeline reads. Equal keys mean the
/// reports would come out identical, which is what lets an unchanged scene reuse
/// them instead of re-running the ~0.6 s audit. A missed input would show a stale
/// verdict, so whole structs are hashed, never the subset today's math happens to
/// read — see [`ReportInputs::resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReportInputKey(u64);

/// The report pipeline's resolved inputs: the per-coil values the job will consume,
/// the audit cache's retention set, and the [`ReportInputKey`] of the values that
/// shape the result. Resolved once per decision and then handed to the job, so the
/// key can never describe inputs other than the ones the job ran on.
struct ReportInputs {
    /// Each coil swept at ITS OWN design's section (see [`start_report_job`]).
    coil_params: Vec<hbt_clearance_core::Params>,
    audit_keys: Vec<CoilAuditKey>,
    /// [`coil_audit_cache_key`] for every coil the app has LOADED — hidden designs
    /// included — which is the audit cache's retention set (see
    /// [`build_audit_coils`]). Not part of [`Self::key`]: retention decides what a
    /// later job can reuse, never what this job reports.
    loaded_cache_keys: HashSet<u64>,
    key: ReportInputKey,
}

impl ReportInputs {
    fn resolve(
        loaded_jsons: &LoadedJsonDesigns,
        coils: &CoilSet,
        params: &hbt_clearance_core::Params,
        machine_meshes: &MachineMeshes,
    ) -> Self {
        let coil_params = loaded_jsons.coil_design_params(coils, params);
        let audit_keys = LoadedJsonDesigns::coil_audit_keys(coils);
        // `display_coils` is the one enumeration of every loaded coil at the params
        // it is built and audited at, so the retention set follows the scene rather
        // than this job's visible subset — and shrinks with it when a design is
        // dropped or re-parameterised. It materialises those coils (~0.25 MB of
        // points on a ten-coil 1024-station scene, ~1 MB if those coils carry frames,
        // which only umbilic ones do) to derive u64 keys it then throws away;
        // borrowing instead would need a second spelling of "loaded coil at its
        // params", because `coil_audit_cache_key` hashes the SCENE id and only
        // `scene_coil` mints one. One definition is worth the clone on a path that
        // already clones the coil set twice.
        let loaded_cache_keys = loaded_jsons
            .display_coils(coils, params)
            .iter()
            .map(|display| coil_audit_cache_key(&display.coil, &display.params))
            .collect();

        let mut hasher = DefaultHasher::new();
        coils.len().hash(&mut hasher);
        for ((coil, coil_params), audit_key) in coils.iter().zip(&coil_params).zip(&audit_keys) {
            // The audited solid is pure in these inputs — the same claim the audit
            // cache is built on — so the swept report is too.
            coil_audit_cache_key(coil, coil_params).hash(&mut hasher);
            // Pair identity: which coils the cross-design rule measures against
            // which. Derived from the ids today, hashed explicitly so a future
            // derivation cannot silently drop out of the key.
            audit_key.design.hash(&mut hasher);
            match audit_key.family {
                CoilFamily::Banana => 0u8,
                CoilFamily::Umbilic => 1u8,
            }
            .hash(&mut hasher);
        }
        hash_scene_params(params, &mut hasher);
        hash_machine_inputs(machine_meshes, &mut hasher);

        ReportInputs {
            coil_params,
            audit_keys,
            loaded_cache_keys,
            key: ReportInputKey(hasher.finish()),
        }
    }
}

/// Hash the scene-wide `Params` — every field, by destructuring rather than by
/// picking the ones `compute_grouped` reads today, so adding a field breaks this
/// function instead of quietly producing a stale report. Over-hashing costs at
/// most one redundant recompute; under-hashing shows a wrong verdict.
fn hash_scene_params(params: &hbt_clearance_core::Params, hasher: &mut impl Hasher) {
    let hbt_clearance_core::Params {
        units,
        run_id,
        vessel_r0,
        vessel_a,
        shell_r0,
        shell_a,
        winding_r0,
        winding_a,
        bracket_w_mm,
        bracket_d_mm,
        bracket_d_offset_mm,
        section_shape,
        umb_jacket_w_mm,
        umb_jacket_d_mm,
        cable_d_mm,
        cc_limit_mm,
        cc_surface_limit_mm,
        coil_plasma_limit_mm,
        tf_ka,
    } = params;
    units.hash(hasher);
    run_id.hash(hasher);
    for value in [
        vessel_r0,
        vessel_a,
        shell_r0,
        shell_a,
        winding_r0,
        winding_a,
        bracket_w_mm,
        bracket_d_mm,
        bracket_d_offset_mm,
        cable_d_mm,
        cc_limit_mm,
        cc_surface_limit_mm,
        coil_plasma_limit_mm,
    ] {
        value.to_bits().hash(hasher);
    }
    for value in [umb_jacket_w_mm, umb_jacket_d_mm, tf_ka] {
        value.map(f64::to_bits).hash(hasher);
    }
    // Exhaustive match, not a bool: a future third shape must not alias an
    // existing one (the same rule `coil_audit_cache_key` states).
    match section_shape {
        hbt_clearance_core::SectionShape::Parametric => 0u8,
        hbt_clearance_core::SectionShape::MeasuredStep52mm => 1u8,
    }
    .hash(hasher);
}

/// Hash the surfaces the report runs against. Both sets are harvested once from
/// the GLBs and never mutated in place — the shell contact target is *rebuilt*
/// from `applied_shell_layout` — so a surface's identity is its key and size, and
/// the layout is what distinguishes two builds of the same shells.
fn hash_machine_inputs(machine_meshes: &MachineMeshes, hasher: &mut impl Hasher) {
    machine_meshes.shapes.is_some().hash(hasher);
    match machine_meshes.applied_shell_layout {
        None => 0u8,
        Some(ShellLayout::Nominal) => 1,
        Some(ShellLayout::Outboard5MmAt45Degrees) => 2,
        Some(ShellLayout::Outboard10MmAt45Degrees) => 3,
    }
    .hash(hasher);
    machine_meshes.static_hardware_targets.len().hash(hasher);
    for target in &machine_meshes.static_hardware_targets {
        target.key.hash(hasher);
        target.mesh.positions.len().hash(hasher);
        target.mesh.indices.len().hash(hasher);
    }
    machine_meshes.cad_coils.len().hash(hasher);
    for (id, mesh) in &machine_meshes.cad_coils {
        id.hash(hasher);
        mesh.positions.len().hash(hasher);
        mesh.indices.len().hash(hasher);
    }
}

fn recompute_reports(
    mut coils_changed: MessageReader<CoilsChanged>,
    coils: Res<Coils>,
    params: Res<AppParams>,
    shell_layout: Res<ShellLayout>,
    machine_meshes: Res<MachineMeshes>,
    loaded_design: Res<LoadedDesignInfo>,
    mut report: ReportCtx,
) {
    drain_report_worker(&mut report);

    // The bundled boot scene is render-only: no clearance/interference/hardware/CAD
    // analysis runs until a real design is loaded, so every report stays empty and
    // no swept-solid job is scheduled.
    let analysis_active = !loaded_design.is_bundled_default();
    let coils_dirty = coils_changed.read().count() > 0;
    let shell_layout_dirty = shell_layout.is_changed() && !machine_meshes.shell_segments.is_empty();

    // `hardware` always lands together with `interference` (see
    // `drain_report_worker`), so this is the whole "swept-solid products in hand"
    // test, and the schedule below is the only thing that can supply them.
    let report_missing = report.interference.0.is_none()
        || (!machine_meshes.cad_coils.is_empty() && report.cad_deviation.0.is_none());
    let can_schedule = analysis_active && !coils.0.is_empty() && machine_meshes.ready();

    // Resolving the input key walks every coil, so leave a steady-state frame
    // before paying for it: nothing changed, and no job is waiting to start.
    let job_owed = can_schedule && report_missing && report.worker.pending_job_id.is_none();
    if !(coils_dirty || shell_layout_dirty || job_owed) {
        return;
    }

    let inputs = analysis_active
        .then(|| ReportInputs::resolve(&report.loaded_jsons, &coils.0, &params.0, &machine_meshes));
    if let Some(inputs) = &inputs {
        // Already answered: the reports on hand, or the job in flight, were
        // produced from exactly these inputs. A hide→show round trip restores
        // byte-identical coils and lands here.
        if report.worker.current_inputs == Some(inputs.key)
            || report.worker.pending_inputs == Some(inputs.key)
        {
            return;
        }
        // Answered before: the working loop alternates between a handful of
        // scenes, so restore that answer instead of re-running the audit.
        if let Some(memo) = report.worker.memoized(inputs.key).cloned() {
            report.worker.abandon_pending();
            report.clearance.0 = Some(memo.clearance);
            report.interference.0 = Some(memo.interference);
            report.hardware.0 = memo.hardware;
            report.cad_deviation.0 = memo.cad_deviation;
            report.worker.current_inputs = Some(memo.key);
            if report.status.pending {
                report.status.pending = false;
            }
            info!("restored memoized reports for a previously audited scene");
            return;
        }
    }

    if coils_dirty {
        report.clearance.0 = analysis_active.then(|| {
            // Same pair-audit rule as the swept-solid report: without it, a
            // scene holding several variants of one design reported `cc`
            // between a coil and its own stacked variant.
            let groups: Vec<u32> = coils
                .0
                .iter()
                .map(|coil| design_group_of(&coil.id))
                .collect();
            compute_grouped(&coils.0, &params.0, Some(&groups))
        });
        report.interference.0 = None;
        report.hardware.0 = None;
        report.cad_deviation.0 = None;
        report.worker.current_inputs = None;
        report.worker.abandon_pending();
        report.status.pending = false;
    }

    // A shell-layout change affects only swept-solid hardware contacts. Keep the
    // independent analytic clearance and CAD centerline-deviation products intact.
    if shell_layout_dirty {
        report.interference.0 = None;
        report.hardware.0 = None;
        report.worker.current_inputs = None;
        report.worker.abandon_pending();
        report.status.pending = false;
    }

    // The bundled boot scene resolves no inputs and schedules nothing.
    let Some(inputs) = inputs else {
        return;
    };
    if !can_schedule {
        return;
    }

    // Either invalidation just emptied `interference`, or it was never computed:
    // these inputs have no report and no job running for them.
    if (report_missing || coils_dirty || shell_layout_dirty)
        && report.worker.pending_job_id.is_none()
    {
        start_report_job(
            &report.loaded_jsons,
            report.worker.as_mut(),
            report.status.as_mut(),
            inputs,
            &coils,
            &machine_meshes,
        );
    }
}

/// Visible coils that draw on top of one another because two loaded designs trace
/// the same centerline, grouped by the design pair they span and ordered by it.
/// Empty unless two designs are visible; two coils of one design never count, as a
/// design's own coils are distinct by construction. Display-side only — no report
/// reads this and the viewer renders coincident packs unchanged (no depth bias, no
/// pack suppression); it exists so `ui::sync_coincident_designs_warning` can say
/// why one design is invisible behind another.
#[derive(Resource, Debug, Default, PartialEq)]
pub(crate) struct CoincidentVisibleDesigns(pub(crate) Vec<CoincidentDesignPair>);

/// Two loaded designs and how many of their visible coils stack. `design_a <
/// design_b`, so the pair reads the same whichever design's coils the scene lists
/// first. `coil_count` counts coincident *pairs*, which is the number of coils
/// hidden in the 1:1 case this reports in practice — two loads of one design.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CoincidentDesignPair {
    pub(crate) design_a: LoadedDesignId,
    pub(crate) design_b: LoadedDesignId,
    pub(crate) coil_count: usize,
}

/// Keep [`CoincidentVisibleDesigns`] in step with the visible coil set. Reads the
/// same `CoilsChanged` as `recompute_reports` — a `MessageReader` cursor is
/// per-system, so both see every write — and leaves the resource unmarked when the
/// verdict is unchanged, because a per-frame change here would rebuild the HUD
/// every frame.
fn flag_coincident_visible_designs(
    mut coils_changed: MessageReader<CoilsChanged>,
    coils: Res<Coils>,
    mut coincident: ResMut<CoincidentVisibleDesigns>,
) {
    if coils_changed.read().count() == 0 {
        return;
    }
    coincident.set_if_neq(CoincidentVisibleDesigns(coincident_design_pairs(&coils.0)));
}

/// The visible design pairs whose coils coincide, ascending by design id. Coils
/// outside any loaded design (raw CSV loads) carry no design id and are skipped.
/// Quadratic in the visible coils, but each coil's bounds are folded once and every
/// pair that is not genuinely stacked stops at a single box-vs-box compare — see
/// [`coincident_index_pairs`]; only stacked pairs pay the point-to-segment walk.
fn coincident_design_pairs(coils: &CoilSet) -> Vec<CoincidentDesignPair> {
    let of_designs: Vec<(LoadedDesignId, &Coil)> = coils
        .iter()
        .filter_map(|coil| Some((design_id_of_scene_coil(&coil.id)?, coil)))
        .collect();

    // One visible design (or none) can span no design pair, so skip the walk.
    let mut ids = of_designs.iter().map(|(id, _)| *id);
    let Some(first_id) = ids.next() else {
        return Vec::new();
    };
    if !ids.any(|id| id != first_id) {
        return Vec::new();
    }

    let coil_refs: Vec<&Coil> = of_designs.iter().map(|(_, coil)| *coil).collect();
    let mut coils_per_pair: HashMap<(LoadedDesignId, LoadedDesignId), usize> = HashMap::new();
    for (a, b) in coincident_index_pairs(&coil_refs, COINCIDENT_CENTERLINE_TOL_M) {
        let (id_a, _) = of_designs[a];
        let (id_b, _) = of_designs[b];
        if id_a != id_b {
            let pair = (id_a.min(id_b), id_a.max(id_b));
            *coils_per_pair.entry(pair).or_default() += 1;
        }
    }

    let mut pairs: Vec<CoincidentDesignPair> = coils_per_pair
        .into_iter()
        .map(|((design_a, design_b), coil_count)| CoincidentDesignPair {
            design_a,
            design_b,
            coil_count,
        })
        .collect();
    pairs.sort_unstable_by_key(|pair| (pair.design_a, pair.design_b));
    pairs
}

/// Poll the async report worker and, only when a fresh result lands, write it into
/// the report resources. The early-exit paths (no pending task, task not finished,
/// stale job) touch only the `worker` resource, so a steady-state frame never
/// marks `interference`/`hardware`/`cad_deviation`/`status` changed. That
/// idempotence matters: a false per-frame change on `HardwareContacts` would make
/// `ui::sync_loaded_design_list` rebuild every loaded-design row each frame,
/// destroying the Press→Release entity pairing a `Pointer<Click>` needs and so
/// breaking the per-design visibility toggle. Hence the result resources are
/// deref-mutated lazily, after a result is confirmed.
fn drain_report_worker(report: &mut ReportCtx) {
    let Some(task) = &mut report.worker.pending_task else {
        return;
    };
    let Some(finished) = block_on(future::poll_once(task)) else {
        return;
    };
    report.worker.pending_task = None;
    // A superseded job stops early and yields nothing. Normally unobservable —
    // whatever superseded it also replaced or dropped this handle — but the
    // early-out has to be representable in the task's return type.
    let Some(result) = finished else {
        return;
    };

    if report.worker.pending_job_id != Some(result.job_id) {
        info!("ignored stale swept-solid report job {}", result.job_id);
        return;
    }

    // Memoize the whole set — the analytic clearance included — before the parts
    // are handed to the resources, so an alternating visibility loop restores
    // instead of recomputing. An incomplete set is not kept and does not become
    // `current_inputs`: both promise a FULL set of reports for their key.
    let completed = report
        .worker
        .pending_inputs
        .take()
        .zip(report.clearance.0.clone())
        .map(|(key, clearance)| MemoizedReports {
            key,
            clearance,
            interference: result.interference.clone(),
            hardware: result.hardware_contacts.clone(),
            cad_deviation: result.cad_deviation.clone(),
        });
    report.worker.current_inputs = completed.as_ref().map(|entry| entry.key);
    if let Some(entry) = completed {
        report.worker.remember(entry);
    }

    report.interference.0 = Some(result.interference);
    report.hardware.0 = result.hardware_contacts;
    report.cad_deviation.0 = result.cad_deviation;
    report.worker.pending_job_id = None;
    report.status.pending = false;

    if let Some(Err(err)) = &report.cad_deviation.0 {
        warn!("could not compute CAD overlay deviation: {err}");
    }
    info!(
        "swept-solid report job {} finished in {:.3}s",
        result.job_id,
        result.elapsed.as_secs_f64()
    );
    log_coil_pair_contacts(&result.coil_pair_summary);
    if let Some(contacts) = &report.hardware.0 {
        let hits = contacts.iter().filter(|c| c.overlapping()).count();
        let near = contacts
            .iter()
            .filter(|c| c.severity() == HardwareSeverity::Near)
            .count();
        info!(
            "hardware contacts: {hits}/{} coils hit static hardware; {near} near misses",
            contacts.len()
        );
        for contact in contacts
            .iter()
            .filter(|c| c.severity() != HardwareSeverity::Clear)
        {
            let targets = contact
                .targets
                .iter()
                .map(|target| match target.severity() {
                    HardwareSeverity::Hit => format!("{} hit", target.target_label),
                    HardwareSeverity::Near => {
                        format!("{} {:.1} mm", target.target_label, target.contact.gap_mm)
                    }
                    HardwareSeverity::Clear => format!("{} clear", target.target_label),
                })
                .collect::<Vec<_>>();
            info!(
                "  {} {}: {}",
                contact.coil,
                severity_name(contact.severity()),
                targets.join(", ")
            );
        }
    }
}

fn severity_name(severity: HardwareSeverity) -> &'static str {
    match severity {
        HardwareSeverity::Clear => "clear",
        HardwareSeverity::Near => "near",
        HardwareSeverity::Hit => "hit",
    }
}

fn log_coil_pair_contacts(summary: &CoilPairContactSummary) {
    info!(
        "coil-coil contacts: {}/{} pairs hit; {} near misses; cross-family {}/{} hit; {} near",
        summary.hit_pairs,
        summary.total_pairs,
        summary.near_pairs,
        summary.cross.as_ref().map_or(0, |cross| cross.touching),
        summary.cross.as_ref().map_or(0, |cross| cross.total),
        summary.cross.as_ref().map_or(0, |cross| cross.near),
    );
    if let Some(cross) = &summary.cross {
        let closest = &cross.closest;
        // An overlapping closest pair reports its penetration depth (the same signed
        // measure the inspector row shows) instead of the flat 0.0 mm gap; disjoint
        // pairs keep the positive gap.
        let measure = match closest.depth_mm {
            Some(_) => format!(
                "{} deep",
                status_measure_text(TargetRowStatus::Hit {
                    depth_mm: closest.depth_mm,
                    lower_bound: closest.lower_bound,
                })
            ),
            None => format!("{:.1} mm", closest.gap_mm),
        };
        info!(
            "  closest cross-family {} ({}) ⇄ {} ({}) {} {}",
            closest.a,
            crate::coil_pairs::family_label(closest.family_a),
            closest.b,
            crate::coil_pairs::family_label(closest.family_b),
            coil_pair_severity_name(closest.severity),
            measure,
        );
    }
}

#[derive(Debug, Clone, Default)]
struct CoilPairContactSummary {
    total_pairs: usize,
    hit_pairs: usize,
    near_pairs: usize,
    cross: Option<CrossFamilySummary>,
}

fn summarize_coil_pair_contacts(
    coils: &CoilSet,
    interference: &InterferenceReport,
) -> CoilPairContactSummary {
    let view = build_coil_pair_view(coils, interference.coil_coil.clone());
    let mut hit_pairs = 0;
    let mut near_pairs = 0;
    for row in view.rows() {
        match row.severity {
            CoilPairSeverity::Hit => hit_pairs += 1,
            CoilPairSeverity::Near => near_pairs += 1,
            CoilPairSeverity::Clear => {}
        }
    }
    CoilPairContactSummary {
        total_pairs: view.rows().len(),
        hit_pairs,
        near_pairs,
        cross: view.cross_summary(),
    }
}

fn coil_pair_severity_name(severity: CoilPairSeverity) -> &'static str {
    match severity {
        CoilPairSeverity::Clear => "clear",
        CoilPairSeverity::Near => "near",
        CoilPairSeverity::Hit => "hit",
    }
}

/// One cached audit result, pure in `(coil geometry, envelope params)`.
#[derive(Clone)]
pub(crate) struct CachedAudit {
    /// The coil's ORIENTED trimesh — `None` until someone actually needs it.
    /// The display path caches verdicts without forcing this build (a
    /// parametric rebuild has no use for a trimesh, and on the bundled boot
    /// scene no report job ever runs to consume or prune one), and the report
    /// task backfills on first use.
    trimesh: Option<Arc<TriMesh>>,
    clashing: Vec<(String, usize)>,
}

/// Content hash of everything the audited solid depends on: the coil's points,
/// its supplied frames if any, and the envelope-shaping `Params` fields. Keyed
/// on the INPUTS rather than the built mesh so a cache hit can skip the
/// assembly constructor entirely — keying on the mesh forced the constructor
/// (and its dominant clash-check trimesh build) to run just to compute the
/// key, which measurement showed saved only ~8% on a hit.
fn coil_audit_cache_key(
    coil: &hbt_clearance_core::Coil,
    params: &hbt_clearance_core::Params,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    coil.id.hash(&mut hasher);
    // Lengths and Option discriminants first, so `frames: None` can never
    // collide with `frames: Some(vec![])` and a truncated point list cannot
    // alias a full one.
    coil.points.len().hash(&mut hasher);
    coil.frames.is_some().hash(&mut hasher);
    coil.section.is_some().hash(&mut hasher);
    for p in &coil.points {
        for c in p {
            c.to_bits().hash(&mut hasher);
        }
    }
    if let Some(frames) = &coil.frames {
        for f in frames {
            for v in [f.tangent, f.radial, f.tangential] {
                for c in v {
                    c.to_bits().hash(&mut hasher);
                }
            }
        }
    }
    if let Some(section) = &coil.section {
        section.jacket_w_m.to_bits().hash(&mut hasher);
        section.jacket_d_m.to_bits().hash(&mut hasher);
    }
    params.bracket_w_mm.to_bits().hash(&mut hasher);
    params.bracket_d_mm.to_bits().hash(&mut hasher);
    params.bracket_d_offset_mm.to_bits().hash(&mut hasher);
    // Exhaustive match, not a bool: a future third shape must not silently
    // alias an existing one in the cache key.
    match params.section_shape {
        hbt_clearance_core::SectionShape::Parametric => 0u8,
        hbt_clearance_core::SectionShape::MeasuredStep52mm => 1u8,
    }
    .hash(&mut hasher);
    params.winding_r0.to_bits().hash(&mut hasher);
    params.umb_jacket_w_mm.map(f64::to_bits).hash(&mut hasher);
    params.umb_jacket_d_mm.map(f64::to_bits).hash(&mut hasher);
    hasher.finish()
}

/// Whether `job_id`'s result is still wanted. `live_job_id` names the newest
/// scheduled job (or, after an abandon, an id no job holds), so any other job is
/// producing a result nobody will read. The report task must ask this itself:
/// dropping its `Task` cannot stop the body, whose future has no await points.
fn superseded(live_job_id: &AtomicU64, job_id: u64) -> bool {
    live_job_id.load(Ordering::Acquire) != job_id
}

/// Build each coil's audited solid inside the report task, or `None` once the job
/// is [`superseded`] — checked per coil, since this is where a job spends most of
/// its time. A cache hit skips the assembly constructor entirely — trimesh AND
/// clash verdict are both pure in the key's inputs — so an incremental design drop
/// really does rebuild only the new coils. On a miss the constructor runs once; a
/// degraded assembly's own clash-check trimesh is reused directly (it IS the
/// audited conductor), so the dominant build never happens twice. The clash warning
/// here fires once per degraded coil per JOB (the display's fires per rebuild); the
/// verdict itself also reaches every consumer through `InterferenceReport::degraded`.
///
/// `loaded_cache_keys` is the retention set: the audit of a scene keeps every LOADED
/// coil's entry, not just the visible ones this job walked. A design is audited only
/// while it is visible but stays loaded while hidden, so pruning to this job's own
/// coils threw away exactly the entries the next show re-audits — measured at 302 ms
/// to rebuild a hidden-then-shown 10-coil design against 51 us to reuse it.
///
/// The cost of that is real and worth naming: the cache holds an `Arc<TriMesh>` for
/// every coil of every loaded design, HIDDEN ONES INCLUDED, so it is bounded by the
/// scene LOADED — strictly more than what is on screen — and not by the session's
/// length. Measured on a 256-station measured-shape coil: the audited solid is 50,432
/// vertices / 100,864 triangles, 1.73 MiB of raw vertex and index data before its
/// QBVH, so a ten-coil design pins ~17 MiB while hidden. Station count varies by
/// source rather than being one "delivered" number — 128 in `assets/sample_coils.csv`
/// and in DATABASE `biot_savart_opt.json` (quadpoint spacing 1/127), 256 in the
/// `o32_*.viewer.json` sidecars and their raw `biot_savart.json` (both 256) —
/// and the cost scales with it, so halve the figure for a 128-station design. Nothing
/// caps how many designs may be loaded at once; ten 256-station ones is ~170 MiB.
///
/// What releases it is the next COMPLETED LIVE job's prune, which is less often than
/// it sounds: closing a HIDDEN design leaves `Coils` and `AppParams` byte-identical,
/// so [`ReportInputs::resolve`] returns the same [`ReportInputKey`] and
/// `recompute_reports` early-returns without scheduling anything — those entries stay
/// pinned until some other input changes. Superseded jobs and memo restores skip the
/// prune too, and the display-side inserter [`cached_clash_verdict`] never prunes at
/// all. So the bound holds as of the last completed live job, not continuously.
fn build_audit_coils(
    cache: &Mutex<HashMap<u64, CachedAudit>>,
    live_job_id: &AtomicU64,
    job_id: u64,
    coils: &CoilSet,
    coil_params: &[hbt_clearance_core::Params],
    keys: Vec<CoilAuditKey>,
    loaded_cache_keys: &HashSet<u64>,
) -> Option<Vec<AuditCoil>> {
    let mut audit_coils: Vec<AuditCoil> = Vec::with_capacity(keys.len());
    for ((coil, params), key) in coils.iter().zip(coil_params).zip(keys) {
        if superseded(live_job_id, job_id) {
            return None;
        }
        let cache_key = coil_audit_cache_key(coil, params);
        let cached = cache.lock().unwrap().get(&cache_key).cloned();
        let mut entry = cached.unwrap_or_else(|| {
            let entry = build_cached_audit(coil, params);
            cache.lock().unwrap().insert(cache_key, entry.clone());
            entry
        });
        if !entry.clashing.is_empty() {
            warn!(
                "audit {}: accessories replayed into the conductor {:?} (name, \
                 penetrating vertices); this coil is audited conductor-only — its \
                 hardware and coil-coil gaps exclude clamp bodies that stand \
                 ~31-36 mm proud on the generating design",
                coil.id, entry.clashing
            );
        }
        let trimesh = entry.trimesh.take().unwrap_or_else(|| {
            // Verdict was cached by the display without a trimesh (the
            // parametric/fused cases build none for free): build it here,
            // off the main thread, and backfill so the next job hits.
            let built = Arc::new(
                oriented_coil_trimesh(&hbt_clearance_core::coil_assembly_mesh_with_verdict(
                    coil,
                    params,
                    &entry.clashing,
                ))
                .unwrap_or_else(|e| panic!("coil envelope TriMesh for coil {}: {e:?}", coil.id)),
            );
            if let Some(stored) = cache.lock().unwrap().get_mut(&cache_key) {
                stored.trimesh = Some(Arc::clone(&built));
            }
            built
        });
        audit_coils.push(AuditCoil {
            id: coil.id.clone(),
            trimesh,
            key,
            clashing_accessories: entry.clashing,
        });
    }
    // Prune only if no newer job has started: a superseded job's body can
    // still be running here (its future has no await points to cancel at), and
    // its retention set must not evict the newer job's freshly built entries. The
    // live job id is read under the cache lock, so any newer job's inserts
    // (which happen only after it published its own id) cannot interleave with
    // a stale prune.
    //
    // `used` needs no union: this job's coils are a subset of the loaded ones by
    // construction — both sides descend from the same `coils` and `coil_design_params`
    // in one `ReportInputs::resolve`, and `display_coils`'s shown branch IS that pair.
    // `a_jobs_audit_set_is_a_subset_of_the_retention_set` pins it, so a future
    // divergence fails there instead of being absorbed here.
    {
        let mut guard = cache.lock().unwrap();
        if !superseded(live_job_id, job_id) {
            guard.retain(|key, _| loaded_cache_keys.contains(key));
        }
    }
    Some(audit_coils)
}

/// The cache-miss path: run the assembly constructor once and package its
/// verdict, keeping whatever trimesh the constructor produced for free (the
/// degraded case). Callers own their warnings — the report task warns per
/// job, the display per rebuild — so this stays log-silent and neither
/// surface double-logs.
pub(crate) fn build_cached_audit(
    coil: &hbt_clearance_core::Coil,
    params: &hbt_clearance_core::Params,
) -> CachedAudit {
    let assembly = hbt_clearance_core::coil_assembly_from_params_framed(coil, params);
    CachedAudit {
        trimesh: assembly.oriented.clone(),
        clashing: assembly.clashing_accessories,
    }
}

/// Display-side entry to the shared audit cache: the cached verdict lets the
/// rebuild skip the clash check (and its dominant trimesh build) for unchanged
/// coils; a miss pays the constructor once and inserts, so the report job then
/// hits. Returns the verdict for the caller's mesh construction and warning.
pub(crate) fn cached_clash_verdict(
    cache: &CoilAuditCache,
    coil: &hbt_clearance_core::Coil,
    params: &hbt_clearance_core::Params,
) -> Vec<(String, usize)> {
    let key = coil_audit_cache_key(coil, params);
    if let Some(entry) = cache.0.lock().unwrap().get(&key) {
        return entry.clashing.clone();
    }
    let entry = build_cached_audit(coil, params);
    let clashing = entry.clashing.clone();
    cache.0.lock().unwrap().insert(key, entry);
    clashing
}

fn start_report_job(
    loaded_jsons: &LoadedJsonDesigns,
    report_worker: &mut ReportComputeWorker,
    report_status: &mut ReportComputeStatus,
    inputs: ReportInputs,
    coils: &Coils,
    machine_meshes: &MachineMeshes,
) {
    let Some(shapes) = machine_meshes.shapes.clone() else {
        return;
    };

    let job_id = report_worker.next_job_id;
    report_worker.next_job_id += 1;
    report_worker.pending_job_id = Some(job_id);
    report_worker.pending_inputs = Some(inputs.key);
    report_status.pending = true;

    // Each coil is swept at ITS OWN design's section (resolved with the input key,
    // so the job runs on exactly the inputs that key describes). One `AppParams`
    // names a single design's contract, so sweeping a multi-design scene through it
    // reported every coil at the most-recently-loaded design's metal. The assembly
    // sweeps, clash checks, and ORIENTED trimesh builds all run inside the task,
    // off the main thread.
    let ReportInputs {
        coil_params,
        audit_keys,
        loaded_cache_keys,
        key: _,
    } = inputs;
    let trimesh_cache = report_worker.trimesh_cache.clone();
    let live_job_id = Arc::clone(&report_worker.live_job_id);
    live_job_id.store(job_id, Ordering::Release);
    let coils = coils.0.clone();
    let sections_disagree = loaded_jsons.visible_sections_disagree();
    let cad_coils = machine_meshes.cad_coils.clone();
    let coil_count = coils.len();

    report_worker.pending_task = Some(AsyncComputeTaskPool::get().spawn(async move {
        let started_at = Instant::now();
        let audit_coils = build_audit_coils(
            &trimesh_cache.0,
            &live_job_id,
            job_id,
            &coils,
            &coil_params,
            audit_keys,
            &loaded_cache_keys,
        )?;
        // The two dominant stages are the per-coil audit builds above and the
        // swept report below; a job superseded between them is producing a
        // result nobody will read.
        if superseded(&live_job_id, job_id) {
            return None;
        }
        let report = shapes.machine_report_with_audit_coils(&audit_coils, HARDWARE_NEAR_MISS_MM);
        let coil_pair_summary = summarize_coil_pair_contacts(&coils, &report.interference);
        if superseded(&live_job_id, job_id) {
            return None;
        }
        // Never a partial result: a `None` deviation means "no CAD surfaces", and a
        // result claiming that while surfaces exist would leave the report missing
        // with nothing scheduled to supply it.
        let cad_deviation = if cad_coils.is_empty() {
            None
        } else {
            Some(cad_surface_deviation(&coils, &cad_coils))
        };
        Some(ReportComputeResult {
            job_id,
            elapsed: started_at.elapsed(),
            interference: report.interference,
            coil_pair_summary,
            cad_deviation,
            hardware_contacts: Some(report.hardware),
        })
    }));

    if sections_disagree {
        info!(
            "swept-solid report job {job_id}: visible designs declare DIFFERENT coil \
             sections; each design is swept at its own"
        );
    }
    info!("scheduled swept-solid report job {job_id} for {coil_count} coils");
}

fn tint_hardware_on_violations(
    hardware: Res<HardwareContacts>,
    coils: Res<Coils>,
    filter: Res<ViolationFilter>,
    tags: Query<(&GroupTag, &MeshMaterial3d<ClipMaterial>)>,
    mut materials: ResMut<Assets<ClipMaterial>>,
) {
    if !hardware.is_changed() && !coils.is_changed() && !filter.is_changed() {
        return;
    }
    for (tag, handle) in &tags {
        if !tag.0.is_static_hardware() {
            continue;
        }
        let severity = effective_severity(
            target_severity(&hardware, &coils, tag.0.target_key()),
            filter.show_near_misses,
        );
        let Some(material) = materials.get_mut(&handle.0) else {
            continue;
        };
        let alpha = material.base.base_color.alpha();
        let mut base = tag.0.material();
        base.base_color = match severity {
            HardwareSeverity::Hit => hardware_hit_color().with_alpha(alpha),
            HardwareSeverity::Near => hardware_near_color().with_alpha(alpha),
            HardwareSeverity::Clear => base.base_color.with_alpha(alpha),
        };
        base.emissive = match severity {
            HardwareSeverity::Hit => severity_glow(Severity::Hit),
            HardwareSeverity::Near => severity_glow(Severity::Near),
            HardwareSeverity::Clear => base.emissive,
        };
        material.base = base;
    }
}

fn target_severity(
    hardware: &HardwareContacts,
    visible_coils: &Coils,
    target_key: &str,
) -> HardwareSeverity {
    let Some(violations) = hardware.0.as_ref() else {
        return HardwareSeverity::Clear;
    };
    let mut severity = HardwareSeverity::Clear;
    for target in violations
        .iter()
        .filter(|violation| visible_coils.0.iter().any(|coil| coil.id == violation.coil))
        .flat_map(|violation| violation.targets.iter())
        .filter(|target| target.target_key == target_key)
    {
        match target.severity() {
            HardwareSeverity::Hit => return HardwareSeverity::Hit,
            HardwareSeverity::Near => severity = HardwareSeverity::Near,
            HardwareSeverity::Clear => {}
        }
    }
    severity
}

/// Collapse a `Near` severity to `Clear` when near-misses are hidden, so the tint
/// and markers highlight only true overlaps by default. `Hit`/`Clear` pass through.
fn effective_severity(severity: HardwareSeverity, show_near_misses: bool) -> HardwareSeverity {
    match severity {
        HardwareSeverity::Near if !show_near_misses => HardwareSeverity::Clear,
        other => other,
    }
}

/// Hide every hardware group that no coil overlaps while `ViolationFilter::isolate_hits`
/// is on and the latest report has at least one hit, leaving only the contacted parts
/// (vessel/sensors/solenoid/… that a coil hits) visible alongside the isolated coils
/// (`coils::apply_view`). A zero-hit report has nothing to isolate and restores any
/// prior isolation. This temporarily owns group visibility: on the *entry* edge it
/// snapshots each group's prior visibility, and on exit it restores exactly that
/// snapshot — so toggling isolate on and off is transparent, returning the user's
/// hand-set group toggles rather than resetting them to defaults. `applied` tracks
/// the on/off edge so a report recompute while *not* isolating never clobbers the
/// user's manual toggles.
fn apply_group_isolation(
    filter: Res<ViolationFilter>,
    hardware: Res<HardwareContacts>,
    mut groups: Query<(&GroupTag, &mut Visibility)>,
    mut applied: Local<bool>,
    mut prior_visibility: Local<HashMap<Group, Visibility>>,
) {
    if filter.isolate_hits {
        // Wait for a report before applying hit isolation; re-apply on entry and
        // whenever the toggle or the contact set changes.
        if hardware.0.is_none() {
            return;
        }
        let hit_keys = hit_target_keys(&hardware);
        if hit_keys.is_empty() {
            if *applied {
                for (tag, mut visibility) in &mut groups {
                    *visibility = prior_visibility
                        .get(&tag.0)
                        .copied()
                        .unwrap_or_else(|| tag.0.default_visibility());
                }
                prior_visibility.clear();
                *applied = false;
            }
            return;
        }
        if *applied && !filter.is_changed() && !hardware.is_changed() {
            return;
        }
        // Snapshot the user's group visibility on the entry edge only, so a report
        // recompute mid-isolation doesn't overwrite the pre-isolation state to restore.
        if !*applied {
            *prior_visibility = groups.iter().map(|(tag, vis)| (tag.0, *vis)).collect();
        }
        for (tag, mut visibility) in &mut groups {
            let keep = tag.0.is_static_hardware() && hit_keys.contains(tag.0.target_key());
            *visibility = if keep {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
        }
        *applied = true;
    } else if *applied {
        for (tag, mut visibility) in &mut groups {
            // Restore the pre-isolation visibility; fall back to the default for any
            // group that wasn't in the snapshot (none, in practice).
            *visibility = prior_visibility
                .get(&tag.0)
                .copied()
                .unwrap_or_else(|| tag.0.default_visibility());
        }
        prior_visibility.clear();
        *applied = false;
    }
}

/// A clickable hit-region (approx.) marker. Hits with extracted regions spawn one
/// marker per region at that region's representative point; near-misses and
/// region-less contacts spawn a single marker at their parry witness midpoint (a
/// ≤256-sample surface projection for hits, the closest-points pair for near
/// misses). Either way it reads as "hit region (approx.)", never an exact contact
/// point. `pub` so `selection` can resolve a marker click to its coil + region.
#[derive(Component, Debug, Clone)]
pub struct ViolationMarker {
    /// Scene coil id this violation belongs to (the actionable, movable part).
    pub coil: String,
    /// Stable static-hardware target key the coil contacts.
    pub target_key: &'static str,
    /// Which [`hbt_clearance_core::ContactRegion`] of the contact this marker
    /// stands on — a hit that crosses a surface twice gets one marker per region.
    /// `0` for near-misses and region-less contacts (their single witness marker).
    pub region: usize,
    /// Contact gap in millimetres. Hit markers carry `0`; near-miss markers carry
    /// their positive gap. The read-through gizmo sphere uses this to match the
    /// pickable mesh marker's colour and radius without re-reading the report.
    pub gap_mm: f32,
}

/// Number of discrete steps the continuous gap ramp is quantised into for asset
/// caching. A marker's colour + radius vary continuously with its gap (the pure
/// [`gap_marker_radius`] / [`gap_ramp_color`] below); we bucket them into a bounded
/// set of (mesh, material) handles so the despawn-respawn never leaks a fresh asset
/// per recompute. 16 steps over the 5 mm near band is finer than the eye resolves.
const GAP_RAMP_BUCKETS: usize = 16;

/// Marker sphere radius (m) at zero gap (a hard overlap) — the largest a marker
/// gets. A near-miss at the [`HARDWARE_NEAR_MISS_MM`] edge shrinks to
/// [`VIOLATION_MARKER_MIN_RADIUS_M`], so closer contacts read as bigger, brighter
/// dots (radius scales inversely with gap). The hit size matches the old fixed
/// marker so a contact is unchanged on screen.
const VIOLATION_MARKER_MAX_RADIUS_M: f32 = 0.014;
/// Marker sphere radius (m) at the near-miss band edge — the smallest a marker gets.
const VIOLATION_MARKER_MIN_RADIUS_M: f32 = 0.006;

/// Shared marker render assets, built once: one unlit sphere mesh + unlit material
/// per gap bucket. Unlit `StandardMaterial` (not `ClipMaterial`) so the cutaway
/// never clips a marker and it stays readable through the translucent vessel, and
/// the ramp colour reads exactly regardless of scene lighting. Bucket 0 = zero gap
/// (worst), bucket `GAP_RAMP_BUCKETS-1` = the near-miss edge (mildest).
#[derive(Resource, Default)]
struct ViolationMarkerAssets {
    buckets: Option<Vec<MarkerBucket>>,
}

#[derive(Clone)]
struct MarkerBucket {
    mesh: Handle<Mesh>,
    material: Handle<StandardMaterial>,
}

/// The marker asset cache + the mesh/material tables it builds into, bundled so the
/// spawn system stays within clippy's argument budget.
#[derive(SystemParam)]
struct MarkerAssetsCtx<'w> {
    cache: ResMut<'w, ViolationMarkerAssets>,
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
}

impl MarkerAssetsCtx<'_> {
    /// The cached (mesh, material) handle for a contact `gap_mm`, building the whole
    /// bucket table once on first use. The gap is quantised to a bucket, then the
    /// bucket's continuous-ramp colour + inverse-gap radius are realised as assets.
    fn bucket_for(&mut self, gap_mm: f32) -> MarkerBucket {
        let meshes = &mut self.meshes;
        let materials = &mut self.materials;
        let buckets = self.cache.buckets.get_or_insert_with(|| {
            (0..GAP_RAMP_BUCKETS)
                .map(|i| {
                    // Sample each bucket at its midpoint gap so the ramp is centred.
                    let gap = bucket_gap_mm(i);
                    let color = gap_ramp_color(gap);
                    MarkerBucket {
                        mesh: meshes.add(Sphere::new(gap_marker_radius(gap))),
                        material: materials.add(StandardMaterial {
                            base_color: color,
                            emissive: color.to_linear(),
                            unlit: true,
                            ..default()
                        }),
                    }
                })
                .collect()
        });
        buckets[gap_bucket(gap_mm)].clone()
    }
}

/// Quantise a contact `gap_mm` to a ramp bucket index in `[0, GAP_RAMP_BUCKETS)`.
/// `0 mm` (a hard overlap) → bucket 0; the [`HARDWARE_NEAR_MISS_MM`] edge → the last
/// bucket. Clamped so an out-of-band gap can't index past the table.
fn gap_bucket(gap_mm: f32) -> usize {
    let t = (gap_mm / HARDWARE_NEAR_MISS_MM).clamp(0.0, 1.0);
    ((t * GAP_RAMP_BUCKETS as f32) as usize).min(GAP_RAMP_BUCKETS - 1)
}

/// The representative gap (mm) at a bucket's midpoint — the value the bucket's colour
/// + radius are sampled at, so the ramp is centred on each step rather than its edge.
fn bucket_gap_mm(bucket: usize) -> f32 {
    (bucket as f32 + 0.5) / GAP_RAMP_BUCKETS as f32 * HARDWARE_NEAR_MISS_MM
}

/// Marker radius (m) for a contact `gap_mm`: linearly interpolated from
/// [`VIOLATION_MARKER_MAX_RADIUS_M`] at zero gap down to
/// [`VIOLATION_MARKER_MIN_RADIUS_M`] at the [`HARDWARE_NEAR_MISS_MM`] edge — so a
/// closer (worse) contact draws a bigger sphere. Pure; unit-tested.
fn gap_marker_radius(gap_mm: f32) -> f32 {
    let t = (gap_mm / HARDWARE_NEAR_MISS_MM).clamp(0.0, 1.0);
    VIOLATION_MARKER_MAX_RADIUS_M
        + t * (VIOLATION_MARKER_MIN_RADIUS_M - VIOLATION_MARKER_MAX_RADIUS_M)
}

/// Sequential gap ramp colour: a contact `gap_mm` blends from the [`Severity::Hit`]
/// swatch at zero gap to the [`Severity::Near`] swatch at the
/// [`HARDWARE_NEAR_MISS_MM`] edge, so a marker's hue alone communicates how close the
/// contact is along the SSOT severity palette (hit→near). Pure; unit-tested.
pub(crate) fn gap_ramp_color(gap_mm: f32) -> Color {
    let t = (gap_mm / HARDWARE_NEAR_MISS_MM).clamp(0.0, 1.0);
    let hit = Severity::Hit.color().to_linear();
    let near = Severity::Near.color().to_linear();
    Color::LinearRgba(LinearRgba::rgb(
        hit.red + t * (near.red - hit.red),
        hit.green + t * (near.green - hit.green),
        hit.blue + t * (near.blue - hit.blue),
    ))
}

/// Despawn-and-respawn the violation-marker entities whenever the contact report
/// changes (or the near-miss filter flips), so the markers are real pickable
/// entities — not per-frame gizmos — yet still cost nothing on a steady-state frame
/// (the contact resource only updates on a recompute). A hit with extracted regions
/// spawns one marker per region at the region's representative; near-misses and
/// region-less contacts spawn one marker at their witness midpoint. All in the
/// render frame, tagged with coil + target + region so a click resolves to the coil
/// and a focus lands on the exact marker. The near-miss gate matches the tint:
/// hidden near-misses spawn no marker.
fn respawn_violation_markers(
    hardware: Res<HardwareContacts>,
    coils: Res<Coils>,
    filter: Res<ViolationFilter>,
    mut assets: MarkerAssetsCtx,
    existing: Query<Entity, With<ViolationMarker>>,
    mut commands: Commands,
) {
    if !hardware.is_changed() && !filter.is_changed() && !coils.is_changed() {
        return;
    }
    for entity in &existing {
        commands.entity(entity).despawn();
    }
    let Some(violations) = hardware.0.as_ref() else {
        return;
    };
    for violation in violations
        .iter()
        .filter(|violation| coils.0.iter().any(|coil| coil.id == violation.coil))
    {
        for target in &violation.targets {
            let Some(marker) = target.marker else {
                continue;
            };
            let Some(target_key) = static_target_key(&target.target_key) else {
                continue;
            };
            // The near-miss gate still owns whether a marker exists at all; the gap
            // ramp then sets its colour + size continuously. A hit's gap is 0 mm
            // (overlap), so it lands in bucket 0 — the biggest, most-saturated marker.
            if matches!(
                effective_severity(target.severity(), filter.show_near_misses),
                HardwareSeverity::Clear
            ) {
                continue;
            }
            let bucket = assets.bucket_for(target.contact.gap_mm);
            // A hit with extracted regions gets one marker per region (an
            // enter/exit crossing is two distinct spots); near-misses and
            // region-less contacts keep their single witness-midpoint marker.
            if target.regions.is_empty() {
                commands.spawn((
                    Mesh3d(bucket.mesh),
                    MeshMaterial3d(bucket.material),
                    Transform::from_translation(zup_to_render(witness_midpoint(&marker))),
                    ViolationMarker {
                        coil: violation.coil.clone(),
                        target_key,
                        region: 0,
                        gap_mm: target.contact.gap_mm,
                    },
                ));
                continue;
            }
            for (region_index, region) in target.regions.iter().enumerate() {
                commands.spawn((
                    Mesh3d(bucket.mesh.clone()),
                    MeshMaterial3d(bucket.material.clone()),
                    Transform::from_translation(zup_to_render(region.representative)),
                    ViolationMarker {
                        coil: violation.coil.clone(),
                        target_key,
                        region: region_index,
                        gap_mm: target.contact.gap_mm,
                    },
                ));
            }
        }
    }
}

/// Resolve a contact's `String` target key to its `&'static str`, or `None` for a
/// non-static-hardware key (impossible for a real contact). `pub(crate)` so the
/// marker tag and `selection`'s click/cursor resolver share one key set (SSOT) — a
/// `ViolationMarker.target_key` and a `Selected::Hardware` key are always one of
/// these, so they compare correctly.
pub(crate) fn static_target_key(key: &str) -> Option<&'static str> {
    HardwareGroup::STATIC_HARDWARE
        .into_iter()
        .map(|group| group.key())
        .find(|&static_key| static_key == key)
}

/// Midpoint of a marker witness (`(on_a + on_b) / 2`), in the Z-up metre frame.
fn witness_midpoint(witness: &hbt_clearance_core::Witness) -> [f32; 3] {
    [
        (witness.on_a[0] + witness.on_b[0]) * 0.5,
        (witness.on_a[1] + witness.on_b[1]) * 0.5,
        (witness.on_a[2] + witness.on_b[2]) * 0.5,
    ]
}

/// Neutral callout tint for the nearest-coil region lines: a faint white that reads
/// against both the hit-red and near-amber marker spheres (which already carry the
/// severity colour), so the region trace needs no per-marker severity of its own.
fn coil_region_color() -> Color {
    Color::srgb_u8(0xff, 0xff, 0xff).with_alpha(0.6)
}

/// Per-frame gizmo callout: for each spawned violation marker, trace the nearest
/// span of its coil's centerline (the "you are here on the coil" cue) and redraw a
/// matching wire sphere in the read-through gizmo layer. The pickable mesh sphere
/// remains the click target, while the gizmo sphere stays visible when the marker
/// sits on or just inside the translucent vessel surface. Reads the marker
/// *entities* (SSOT for which violations are shown and where), so it stays in
/// lockstep with the near-miss gate and the despawn-respawn without re-deriving the
/// contact set.
fn draw_nearest_coil_regions(
    markers: Query<(&ViolationMarker, &Transform)>,
    coils: Res<Coils>,
    // The `AidGizmos` group (negative `depth_bias`) so the pinpoint + region trace
    // read through the translucent vessel alongside the marker they annotate.
    mut gizmos: Gizmos<AidGizmos>,
) {
    for (marker, transform) in &markers {
        gizmos.sphere(
            transform.translation,
            gap_marker_radius(marker.gap_mm),
            gap_ramp_color(marker.gap_mm),
        );
        let Some(coil) = coils.0.iter().find(|coil| coil.id == marker.coil) else {
            continue;
        };
        draw_nearest_coil_region(
            &mut gizmos,
            coil,
            transform.translation,
            coil_region_color(),
        );
    }
}

fn draw_nearest_coil_region(
    gizmos: &mut Gizmos<AidGizmos>,
    coil: &hbt_clearance_core::Coil,
    marker: Vec3,
    color: Color,
) {
    if coil.points.len() < 2 {
        return;
    }
    let nearest = coil
        .points
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let da = (zup_to_render64(**a) - marker).length_squared();
            let db = (zup_to_render64(**b) - marker).length_squared();
            da.total_cmp(&db)
        })
        .map(|(index, _)| index)
        .unwrap_or(0);

    let start = nearest.saturating_sub(1);
    let end = (nearest + 1).min(coil.points.len() - 1);
    for index in start..end {
        gizmos.line(
            zup_to_render64(coil.points[index]),
            zup_to_render64(coil.points[index + 1]),
            color,
        );
    }
}

/// The Z-up metre frame → Y-up render frame map for a single point (the
/// `MachineRoot` rotation applied to a bare point). `pub(crate)` so `selection`
/// reuses the one conversion instead of cloning the rotation constant a third time
/// (SSOT; `ui.rs` keeps its own copy only because it must not depend on `scene`).
pub(crate) fn zup_to_render(point: [f32; 3]) -> Vec3 {
    Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2) * Vec3::from_array(point)
}

pub(crate) fn zup_to_render64(point: [f64; 3]) -> Vec3 {
    zup_to_render([point[0] as f32, point[1] as f32, point[2] as f32])
}

/// The emissive glow for a tinted hardware group: the severity colour dimmed to a
/// subtle self-illumination (so the part reads "energised" without washing out the
/// PBR shading). Derived from the one [`Severity`] palette so the glow always tracks
/// the swatch colour (SSOT). `GLOW_SCALE` keeps it a glow, not a flat fill.
fn severity_glow(severity: Severity) -> LinearRgba {
    const GLOW_SCALE: f32 = 0.6;
    let c = severity.color().to_linear();
    LinearRgba::rgb(
        c.red * GLOW_SCALE,
        c.green * GLOW_SCALE,
        c.blue * GLOW_SCALE,
    )
}

fn hardware_hit_color() -> Color {
    Severity::Hit.color()
}

fn hardware_near_color() -> Color {
    Severity::Near.color()
}

/// Accumulates Bevy mesh primitives into one [`geom::Mesh`], applying each
/// primitive's node transform and re-basing the index stream so multiple
/// primitives (e.g. the two vessel-port nodes) merge into a single surface.
#[derive(Default)]
struct MeshAccum {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
}

impl MeshAccum {
    /// Append a Bevy `Mesh`'s positions (transformed by `transform`) + triangle
    /// indices. Meshes lacking `Float32x3` positions are skipped. Bevy's glTF
    /// loader emits these GLB surfaces as NON-indexed `TriangleList`s (positions
    /// only, no index buffer), so when `indices()` is absent we synthesize the
    /// implicit run `0,1,2,…` (every 3 consecutive vertices = one triangle). The
    /// shared-vertex topology the GLB stored is then rebuilt in [`Self::into_mesh`]
    /// by welding coincident positions — the core's closed-manifold test (and the
    /// penetration depth it gates) needs shared vertices, not one corner each.
    fn add(&mut self, mesh: &Mesh, transform: &Transform) {
        let Some(positions) = mesh
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .and_then(|attr| attr.as_float3())
        else {
            return;
        };

        let base = self.positions.len() as u32;
        let affine = transform.compute_affine();
        self.positions.extend(
            positions
                .iter()
                .map(|&p| affine.transform_point3(Vec3::from_array(p)).to_array()),
        );
        match mesh.indices() {
            Some(indices) => self.indices.extend(indices.iter().map(|i| base + i as u32)),
            None => self
                .indices
                .extend((0..positions.len() as u32).map(|i| base + i)),
        }
    }

    /// Finalise into a `geom::Mesh`, or `None` if no triangles were accumulated.
    fn into_mesh(self) -> Option<geom::Mesh> {
        if self.indices.is_empty() {
            return None;
        }
        Some(weld_coincident_vertices(self.positions, &self.indices))
    }
}

/// Rebuild shared-vertex topology by merging bitwise-coincident positions into
/// one vertex and remapping the index stream. Bevy's glTF loader de-indexes each
/// surface to one position per triangle corner; left as-is, no two triangles
/// share a vertex, every edge is a boundary edge, and
/// [`hbt_clearance_core`]'s closed-manifold test rejects the mesh — which
/// silently suppresses the penetration-depth report for the watertight hardware
/// targets (quartz spools, limiter, sensor shells). Every duplicate of a GLB
/// shared vertex carries identical position bits (one node transform applied
/// uniformly), so a bitwise weld reconstructs exactly the GLB's indexing.
/// Geometry is unchanged — same triangles, fewer vertices; degenerate or
/// genuinely-open surfaces (the vessel's port rims) stay open, as they should.
fn weld_coincident_vertices(positions: Vec<[f32; 3]>, indices: &[u32]) -> geom::Mesh {
    let mut vertex_for_position: HashMap<[u32; 3], u32> = HashMap::with_capacity(positions.len());
    let mut welded: Vec<[f32; 3]> = Vec::new();
    let remapped = indices
        .iter()
        .map(|&old| {
            let p = positions[old as usize];
            let key = [p[0].to_bits(), p[1].to_bits(), p[2].to_bits()];
            *vertex_for_position.entry(key).or_insert_with(|| {
                let id = welded.len() as u32;
                welded.push(p);
                id
            })
        })
        .collect();
    geom::Mesh {
        positions: welded,
        indices: remapped,
    }
}

#[cfg(test)]
mod tests {
    use super::{build_audit_coils, coil_audit_cache_key};
    use hbt_clearance_core::{CoilAuditKey, CoilFamily};
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};

    /// A parametric square coil offset along x — cheap to sweep, and the
    /// assembly path early-returns (no accessories), so these tests exercise
    /// exactly the cache logic.
    fn square_coil(id: &str, x: f64) -> hbt_clearance_core::Coil {
        hbt_clearance_core::Coil::new(
            id.to_string(),
            vec![
                [x + 0.9, 0.0, 0.0],
                [x, 0.9, 0.0],
                [x - 0.9, 0.0, 0.0],
                [x, -0.9, 0.0],
            ],
        )
    }

    fn banana_key() -> CoilAuditKey {
        CoilAuditKey {
            design: 1,
            family: CoilFamily::Banana,
        }
    }

    /// The retention set `build_audit_coils` prunes to: the audit cache keys of
    /// every coil the scene has LOADED. `ReportInputs::resolve` derives the real
    /// one from `LoadedJsonDesigns::display_coils`; here the caller names the
    /// loaded coils directly, so a test can say "loaded but not visible".
    fn loaded_keys(
        coils: &[&hbt_clearance_core::Coil],
        params: &hbt_clearance_core::Params,
    ) -> std::collections::HashSet<u64> {
        coils
            .iter()
            .map(|coil| coil_audit_cache_key(coil, params))
            .collect()
    }

    /// The cache key is the INPUT content — coil geometry and envelope params —
    /// so identical inputs collide (the cache hit) and any change to either
    /// side separates. Keying on inputs is what lets a hit skip the assembly
    /// constructor entirely.
    #[test]
    fn audit_cache_key_is_content_addressed_on_inputs() {
        let params = hbt_clearance_core::Params::default();
        let a = coil_audit_cache_key(&square_coil("a", 0.0), &params);
        assert_eq!(a, coil_audit_cache_key(&square_coil("a", 0.0), &params));
        assert_ne!(
            a,
            coil_audit_cache_key(&square_coil("a", 0.001), &params),
            "moved geometry must key differently"
        );
        let fatter = hbt_clearance_core::Params {
            bracket_w_mm: params.bracket_w_mm + 0.1,
            ..params.clone()
        };
        assert_ne!(
            a,
            coil_audit_cache_key(&square_coil("a", 0.0), &fatter),
            "an envelope-shaping params change must key differently"
        );
        let reshaped = hbt_clearance_core::Params {
            section_shape: hbt_clearance_core::SectionShape::MeasuredStep52mm,
            ..params.clone()
        };
        assert_ne!(
            a,
            coil_audit_cache_key(&square_coil("a", 0.0), &reshaped),
            "the section shape is part of the audited solid's identity"
        );
    }

    /// An unchanged coil's audit is reused across jobs (same trimesh Arc), and
    /// entries no longer LOADED anywhere are pruned.
    #[test]
    fn audit_coil_cache_reuses_and_prunes() {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let live_job_id = AtomicU64::new(1);
        let one = hbt_clearance_core::Params::default();
        let params = vec![one.clone(), one.clone()];

        let (a, b, c) = (
            square_coil("a", 0.0),
            square_coil("b", 5.0),
            square_coil("c", 9.0),
        );
        let first_set = hbt_clearance_core::CoilSet::from_coils(vec![a.clone(), b.clone()]);
        let first = build_audit_coils(
            &cache,
            &live_job_id,
            1,
            &first_set,
            &params,
            vec![banana_key(); 2],
            &loaded_keys(&[&a, &b], &one),
        )
        .expect("the live job builds its coils");
        assert_eq!(cache.lock().unwrap().len(), 2);

        // Second job: coil `a` unchanged, coil `b` UNLOADED and replaced by `c`.
        live_job_id.store(2, super::Ordering::Release);
        let second_set = hbt_clearance_core::CoilSet::from_coils(vec![a.clone(), c.clone()]);
        let second = build_audit_coils(
            &cache,
            &live_job_id,
            2,
            &second_set,
            &params,
            vec![banana_key(); 2],
            &loaded_keys(&[&a, &c], &one),
        )
        .expect("the live job builds its coils");
        assert!(
            Arc::ptr_eq(&first[0].trimesh, &second[0].trimesh),
            "the unchanged coil must reuse the cached audit, not rebuild it"
        );
        assert_eq!(
            cache.lock().unwrap().len(),
            2,
            "the unloaded coil's entry is pruned; the cache tracks the loaded scene"
        );
        assert!(
            !Arc::ptr_eq(&first[1].trimesh, &second[1].trimesh),
            "a different coil is a different audit"
        );
    }

    /// Hiding a design takes its coils out of the audited (visible) set but leaves
    /// them LOADED: the display still holds their entities and the next show
    /// re-audits them. Pruning to the audited coils threw those entries away, so a
    /// hide→show round trip that missed the report memo re-ran the whole clash
    /// check — measured at 302 ms for a 10-coil, 256-station design against 51 us
    /// to reuse it.
    #[test]
    fn a_hidden_designs_audit_survives_a_job_that_walks_only_the_visible_coils() {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let live_job_id = AtomicU64::new(1);
        let one = hbt_clearance_core::Params::default();
        let params = vec![one.clone(), one.clone()];

        let (shown, hidden) = (square_coil("json1:a", 0.0), square_coil("json2:b", 5.0));
        let hidden_key = coil_audit_cache_key(&hidden, &one);

        // Both designs visible: both audited, both cached.
        let both = hbt_clearance_core::CoilSet::from_coils(vec![shown.clone(), hidden.clone()]);
        let audited = build_audit_coils(
            &cache,
            &live_job_id,
            1,
            &both,
            &params,
            vec![banana_key(); 2],
            &loaded_keys(&[&shown, &hidden], &one),
        )
        .expect("the live job builds its coils");
        let hidden_trimesh = Arc::clone(&audited[1].trimesh);

        // Design 2 hidden: the audit walks one coil, but both stay loaded.
        live_job_id.store(2, super::Ordering::Release);
        let visible = hbt_clearance_core::CoilSet::from_coils(vec![shown.clone()]);
        build_audit_coils(
            &cache,
            &live_job_id,
            2,
            &visible,
            &params[..1],
            vec![banana_key()],
            &loaded_keys(&[&shown, &hidden], &one),
        )
        .expect("the live job builds its coils");
        assert!(
            cache.lock().unwrap().contains_key(&hidden_key),
            "auditing the visible subset must not evict a still-loaded design's audit"
        );

        // Design 2 shown again: its audit is reused, not rebuilt.
        live_job_id.store(3, super::Ordering::Release);
        let reshown = build_audit_coils(
            &cache,
            &live_job_id,
            3,
            &both,
            &params,
            vec![banana_key(); 2],
            &loaded_keys(&[&shown, &hidden], &one),
        )
        .expect("the live job builds its coils");
        assert!(
            Arc::ptr_eq(&hidden_trimesh, &reshown[1].trimesh),
            "showing a design again must reuse its cached audit, not pay the clash check twice"
        );
    }

    /// The retention set follows the scene, so the cache cannot outgrow it: closing
    /// a design drops its coils from `loaded_cache_keys` and the next completed job
    /// evicts them, even though that job never walked them either.
    ///
    /// Kept as a named scenario, not as independent coverage: it is the closing half
    /// of the hide/close pair, and it is mutation-equivalent to
    /// [`audit_coil_cache_reuses_and_prunes`] — no mutant of the prune separates them.
    /// What it earns its place with is the narrative, spelling out closing next to
    /// [`a_hidden_designs_audit_survives_a_job_that_walks_only_the_visible_coils`]'s
    /// hiding, which is the distinction the retention set exists to draw.
    #[test]
    fn closing_a_design_evicts_its_audit_on_the_next_job() {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let live_job_id = AtomicU64::new(1);
        let one = hbt_clearance_core::Params::default();
        let params = vec![one.clone(), one.clone()];

        let (kept, closed) = (square_coil("json1:a", 0.0), square_coil("json2:b", 5.0));
        let both = hbt_clearance_core::CoilSet::from_coils(vec![kept.clone(), closed.clone()]);
        build_audit_coils(
            &cache,
            &live_job_id,
            1,
            &both,
            &params,
            vec![banana_key(); 2],
            &loaded_keys(&[&kept, &closed], &one),
        )
        .expect("the live job builds its coils");
        assert_eq!(cache.lock().unwrap().len(), 2);

        // Design 2 has left the loaded set. Job 1 above DID audit it; what this
        // models is a design that was audited and then closed, which is the visible
        // case — closing a HIDDEN design leaves the report key unchanged, so no
        // second job runs at all and its entries linger (see `build_audit_coils`).
        live_job_id.store(2, super::Ordering::Release);
        let visible = hbt_clearance_core::CoilSet::from_coils(vec![kept.clone()]);
        build_audit_coils(
            &cache,
            &live_job_id,
            2,
            &visible,
            &params[..1],
            vec![banana_key()],
            &loaded_keys(&[&kept], &one),
        )
        .expect("the live job builds its coils");
        assert_eq!(
            cache.lock().unwrap().len(),
            1,
            "a coil no design still holds must not be retained forever"
        );
    }

    /// A superseded job's body can still be running after its `Task` handle is
    /// dropped (no await points to cancel at), so it has to stop itself: it must
    /// build nothing (the work is wasted — nobody will read its result) and it
    /// must not prune, which would evict the entries the newer job just built and
    /// silently defeat the cache on exactly the rapid-edit sequences it exists for.
    /// The stale job's retention set is stale too — it names the scene as it stood
    /// when that job was scheduled — so the `live_job_id` guard, not the retention
    /// set, is what has to spare the newer entries.
    #[test]
    fn a_superseded_job_builds_nothing_and_spares_the_newer_cache() {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let live_job_id = AtomicU64::new(2);
        let one = hbt_clearance_core::Params::default();
        let params = vec![one.clone()];

        // Newer job (id 2) populates the cache.
        let newer_coil = square_coil("n", 3.0);
        let newer_set = hbt_clearance_core::CoilSet::from_coils(vec![newer_coil.clone()]);
        let newer = build_audit_coils(
            &cache,
            &live_job_id,
            2,
            &newer_set,
            &params,
            vec![banana_key()],
            &loaded_keys(&[&newer_coil], &one),
        );
        assert!(newer.is_some(), "the live job builds its coils");
        assert_eq!(cache.lock().unwrap().len(), 1);

        // Stale job (id 1) runs afterwards with a disjoint coil set and a
        // retention set that does not name the newer job's coil either.
        let stale_coil = square_coil("s", 7.0);
        let stale_set = hbt_clearance_core::CoilSet::from_coils(vec![stale_coil.clone()]);
        let stale = build_audit_coils(
            &cache,
            &live_job_id,
            1,
            &stale_set,
            &params,
            vec![banana_key()],
            &loaded_keys(&[&stale_coil], &one),
        );
        assert!(
            stale.is_none(),
            "a superseded job must abandon its build, not finish it"
        );
        assert_eq!(
            cache.lock().unwrap().len(),
            1,
            "the superseded job neither cached its own coil nor evicted the live job's"
        );
    }

    /// The per-coil supersession check sits ABOVE each coil's build, so a job that
    /// is superseded while building its last coil still reaches the prune — the
    /// window the `live_job_id` guard there exists for, and the one the early
    /// return above never covers. Driven with coil-less jobs because that is the
    /// only way one thread can reach the prune without racing the atomic; the
    /// guard it hits is the same one the real window hits.
    ///
    /// Both directions, and they have to be read together. The stale half alone only
    /// observes "the prune did not run", which any always-false guard satisfies — a
    /// `!used.is_empty()` guard (make the prune conditional on this job having built
    /// something, which in production means it ALWAYS runs, stale jobs included) passes
    /// it. The live half is what separates them: with the same empty retention set and
    /// the same coil-less job, the live job MUST empty the cache.
    #[test]
    fn only_a_live_job_prunes_the_cache_to_its_retention_set() {
        let one = hbt_clearance_core::Params::default();
        let newer_coil = square_coil("n", 3.0);
        let newer_set = hbt_clearance_core::CoilSet::from_coils(vec![newer_coil.clone()]);
        // A cache holding one entry, built by job 2 while job 2 is live.
        let populated = || {
            let cache = Arc::new(Mutex::new(HashMap::new()));
            let live_job_id = AtomicU64::new(2);
            build_audit_coils(
                &cache,
                &live_job_id,
                2,
                &newer_set,
                std::slice::from_ref(&one),
                vec![banana_key()],
                &loaded_keys(&[&newer_coil], &one),
            )
            .expect("the live job builds its coils");
            assert_eq!(cache.lock().unwrap().len(), 1);
            (cache, live_job_id)
        };

        // Stale job (id 1) with nothing left to build: it walks straight to the
        // prune, carrying the retention set of the scene it was scheduled for.
        let (cache, live_job_id) = populated();
        let stale = build_audit_coils(
            &cache,
            &live_job_id,
            1,
            &hbt_clearance_core::CoilSet::default(),
            &[],
            Vec::new(),
            &std::collections::HashSet::new(),
        );
        assert!(
            stale.is_some(),
            "a job with no coils left to build has nothing to abandon"
        );
        assert_eq!(
            cache.lock().unwrap().len(),
            1,
            "a superseded job must not prune: its retention set names the OLD scene, \
             and applying it would evict the live job's freshly built entries"
        );

        // The same coil-less job, the same empty retention set, but LIVE: now the
        // retention set is the current scene's, and an entry outside it is stale.
        let (cache, live_job_id) = populated();
        live_job_id.store(3, super::Ordering::Release);
        build_audit_coils(
            &cache,
            &live_job_id,
            3,
            &hbt_clearance_core::CoilSet::default(),
            &[],
            Vec::new(),
            &std::collections::HashSet::new(),
        )
        .expect("a live job with no coils still completes");
        assert!(
            cache.lock().unwrap().is_empty(),
            "the live job's retention set names nothing, so nothing may be retained — a \
             prune that skips a job because it built no coils never runs here, and would \
             run for the stale job above"
        );
    }

    use super::*;
    use bevy::tasks::TaskPoolBuilder;
    use hbt_clearance_core::{Coil, CoilSet, Params};
    use std::time::Duration;

    #[test]
    fn effective_severity_demotes_near_only_when_hidden() {
        // Hidden near-misses (default): Near collapses to Clear, Hit/Clear pass.
        assert_eq!(
            effective_severity(HardwareSeverity::Near, false),
            HardwareSeverity::Clear
        );
        assert_eq!(
            effective_severity(HardwareSeverity::Hit, false),
            HardwareSeverity::Hit
        );
        // Shown near-misses: every severity passes through unchanged.
        assert_eq!(
            effective_severity(HardwareSeverity::Near, true),
            HardwareSeverity::Near
        );
        assert_eq!(
            effective_severity(HardwareSeverity::Hit, true),
            HardwareSeverity::Hit
        );
    }

    #[test]
    fn coil_pair_summary_counts_cross_family_hits_and_near_misses() {
        use hbt_clearance_core::{Contact, Frame, PairContact};

        let report = InterferenceReport {
            degraded: Vec::new(),
            coil_coil: vec![
                PairContact {
                    a: "banana_a".to_string(),
                    b: "banana_b".to_string(),
                    contact: Contact {
                        gap_mm: 12.0,
                        witness: None,
                        overlapping: false,
                    },
                    regions: Vec::new(),
                },
                PairContact {
                    a: "banana_a".to_string(),
                    b: "umbilic_a".to_string(),
                    contact: Contact {
                        gap_mm: 3.0,
                        witness: None,
                        overlapping: false,
                    },
                    regions: Vec::new(),
                },
                PairContact {
                    a: "banana_b".to_string(),
                    b: "umbilic_a".to_string(),
                    contact: Contact {
                        gap_mm: 0.0,
                        witness: None,
                        overlapping: true,
                    },
                    regions: Vec::new(),
                },
            ],
            coil_vessel: Vec::new(),
            coil_shell: Vec::new(),
            cc_min_mm: 0.0,
            cc_min_pair: ["banana_b".to_string(), "umbilic_a".to_string()],
            vessel_min_mm: f32::INFINITY,
            shell_min_mm: f32::INFINITY,
        };
        let points = vec![[0.0, 0.0, 0.0], [0.1, 0.0, 0.0], [0.2, 0.0, 0.0]];
        let frame = Frame {
            tangent: [1.0, 0.0, 0.0],
            radial: [0.0, 1.0, 0.0],
            tangential: [0.0, 0.0, 1.0],
        };
        let coils = CoilSet::from_coils(vec![
            Coil::new("banana_a".to_string(), points.clone()),
            Coil::new("banana_b".to_string(), points.clone()),
            Coil {
                id: "umbilic_a".to_string(),
                points,
                frames: Some(vec![frame; 3]),
                section: None,
            },
        ]);

        let summary = summarize_coil_pair_contacts(&coils, &report);

        assert_eq!(summary.total_pairs, 3);
        assert_eq!(summary.hit_pairs, 1);
        assert_eq!(summary.near_pairs, 1);
        let cross = summary
            .cross
            .expect("cross-family pairs should be summarized");
        assert_eq!(cross.total, 2);
        assert_eq!(cross.touching, 1);
        assert_eq!(cross.near, 1);
        assert_eq!(cross.closest.a, "banana_b");
        assert_eq!(cross.closest.b, "umbilic_a");
        assert_eq!(cross.closest.severity, CoilPairSeverity::Hit);
        assert_eq!(cross.closest.gap_mm, 0.0);
    }

    #[test]
    fn vessel_hit_spawns_marker_with_gap_for_read_through_pinpoint() {
        let target = hbt_clearance_core::HardwareTargetContact {
            target_key: "vessel".to_string(),
            target_label: "Vacuum vessel".to_string(),
            contact: hbt_clearance_core::Contact {
                gap_mm: 0.0,
                witness: None,
                overlapping: true,
            },
            severity: HardwareSeverity::Hit,
            marker: Some(hbt_clearance_core::Witness {
                on_a: [0.4, 0.2, 0.1],
                on_b: [0.6, 0.4, 0.3],
            }),
            regions: Vec::new(),
            target_convex: true,
        };
        let hardware = HardwareContacts(Some(vec![HardwareViolation {
            coil: "banana_001".to_string(),
            targets: vec![target],
        }]));
        let coils = Coils(CoilSet::from_coils(vec![Coil {
            id: "banana_001".to_string(),
            points: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            frames: None,
            section: None,
        }]));

        let mut app = App::new();
        app.init_resource::<ViolationMarkerAssets>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .insert_resource(hardware)
            .insert_resource(coils)
            .insert_resource(ViolationFilter::default())
            .add_systems(Update, respawn_violation_markers);
        app.update();

        let world = app.world_mut();
        let mut query = world.query::<(&ViolationMarker, &Transform)>();
        let markers: Vec<_> = query.iter(world).collect();
        assert_eq!(markers.len(), 1, "vessel hit should create one marker");
        let (marker, transform) = markers[0];
        assert_eq!(marker.coil, "banana_001");
        assert_eq!(marker.target_key, "vessel");
        assert_eq!(marker.region, 0);
        assert_eq!(marker.gap_mm, 0.0);
        assert_eq!(
            transform.translation,
            zup_to_render([0.5, 0.3, 0.2]),
            "region-less vessel hit marker should sit at the witness midpoint"
        );
    }

    #[test]
    fn multi_region_hit_fans_out_one_marker_per_region() {
        use hbt_clearance_core::{Contact, ContactRegion, HardwareTargetContact, Witness};
        // A coil surface crossing a target in two disjoint patches (the enter and
        // exit faces of a thick wall) yields two contact regions. The respawn must
        // place ONE marker per region — at that region's representative, tagged with
        // its index — not a single witness marker. Exercises the regions-iteration
        // branch the region-less test above does not.
        let target = HardwareTargetContact {
            target_key: "vessel".to_string(),
            target_label: "Vacuum vessel".to_string(),
            contact: Contact {
                gap_mm: 0.0,
                witness: None,
                overlapping: true,
            },
            severity: HardwareSeverity::Hit,
            // A hit with regions still carries a witness marker (the spawn gate
            // requires one); the placement comes from each region's representative,
            // not this point.
            marker: Some(Witness {
                on_a: [0.0, 0.0, 0.0],
                on_b: [0.0, 0.0, 0.0],
            }),
            regions: vec![
                ContactRegion {
                    representative: [0.10, 0.20, 0.30],
                    deepest_mm: None,
                },
                ContactRegion {
                    representative: [0.40, 0.50, 0.60],
                    deepest_mm: None,
                },
            ],
            target_convex: true,
        };
        let hardware = HardwareContacts(Some(vec![HardwareViolation {
            coil: "banana_001".to_string(),
            targets: vec![target],
        }]));
        let coils = Coils(CoilSet::from_coils(vec![Coil {
            id: "banana_001".to_string(),
            points: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            frames: None,
            section: None,
        }]));

        let mut app = App::new();
        app.init_resource::<ViolationMarkerAssets>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .insert_resource(hardware)
            .insert_resource(coils)
            .insert_resource(ViolationFilter::default())
            .add_systems(Update, respawn_violation_markers);
        app.update();

        let world = app.world_mut();
        let mut query = world.query::<(&ViolationMarker, &Transform)>();
        let mut markers: Vec<_> = query.iter(world).collect();
        assert_eq!(
            markers.len(),
            2,
            "a two-region hit must fan out to two markers"
        );
        // ECS iteration order is unspecified; sort by region for a stable assertion.
        markers.sort_by_key(|(marker, _)| marker.region);
        for (marker, _) in &markers {
            assert_eq!(marker.coil, "banana_001");
            assert_eq!(marker.target_key, "vessel");
            assert_eq!(marker.gap_mm, 0.0);
        }
        assert_eq!(markers[0].0.region, 0);
        assert_eq!(markers[1].0.region, 1);
        assert_eq!(
            markers[0].1.translation,
            zup_to_render([0.10, 0.20, 0.30]),
            "region 0 marker sits at region 0's representative"
        );
        assert_eq!(
            markers[1].1.translation,
            zup_to_render([0.40, 0.50, 0.60]),
            "region 1 marker sits at region 1's representative"
        );
    }

    /// A one-coil report whose only target overlaps the sensor arrays.
    fn report_with_sensor_hit() -> HardwareContacts {
        use hbt_clearance_core::{Contact, HardwareTargetContact};
        HardwareContacts(Some(vec![HardwareViolation {
            coil: "banana_003".to_string(),
            targets: vec![HardwareTargetContact {
                target_key: "sensors".to_string(),
                target_label: "Sensor arrays".to_string(),
                contact: Contact {
                    gap_mm: 0.0,
                    witness: None,
                    overlapping: true,
                },
                severity: HardwareSeverity::Hit,
                marker: None,
                regions: Vec::new(),
                target_convex: true,
            }],
        }]))
    }

    fn report_without_hits() -> HardwareContacts {
        HardwareContacts(Some(vec![HardwareViolation {
            coil: "banana_003".to_string(),
            targets: Vec::new(),
        }]))
    }

    #[test]
    fn group_isolation_hides_uncontacted_then_restores_on_exit() {
        let mut app = App::new();
        app.insert_resource(ViolationFilter::default())
            .insert_resource(report_with_sensor_hit())
            .add_systems(Update, apply_group_isolation);
        let sensors = app
            .world_mut()
            .spawn((GroupTag(Group::Sensors), Visibility::Inherited))
            .id();
        let shells = app
            .world_mut()
            .spawn((GroupTag(Group::Shells), Visibility::Inherited))
            .id();

        // Not isolating: the system leaves visibility to the per-group toggles.
        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(shells).unwrap(),
            Visibility::Inherited
        );

        // Isolate on: the contacted group stays, the uncontacted group hides.
        app.world_mut()
            .resource_mut::<ViolationFilter>()
            .isolate_hits = true;
        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(sensors).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            *app.world().get::<Visibility>(shells).unwrap(),
            Visibility::Hidden
        );

        // Isolate off: every group is restored to its default visibility once.
        app.world_mut()
            .resource_mut::<ViolationFilter>()
            .isolate_hits = false;
        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(shells).unwrap(),
            Group::Shells.default_visibility()
        );
        assert_eq!(
            *app.world().get::<Visibility>(sensors).unwrap(),
            Group::Sensors.default_visibility()
        );
    }

    #[test]
    fn group_isolation_restores_prior_visibility_not_default_on_exit() {
        // The user hand-hides Shells (whose default is visible) before isolating.
        // Leaving isolate must restore exactly that prior (hidden) state, not reset
        // Shells back to its default-visible — the snapshot/restore contract.
        let mut app = App::new();
        app.insert_resource(ViolationFilter::default())
            .insert_resource(report_with_sensor_hit())
            .add_systems(Update, apply_group_isolation);
        let sensors = app
            .world_mut()
            .spawn((GroupTag(Group::Sensors), Visibility::Inherited))
            .id();
        // Shells: default-visible, but the user manually hid it.
        let shells = app
            .world_mut()
            .spawn((GroupTag(Group::Shells), Visibility::Hidden))
            .id();
        app.update();

        app.world_mut()
            .resource_mut::<ViolationFilter>()
            .isolate_hits = true;
        app.update();
        // Isolation shows the contacted sensors, hides everything else.
        assert_eq!(
            *app.world().get::<Visibility>(sensors).unwrap(),
            Visibility::Inherited
        );

        app.world_mut()
            .resource_mut::<ViolationFilter>()
            .isolate_hits = false;
        app.update();
        // Shells returns to the user's prior HIDDEN state, NOT default-visible.
        assert_eq!(
            *app.world().get::<Visibility>(shells).unwrap(),
            Visibility::Hidden
        );
        assert_ne!(
            *app.world().get::<Visibility>(shells).unwrap(),
            Group::Shells.default_visibility()
        );
    }

    #[test]
    fn group_isolation_restores_when_report_has_no_hits() {
        let mut app = App::new();
        app.insert_resource(ViolationFilter::default())
            .insert_resource(report_with_sensor_hit())
            .add_systems(Update, apply_group_isolation);
        let sensors = app
            .world_mut()
            .spawn((GroupTag(Group::Sensors), Visibility::Inherited))
            .id();
        let shells = app
            .world_mut()
            .spawn((GroupTag(Group::Shells), Visibility::Inherited))
            .id();

        app.world_mut()
            .resource_mut::<ViolationFilter>()
            .isolate_hits = true;
        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(sensors).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            *app.world().get::<Visibility>(shells).unwrap(),
            Visibility::Hidden
        );

        app.insert_resource(report_without_hits());
        app.update();

        assert_eq!(
            *app.world().get::<Visibility>(sensors).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            *app.world().get::<Visibility>(shells).unwrap(),
            Visibility::Inherited
        );
    }

    #[test]
    fn group_isolation_waits_for_a_report_before_hiding() {
        let mut app = App::new();
        app.insert_resource(ViolationFilter {
            isolate_hits: true,
            ..Default::default()
        })
        .insert_resource(HardwareContacts(None))
        .add_systems(Update, apply_group_isolation);
        let shells = app
            .world_mut()
            .spawn((GroupTag(Group::Shells), Visibility::Inherited))
            .id();

        // Isolate is on but no report exists yet → the machine is not blanked.
        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(shells).unwrap(),
            Visibility::Inherited
        );
    }

    #[test]
    fn group_isolation_leaves_visibility_alone_when_never_isolating() {
        // With isolate off, a report recompute must NOT touch group visibility —
        // otherwise it would clobber the user's manual per-group toggles. This pins
        // the `*applied` edge guard in `apply_group_isolation`.
        let mut app = App::new();
        app.insert_resource(ViolationFilter::default()) // isolate_hits = false
            .insert_resource(report_with_sensor_hit())
            .add_systems(Update, apply_group_isolation);
        let manually_hidden = app
            .world_mut()
            .spawn((GroupTag(Group::Shells), Visibility::Hidden))
            .id();
        app.update();

        // Simulate a contact-report recompute landing (marks `HardwareContacts`
        // changed) while the user is not isolating.
        app.world_mut()
            .resource_mut::<HardwareContacts>()
            .set_changed();
        app.update();

        // The manually hidden group stays hidden — it was never restored to default.
        assert_eq!(
            *app.world().get::<Visibility>(manually_hidden).unwrap(),
            Visibility::Hidden
        );
    }

    #[test]
    fn report_recompute_runs_off_main_thread() {
        AsyncComputeTaskPool::get_or_init(|| {
            TaskPoolBuilder::default()
                .num_threads(2)
                .thread_name("scene-test-async-compute".to_string())
                .build()
        });

        let coils = CoilSet::from_coils(vec![Coil {
            id: "banana_001".to_string(),
            points: vec![[0.5, 0.5, 0.0], [0.55, 0.5, 0.0], [0.6, 0.5, 0.0]],
            frames: None,
            section: None,
        }]);
        let params = Params::default();
        let clearance = hbt_clearance_core::compute(&coils, &params);

        let mut app = App::new();
        app.add_message::<CoilsChanged>()
            .init_resource::<ReportComputeWorker>()
            .init_resource::<ShellLayout>()
            .insert_resource(AppParams(params))
            .insert_resource(LoadedJsonDesigns::default())
            .insert_resource(Coils(coils))
            .insert_resource(Clearance(Some(clearance)))
            .insert_resource(Interference::default())
            .insert_resource(HardwareContacts::default())
            .insert_resource(CadDeviation::default())
            .insert_resource(ReportComputeStatus::default())
            // A real loaded design, so the analysis pipeline is active.
            .insert_resource(LoadedDesignInfo::csv("test_design", 1))
            .insert_resource(MachineMeshes {
                // Far-away vessel/shells (required structure targets) plus a test
                // target whose face at x=0.55 cuts across the coil's [0.5,0.6]
                // span, so the as-built U-channel crosses it → a real
                // `overlapping` verdict.
                shapes: Some(Arc::new(
                    MachineShapes::build(&[
                        HardwareTarget::new(
                            "vessel",
                            "Vacuum vessel",
                            cube_mesh([5.0, 5.0, 5.0], 1.0),
                        ),
                        HardwareTarget::new(
                            "shells",
                            "Conducting shells",
                            cube_mesh([-5.0, -5.0, -5.0], 1.0),
                        ),
                        HardwareTarget::new(
                            "test",
                            "test hardware",
                            cube_mesh([0.75, 0.5, 0.0], 0.2),
                        ),
                    ])
                    .expect("test machine shapes build"),
                )),
                cad_coils: vec![("banana_coil_1".to_string(), cube_mesh([0.0, 0.0, 0.0], 1.0))],
                ..default()
            })
            .add_systems(PreUpdate, recompute_reports);

        app.world_mut().write_message(CoilsChanged);
        app.update();

        assert!(app.world().resource::<ReportComputeStatus>().pending);
        assert!(app.world().resource::<Interference>().0.is_none());
        assert!(app.world().resource::<HardwareContacts>().0.is_none());
        assert!(app.world().resource::<CadDeviation>().0.is_none());

        for _ in 0..100 {
            if !app.world().resource::<ReportComputeStatus>().pending {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            app.update();
        }

        assert!(!app.world().resource::<ReportComputeStatus>().pending);
        assert!(app.world().resource::<Interference>().0.is_some());
        assert!(matches!(
            app.world().resource::<CadDeviation>().0,
            Some(Ok(_))
        ));

        // The contact pass ran on the async path and produced a per-coil verdict:
        // this coil's U-channel crosses the hardware face, so it reports overlap
        // and names the touched target.
        let contacts = app.world().resource::<HardwareContacts>();
        let contacts = contacts.0.as_ref().expect("hardware contacts computed");
        assert_eq!(contacts.len(), 1);
        assert_eq!(contacts[0].coil, "banana_001");
        assert!(
            contacts[0].overlapping(),
            "coil crossing the hardware face must report contact"
        );
        assert_eq!(contacts[0].targets.len(), 1);
        assert_eq!(contacts[0].targets[0].target_key, "test");
        assert_eq!(contacts[0].targets[0].target_label, "test hardware");
        assert!(contacts[0].targets[0].contact.overlapping);
    }

    /// The bundled boot scene runs no analysis. With `LoadedDesignInfo` still the
    /// bundled default, a `CoilsChanged` must NOT schedule a report job, and every
    /// report resource must stay empty even though the coils and machine meshes are
    /// present and the test hardware face cuts the coil span (the exact geometry
    /// that produces a hit once a real design is loaded). Hardware "hits" appear
    /// only for an actually-loaded design.
    #[test]
    fn bundled_default_runs_no_analysis() {
        // Init the async pool so a (wrongly) scheduled job would actually run and
        // populate the reports — making a broken gate fail the assertions below
        // rather than panic on an uninitialised pool.
        AsyncComputeTaskPool::get_or_init(|| {
            TaskPoolBuilder::default()
                .num_threads(2)
                .thread_name("scene-test-bundled-default".to_string())
                .build()
        });

        let coils = CoilSet::from_coils(vec![Coil {
            id: "banana_001".to_string(),
            points: vec![[0.5, 0.5, 0.0], [0.55, 0.5, 0.0], [0.6, 0.5, 0.0]],
            frames: None,
            section: None,
        }]);

        let mut app = App::new();
        app.add_message::<CoilsChanged>()
            .init_resource::<ReportComputeWorker>()
            .init_resource::<ShellLayout>()
            .insert_resource(AppParams(Params::default()))
            .insert_resource(LoadedJsonDesigns::default())
            .insert_resource(Coils(coils))
            .insert_resource(Clearance::default())
            .insert_resource(Interference::default())
            .insert_resource(HardwareContacts::default())
            .insert_resource(CadDeviation::default())
            .insert_resource(ReportComputeStatus::default())
            // No external design loaded: the boot reference scene.
            .insert_resource(LoadedDesignInfo::bundled_default(1))
            .insert_resource(MachineMeshes {
                shapes: Some(Arc::new(
                    MachineShapes::build(&[
                        HardwareTarget::new(
                            "vessel",
                            "Vacuum vessel",
                            cube_mesh([5.0, 5.0, 5.0], 1.0),
                        ),
                        HardwareTarget::new(
                            "shells",
                            "Conducting shells",
                            cube_mesh([-5.0, -5.0, -5.0], 1.0),
                        ),
                        HardwareTarget::new(
                            "test",
                            "test hardware",
                            cube_mesh([0.55, 0.5, 0.0], 0.2),
                        ),
                    ])
                    .expect("test machine shapes build"),
                )),
                cad_coils: vec![("banana_coil_1".to_string(), cube_mesh([0.0, 0.0, 0.0], 1.0))],
                ..default()
            })
            .add_systems(PreUpdate, recompute_reports);

        app.world_mut().write_message(CoilsChanged);
        // Several frames: a (wrongly) scheduled async job would have landed by now.
        for _ in 0..5 {
            app.update();
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(
            !app.world().resource::<ReportComputeStatus>().pending,
            "bundled default must not schedule a swept-solid report job"
        );
        assert!(
            app.world().resource::<Clearance>().0.is_none(),
            "bundled default must not compute clearance"
        );
        assert!(
            app.world().resource::<Interference>().0.is_none(),
            "bundled default must not compute interference"
        );
        assert!(
            app.world().resource::<HardwareContacts>().0.is_none(),
            "bundled default must not compute hardware contacts"
        );
        assert!(
            app.world().resource::<CadDeviation>().0.is_none(),
            "bundled default must not compute CAD deviation"
        );
    }

    /// A three-point banana coil at `x`, far from the vessel/shell targets of
    /// [`report_pipeline_machine`]. Two different `x` values are two different
    /// scenes for the report pipeline.
    fn memo_coils(x: f64) -> CoilSet {
        CoilSet::from_coils(vec![Coil {
            id: "banana_001".to_string(),
            points: vec![[x, 0.5, 0.0], [x + 0.05, 0.5, 0.0], [x + 0.1, 0.5, 0.0]],
            frames: None,
            section: None,
        }])
    }

    /// Ready machine shapes (the required vessel/shells targets, both far from the
    /// coils) plus one CAD overlay surface, so the report pipeline runs its full
    /// set: interference, hardware contacts and CAD deviation.
    fn report_pipeline_machine() -> MachineMeshes {
        MachineMeshes {
            shapes: Some(Arc::new(
                MachineShapes::build(&[
                    HardwareTarget::new("vessel", "Vacuum vessel", cube_mesh([5.0, 5.0, 5.0], 1.0)),
                    HardwareTarget::new(
                        "shells",
                        "Conducting shells",
                        cube_mesh([-5.0, -5.0, -5.0], 1.0),
                    ),
                ])
                .expect("test machine shapes build"),
            )),
            cad_coils: vec![("banana_coil_1".to_string(), cube_mesh([0.0, 0.0, 0.0], 1.0))],
            ..default()
        }
    }

    /// The report pipeline as the running app wires it: a real loaded design, ready
    /// machine meshes, and `recompute_reports` in PreUpdate.
    fn report_pipeline_app(coils: CoilSet, thread_name: &str) -> App {
        AsyncComputeTaskPool::get_or_init(|| {
            TaskPoolBuilder::default()
                .num_threads(2)
                .thread_name(thread_name.to_string())
                .build()
        });
        let mut app = App::new();
        app.add_message::<CoilsChanged>()
            .init_resource::<ReportComputeWorker>()
            .init_resource::<ShellLayout>()
            .insert_resource(AppParams(Params::default()))
            .insert_resource(LoadedJsonDesigns::default())
            .insert_resource(Coils(coils))
            .insert_resource(Clearance::default())
            .insert_resource(Interference::default())
            .insert_resource(HardwareContacts::default())
            .insert_resource(CadDeviation::default())
            .insert_resource(ReportComputeStatus::default())
            .insert_resource(LoadedDesignInfo::csv("test_design", 1))
            .insert_resource(report_pipeline_machine())
            .add_systems(PreUpdate, recompute_reports);
        app
    }

    /// Drive frames until the scheduled swept-solid job has landed.
    fn run_until_report_lands(app: &mut App) {
        for _ in 0..200 {
            app.update();
            if !app.world().resource::<ReportComputeStatus>().pending {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("swept-solid report job never landed");
    }

    fn scheduled_jobs(app: &App) -> u64 {
        app.world().resource::<ReportComputeWorker>().next_job_id
    }

    /// The input key must separate every input the reports are a function of.
    /// Under-hashing is the dangerous direction — it shows a stale verdict — so
    /// this pins the non-obvious members too: a `Params` field the report's math
    /// does not read today, the shell layout the hardware shapes were built at,
    /// and the CAD overlay surfaces.
    #[test]
    fn report_input_key_separates_every_scene_input() {
        let designs = LoadedJsonDesigns::default();
        let params = Params::default();
        let machine = report_pipeline_machine();
        let coils = memo_coils(0.5);
        let key = |coils: &CoilSet, params: &Params, machine: &MachineMeshes| {
            ReportInputs::resolve(&designs, coils, params, machine).key
        };

        let base = key(&coils, &params, &machine);
        assert_eq!(
            base,
            key(&memo_coils(0.5), &params, &machine),
            "an identically rebuilt scene must key identically, or nothing is ever reused"
        );
        assert_ne!(
            base,
            key(&memo_coils(0.6), &params, &machine),
            "moved coils are a different report"
        );
        assert_ne!(
            base,
            key(
                &coils,
                &Params {
                    cc_surface_limit_mm: params.cc_surface_limit_mm + 1.0,
                    ..params.clone()
                },
                &machine
            ),
            "every Params field keys, including ones today's report math ignores"
        );

        let mut moved_shells = machine.clone();
        moved_shells.applied_shell_layout = Some(ShellLayout::Outboard10MmAt45Degrees);
        assert_ne!(
            base,
            key(&coils, &params, &moved_shells),
            "the shell layout the contact shapes were built at is an input"
        );

        let mut no_cad = machine.clone();
        no_cad.cad_coils.clear();
        assert_ne!(
            base,
            key(&coils, &params, &no_cad),
            "the CAD overlay surfaces are an input"
        );
    }

    /// Two designs, the second hidden, with the scene coil set the app would hold
    /// while that is true (only the visible design's coils).
    fn one_visible_one_hidden_design() -> (LoadedJsonDesigns, CoilSet, Params) {
        let params = Params::default();
        let mut designs = LoadedJsonDesigns::default();
        designs.add(
            LoadedDesignInfo::none(),
            params.clone(),
            CoilSet::from_coils(vec![square_coil("a", 0.0)]),
            None,
        );
        // The hidden design gets a DISTINGUISHABLE bracket width on purpose: it is a
        // hashed input of `coil_audit_cache_key`, so a retention set built at the
        // fallback params instead of the design's own would produce a different key
        // here and the assertions below would catch it. With every design sharing one
        // `Params` the params half of the key is constant and cannot separate anything.
        let mut hidden_params = params.clone();
        hidden_params.bracket_w_mm += 1.0;
        let hidden_id = designs.add(
            LoadedDesignInfo::none(),
            hidden_params,
            CoilSet::from_coils(vec![square_coil("b", 5.0)]),
            None,
        );
        assert!(designs.set_visible(hidden_id, false));
        let visible = designs.visible_coils();
        assert_eq!(visible.len(), 1, "only the shown design contributes coils");
        (designs, visible, params)
    }

    /// The half of the retention fix that is the fix: `ReportInputs::resolve` derives
    /// `loaded_cache_keys` from `display_coils` — every LOADED coil — and not from the
    /// visible `coils` the job is about to walk. Deriving it from the visible set
    /// leaves the prune correct on its own terms and still evicts every hidden
    /// design's audit, which is the 302 ms hide→show rebuild the whole change exists
    /// to remove; `build_audit_coils`'s own tests are all driven with a retention set
    /// the test built, so none of them can see it.
    ///
    /// Also pins the identity the retention depends on — the id half here, the params
    /// half jointly with the fixture's distinguishable `bracket_w_mm` (see
    /// `one_visible_one_hidden_design`); `display_coils_covers_hidden_designs_at_their_own_params`
    /// states the same property from the `state` side:
    /// the key `display_coils` produces for a coil while its design is HIDDEN must be
    /// the very key `build_audit_coils` computes for it once the design is shown
    /// again. If the two spellings of "that design's coil at that design's params"
    /// ever diverged, retention would be keeping an entry the re-show could never hit,
    /// and the cache would grow while still paying the rebuild.
    #[test]
    fn resolve_retains_the_audits_of_designs_that_are_loaded_but_hidden() {
        let (mut designs, visible, params) = one_visible_one_hidden_design();
        let machine = report_pipeline_machine();

        let hidden = &designs.designs[1];
        let hidden_key = coil_audit_cache_key(
            &Coil {
                id: crate::state::scene_coil_id(hidden.id, "b"),
                ..hidden
                    .coils
                    .iter()
                    .next()
                    .expect("the design has a coil")
                    .clone()
            },
            &hidden.params,
        );

        let inputs = ReportInputs::resolve(&designs, &visible, &params, &machine);
        assert!(
            inputs.loaded_cache_keys.contains(&hidden_key),
            "the hidden design's coil is loaded, so its audit must be retained. Either \
             the retention set is being derived from the visible coils instead of \
             `display_coils`, or its hidden branch spells the key differently from the \
             one `build_audit_coils` computes on re-show (wrong coil id, or the fallback \
             params instead of the design's own)"
        );
        assert_eq!(
            inputs.loaded_cache_keys.len(),
            2,
            "one visible coil plus one hidden coil is the whole loaded scene"
        );

        // Show the hidden design: the key the job now audits under is the same one
        // retention was holding, so the entry it kept is the entry the job hits.
        assert!(designs.set_visible(1, true));
        let shown = designs.visible_coils();
        let shown_inputs = ReportInputs::resolve(&designs, &shown, &params, &machine);
        let audited: HashSet<u64> = shown
            .iter()
            .zip(&shown_inputs.coil_params)
            .map(|(coil, coil_params)| coil_audit_cache_key(coil, coil_params))
            .collect();
        assert!(
            audited.contains(&hidden_key),
            "re-showing the design must audit it under the key it was retained by, or \
             retention keeps an entry that can never be hit"
        );
    }

    /// `build_audit_coils` prunes to `loaded_cache_keys` alone, which is only safe
    /// because a job's own audit set is a subset of it. Both descend from the same
    /// `coils` and `coil_design_params` inside one `ReportInputs::resolve` — the shown
    /// branch of `display_coils` IS that pair — so the subset relation is structural
    /// rather than defended against at the prune. Pinned here, over the scene that
    /// mixes all three coil sources, so a future divergence fails loudly instead of
    /// being silently absorbed by a `|| used.contains(key)` disjunct at the prune.
    #[test]
    fn a_jobs_audit_set_is_a_subset_of_the_retention_set() {
        let (mut designs, _, params) = one_visible_one_hidden_design();
        // Plus a CSV coil, which belongs to no design and is swept at the scene params.
        let mut visible = designs.visible_coils().iter().cloned().collect::<Vec<_>>();
        visible.push(square_coil("csv_only", 9.0));
        let visible = CoilSet::from_coils(visible);
        let machine = report_pipeline_machine();

        let subset_holds = |designs: &LoadedJsonDesigns, coils: &CoilSet| {
            let inputs = ReportInputs::resolve(designs, coils, &params, &machine);
            let used: HashSet<u64> = coils
                .iter()
                .zip(&inputs.coil_params)
                .map(|(coil, coil_params)| coil_audit_cache_key(coil, coil_params))
                .collect();
            let escaped: Vec<u64> = used
                .difference(&inputs.loaded_cache_keys)
                .copied()
                .collect();
            assert!(
                escaped.is_empty(),
                "{} of this job's {} audited coils are outside the retention set {:?} — the \
                 prune would evict entries the job just built",
                escaped.len(),
                used.len(),
                escaped
            );
        };

        subset_holds(&designs, &visible);
        // And with everything shown, so the CSV coil is not the only unowned member.
        assert!(designs.set_visible(1, true));
        let all_shown = CoilSet::from_coils(
            designs
                .visible_coils()
                .iter()
                .cloned()
                .chain([square_coil("csv_only", 9.0)])
                .collect(),
        );
        subset_holds(&designs, &all_shown);
    }

    /// A `CoilsChanged` that rebuilds byte-identical coils — the per-design
    /// visibility round trip — must not re-run the ~0.6 s audit, and must leave the
    /// reports on hand untouched: re-marking `HardwareContacts` changed rebuilds
    /// every loaded-design UI row. Before the input key, this scheduled a second
    /// job and nulled all four report resources on the way.
    #[test]
    fn unchanged_inputs_neither_reschedule_nor_disturb_the_reports() {
        #[derive(Resource, Default)]
        struct SawHardwareChange(bool);

        fn watch_hardware(hardware: Res<HardwareContacts>, mut seen: ResMut<SawHardwareChange>) {
            seen.0 = hardware.is_changed();
        }

        let mut app = report_pipeline_app(memo_coils(0.5), "scene-test-memo-unchanged");
        app.init_resource::<SawHardwareChange>()
            .add_systems(Update, watch_hardware);

        app.world_mut().write_message(CoilsChanged);
        run_until_report_lands(&mut app);
        assert_eq!(scheduled_jobs(&app), 1, "the new scene is audited once");
        let audited = app.world().resource::<Interference>().0.clone();
        assert!(audited.is_some(), "the first audit must land");

        app.world_mut().write_message(CoilsChanged);
        app.update();

        assert_eq!(
            scheduled_jobs(&app),
            1,
            "unchanged inputs must not schedule a second swept-solid job"
        );
        assert_eq!(
            app.world().resource::<Interference>().0,
            audited,
            "the report on hand must survive an unchanged rebuild"
        );
        assert!(
            app.world().resource::<Clearance>().0.is_some(),
            "the analytic clearance must survive an unchanged rebuild"
        );
        assert!(
            !app.world().resource::<ReportComputeStatus>().pending,
            "nothing is pending: no job was scheduled"
        );
        assert!(
            !app.world().resource::<SawHardwareChange>().0,
            "HardwareContacts must not be re-marked changed for unchanged inputs"
        );
    }

    /// The working loop alternates two designs' visibility, so the input key
    /// alternates A, B, A, B. Each distinct scene is audited exactly once; every
    /// repeat is restored from the memo in the same frame. Before the memo, all
    /// four changes scheduled a job.
    #[test]
    fn alternating_scenes_restore_memoized_reports() {
        let (a, b) = (memo_coils(0.5), memo_coils(0.8));
        let mut app = report_pipeline_app(a.clone(), "scene-test-memo-alternating");

        app.world_mut().write_message(CoilsChanged);
        run_until_report_lands(&mut app);
        let report_a = app.world().resource::<Interference>().0.clone();
        assert_eq!(scheduled_jobs(&app), 1);

        app.world_mut().insert_resource(Coils(b.clone()));
        app.world_mut().write_message(CoilsChanged);
        run_until_report_lands(&mut app);
        let report_b = app.world().resource::<Interference>().0.clone();
        assert_eq!(
            scheduled_jobs(&app),
            2,
            "a different scene is a different report and must be audited"
        );
        assert_ne!(report_a, report_b, "the two scenes must differ measurably");

        app.world_mut().insert_resource(Coils(a));
        app.world_mut().write_message(CoilsChanged);
        app.update();
        assert_eq!(
            scheduled_jobs(&app),
            2,
            "returning to an audited scene must not schedule a job"
        );
        assert_eq!(
            app.world().resource::<Interference>().0,
            report_a,
            "scene A's report must be restored, in the same frame"
        );
        assert!(app.world().resource::<Clearance>().0.is_some());
        assert!(app.world().resource::<HardwareContacts>().0.is_some());
        assert!(app.world().resource::<CadDeviation>().0.is_some());

        app.world_mut().insert_resource(Coils(b));
        app.world_mut().write_message(CoilsChanged);
        app.update();
        assert_eq!(scheduled_jobs(&app), 2, "and back again, still no new job");
        assert_eq!(app.world().resource::<Interference>().0, report_b);
    }

    /// A `CoilsChanged` that resolves to the inputs a job is ALREADY running for
    /// must leave that job alone. The old code cancelled the pending job and
    /// scheduled an identical one — the orphan then ran to completion anyway,
    /// because its future has no await point to cancel at.
    ///
    /// Seeded rather than raced: the worker is put in the in-flight state for
    /// exactly these inputs, with no task to poll, so the assertion is about the
    /// scheduling rule and not about how fast a background job finishes.
    #[test]
    fn a_pending_job_is_not_duplicated_for_unchanged_inputs() {
        let coils = memo_coils(0.5);
        let machine = report_pipeline_machine();
        let inputs = ReportInputs::resolve(
            &LoadedJsonDesigns::default(),
            &coils,
            &Params::default(),
            &machine,
        );

        let mut app = report_pipeline_app(coils, "scene-test-memo-pending");
        app.insert_resource(ReportComputeWorker {
            next_job_id: 1,
            pending_job_id: Some(0),
            pending_inputs: Some(inputs.key),
            ..default()
        });

        app.world_mut().write_message(CoilsChanged);
        app.update();

        let worker = app.world().resource::<ReportComputeWorker>();
        assert_eq!(
            worker.next_job_id, 1,
            "the in-flight job already answers these inputs; a second is pure waste"
        );
        assert_eq!(
            worker.pending_job_id,
            Some(0),
            "the in-flight job must not be abandoned and re-scheduled"
        );
    }

    /// `recompute_reports` must be idempotent on a steady-state frame: with no
    /// pending task and no `CoilsChanged`, it must not mark the report resources
    /// changed. A false per-frame change on `HardwareContacts` makes
    /// `sync_loaded_design_list` despawn+respawn the loaded-design rows every frame,
    /// which destroys the Press→Release entity pairing a `Pointer<Click>` needs — so
    /// the per-design visibility toggle never fires.
    #[test]
    fn steady_state_recompute_does_not_mark_reports_changed() {
        /// A change-detector that records whether the watched resource reported
        /// `is_changed()` this run; deferred so it observes the prior system's writes.
        fn watch_hardware(hardware: Res<HardwareContacts>, mut seen: ResMut<SawChange>) {
            seen.0 = hardware.is_changed();
        }

        #[derive(Resource, Default)]
        struct SawChange(bool);

        let mut app = App::new();
        app.add_message::<CoilsChanged>()
            .init_resource::<ReportComputeWorker>()
            .init_resource::<ShellLayout>()
            .init_resource::<SawChange>()
            .insert_resource(AppParams(Params::default()))
            .insert_resource(LoadedJsonDesigns::default())
            .insert_resource(Coils(CoilSet::default()))
            .insert_resource(Clearance::default())
            .insert_resource(Interference::default())
            .insert_resource(HardwareContacts::default())
            .insert_resource(CadDeviation::default())
            .insert_resource(ReportComputeStatus::default())
            .insert_resource(LoadedDesignInfo::csv("steady", 0))
            .insert_resource(MachineMeshes::default())
            .add_systems(PreUpdate, recompute_reports)
            .add_systems(Update, watch_hardware);

        // Two updates to clear the initial added/changed ticks, then assert steady state.
        app.update();
        app.update();
        assert!(
            !app.world().resource::<SawChange>().0,
            "HardwareContacts must not be marked changed on a steady-state frame"
        );
    }

    #[test]
    fn hidden_design_contacts_do_not_tint_hardware() {
        let target = hbt_clearance_core::HardwareTargetContact {
            target_key: "vessel".to_string(),
            target_label: "Vacuum vessel".to_string(),
            contact: hbt_clearance_core::Contact {
                gap_mm: 0.0,
                witness: None,
                overlapping: true,
            },
            severity: HardwareSeverity::Hit,
            marker: None,
            regions: Vec::new(),
            target_convex: true,
        };
        let hardware = HardwareContacts(Some(vec![HardwareViolation {
            coil: "json2:banana_001".to_string(),
            targets: vec![target],
        }]));
        let visible = Coils(CoilSet::from_coils(vec![Coil {
            id: "json1:banana_001".to_string(),
            points: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            frames: None,
            section: None,
        }]));

        assert_eq!(
            target_severity(&hardware, &visible, "vessel"),
            HardwareSeverity::Clear
        );

        let visible = Coils(CoilSet::from_coils(vec![Coil {
            id: "json2:banana_001".to_string(),
            points: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            frames: None,
            section: None,
        }]));
        assert_eq!(
            target_severity(&hardware, &visible, "vessel"),
            HardwareSeverity::Hit
        );
    }

    #[test]
    fn target_tint_uses_report_severity_field() {
        let target = |severity: HardwareSeverity, overlapping: bool| {
            hbt_clearance_core::HardwareTargetContact {
                target_key: "vessel".to_string(),
                target_label: "Vacuum vessel".to_string(),
                contact: hbt_clearance_core::Contact {
                    gap_mm: if severity == HardwareSeverity::Hit {
                        0.0
                    } else {
                        2.0
                    },
                    witness: None,
                    overlapping,
                },
                severity,
                marker: None,
                regions: Vec::new(),
                target_convex: true,
            }
        };
        let visible = Coils(CoilSet::from_coils(vec![Coil {
            id: "json1:banana_001".to_string(),
            points: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            frames: None,
            section: None,
        }]));

        let hit = HardwareContacts(Some(vec![HardwareViolation {
            coil: "json1:banana_001".to_string(),
            targets: vec![target(HardwareSeverity::Hit, false)],
        }]));
        assert_eq!(
            target_severity(&hit, &visible, "vessel"),
            HardwareSeverity::Hit
        );

        let near = HardwareContacts(Some(vec![HardwareViolation {
            coil: "json1:banana_001".to_string(),
            targets: vec![target(HardwareSeverity::Near, true)],
        }]));
        assert_eq!(
            target_severity(&near, &visible, "vessel"),
            HardwareSeverity::Near
        );
    }

    #[test]
    fn gap_marker_radius_shrinks_with_gap() {
        // Inverse-with-gap: a hard overlap (0 mm) is the biggest marker, the
        // near-band edge the smallest, and a mid gap sits strictly between.
        let zero = gap_marker_radius(0.0);
        let edge = gap_marker_radius(HARDWARE_NEAR_MISS_MM);
        let mid = gap_marker_radius(HARDWARE_NEAR_MISS_MM * 0.5);
        assert!((zero - VIOLATION_MARKER_MAX_RADIUS_M).abs() < 1e-6);
        assert!((edge - VIOLATION_MARKER_MIN_RADIUS_M).abs() < 1e-6);
        assert!(edge < mid && mid < zero, "radius must fall monotonically");
        // Out-of-band gaps clamp to the edge size (never smaller, never negative).
        assert!((gap_marker_radius(HARDWARE_NEAR_MISS_MM * 2.0) - edge).abs() < 1e-6);
    }

    #[test]
    fn gap_ramp_color_runs_hit_to_near() {
        // The ramp endpoints are exactly the SSOT severity swatches, and a mid gap
        // is a genuine blend (each channel strictly between the two endpoints where
        // they differ), so hue alone tracks how close the contact is.
        let hit = Severity::Hit.color().to_linear();
        let near = Severity::Near.color().to_linear();
        let at0 = gap_ramp_color(0.0).to_linear();
        let at_edge = gap_ramp_color(HARDWARE_NEAR_MISS_MM).to_linear();
        assert!((at0.red - hit.red).abs() < 1e-6 && (at0.blue - hit.blue).abs() < 1e-6);
        assert!((at_edge.red - near.red).abs() < 1e-6 && (at_edge.green - near.green).abs() < 1e-6);
        let mid = gap_ramp_color(HARDWARE_NEAR_MISS_MM * 0.5).to_linear();
        // Hit red > Near red (vermillion vs orange in linear) → mid red strictly between.
        let (lo, hi) = (near.red.min(hit.red), near.red.max(hit.red));
        assert!(mid.red > lo && mid.red < hi, "mid is a real blend");
    }

    #[test]
    fn gap_bucket_maps_band_into_table() {
        // 0 mm → first bucket, the band edge → last bucket, all in range.
        assert_eq!(gap_bucket(0.0), 0);
        assert_eq!(gap_bucket(HARDWARE_NEAR_MISS_MM), GAP_RAMP_BUCKETS - 1);
        // Out-of-band clamps into the table (never panics on index).
        assert_eq!(
            gap_bucket(HARDWARE_NEAR_MISS_MM * 10.0),
            GAP_RAMP_BUCKETS - 1
        );
        assert_eq!(gap_bucket(-1.0), 0);
        for b in 0..GAP_RAMP_BUCKETS {
            assert!(
                gap_bucket(bucket_gap_mm(b)) == b,
                "bucket midpoint round-trips"
            );
        }
    }

    /// Whether every undirected edge is shared by exactly two triangles — the
    /// closed-manifold predicate `hbt_clearance_core` gates penetration depth on.
    fn is_closed_manifold(indices: &[u32]) -> bool {
        let mut incidence: HashMap<(u32, u32), u32> = HashMap::new();
        for face in indices.chunks_exact(3) {
            for k in 0..3 {
                let (a, b) = (face[k], face[(k + 1) % 3]);
                *incidence
                    .entry(if a < b { (a, b) } else { (b, a) })
                    .or_insert(0) += 1;
            }
        }
        !incidence.is_empty() && incidence.values().all(|&count| count == 2)
    }

    /// The harvest's central failure mode: Bevy hands us a de-indexed surface (one
    /// position per triangle corner, no shared vertices), which reads as fully
    /// open. Welding must reconstruct the shared-vertex topology so the closed
    /// cube is recognised as a closed manifold — the gate the depth report needs.
    #[test]
    fn weld_recovers_closed_manifold_from_deindexed_surface() {
        let indexed = cube_mesh([0.0, 0.0, 0.0], 0.5);
        // Simulate Bevy's non-indexed TriangleList: expand to one vertex per corner.
        let deindexed_positions: Vec<[f32; 3]> = indexed
            .indices
            .iter()
            .map(|&i| indexed.positions[i as usize])
            .collect();
        let deindexed_indices: Vec<u32> = (0..deindexed_positions.len() as u32).collect();
        assert_eq!(deindexed_positions.len(), 36, "12 triangles × 3 corners");
        assert!(
            !is_closed_manifold(&deindexed_indices),
            "de-indexed surface shares no vertices, so it must read as open"
        );

        let welded = weld_coincident_vertices(deindexed_positions, &deindexed_indices);
        assert_eq!(
            welded.positions.len(),
            8,
            "a cube welds back to its 8 corners"
        );
        assert_eq!(
            welded.indices.len(),
            36,
            "triangles are preserved, only re-indexed"
        );
        assert!(
            is_closed_manifold(&welded.indices),
            "welding must restore the closed-manifold topology depth relies on"
        );
    }

    /// The split/translate geometry is pinned in `hbt_clearance_core::shell_layout`
    /// tests; here we pin the app's own contract — layouts apply zero, one, or two
    /// exact 5 mm increments to the inserted mesh.
    #[test]
    fn shell_layout_applies_five_mm_increments_exactly() {
        let segments =
            shell_outboard_segments(cube_mesh([1.0, 0.0, 0.2], 0.05), SHELL_TRAVEL_STEP_M);
        assert_eq!(segments.len(), 1);
        let delta = Vec3::from_array(segments[0].outboard_translation);
        assert!(
            (delta.length() - SHELL_TRAVEL_STEP_M).abs() < 1.0e-6,
            "one increment is 5 mm total travel"
        );

        let nominal = shell_mesh_for_layout(&segments, ShellLayout::Nominal);
        assert_eq!(nominal, segments[0].mesh, "nominal layout is bit-exact");

        let moved_5mm = shell_mesh_for_layout(&segments, ShellLayout::Outboard5MmAt45Degrees);
        let moved_10mm = shell_mesh_for_layout(&segments, ShellLayout::Outboard10MmAt45Degrees);
        let first_nominal = Vec3::from_array(segments[0].mesh.positions[0]);
        let first_moved_5mm = Vec3::from_array(moved_5mm.positions[0]);
        let first_moved_10mm = Vec3::from_array(moved_10mm.positions[0]);
        assert!((first_moved_5mm - first_nominal - delta).length() < 1.0e-6);
        assert!((first_moved_10mm - first_nominal - 2.0 * delta).length() < 1.0e-6);
    }

    #[test]
    fn selected_layout_applies_when_shells_finish_loading_after_the_click() {
        let mut app = App::new();
        app.init_resource::<ShellLayout>()
            .insert_resource(MachineMeshes::default())
            .add_systems(Update, sync_shell_layout);

        // The control is usable while the GLB is still loading. Its changed tick is
        // consumed on this first frame, which has no shell entities yet.
        *app.world_mut().resource_mut::<ShellLayout>() = ShellLayout::Outboard10MmAt45Degrees;
        app.update();

        app.world_mut()
            .resource_mut::<MachineMeshes>()
            .shell_segments = vec![ShellSegment {
            mesh: cube_mesh([1.0, 0.0, 0.2], 0.05),
            outboard_translation: [0.005, 0.0, 0.005],
        }];
        let shell = app
            .world_mut()
            .spawn((
                ShellSegmentRender {
                    outboard_translation: Vec3::new(0.005, 0.0, 0.005),
                },
                Transform::IDENTITY,
            ))
            .id();

        app.update();

        assert_eq!(
            app.world().get::<Transform>(shell).unwrap().translation,
            Vec3::new(0.010, 0.0, 0.010),
            "a preselected layout must apply after its shell geometry arrives"
        );
    }

    /// A single edge-connected solid spanning the midplane through a shared z=0
    /// vertex ring — the topology of one source shell node's welded upper+lower
    /// pair. An open square band (no caps), so no triangle straddles z=0 and the
    /// midplane split is exact.
    fn cube_mesh(center: [f32; 3], half: f32) -> geom::Mesh {
        let [cx, cy, cz] = center;
        let positions = vec![
            [cx - half, cy - half, cz - half],
            [cx + half, cy - half, cz - half],
            [cx + half, cy + half, cz - half],
            [cx - half, cy + half, cz - half],
            [cx - half, cy - half, cz + half],
            [cx + half, cy - half, cz + half],
            [cx + half, cy + half, cz + half],
            [cx - half, cy + half, cz + half],
        ];
        let indices = vec![
            0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 1, 2, 6, 1, 6, 5, 2, 3, 7, 2, 7,
            6, 3, 0, 4, 3, 4, 7,
        ];
        geom::Mesh { positions, indices }
    }

    /// A closed 128-point circular centerline of radius 0.5 m in the z = 0 plane,
    /// centred `offset_m` along x, carrying the scene-unique id a loaded design's
    /// coil reaches [`Coils`] under. Two of these at one offset trace one curve to
    /// well inside [`COINCIDENT_CENTERLINE_TOL_M`] (the 128-chord sagitta is 0.15 mm).
    fn design_coil(design_id: LoadedDesignId, local_id: &str, offset_m: f64) -> Coil {
        let points = (0..128)
            .map(|i| {
                let angle = std::f64::consts::TAU * f64::from(i) / 128.0;
                [offset_m + 0.5 * angle.cos(), 0.5 * angle.sin(), 0.0]
            })
            .collect();
        Coil::new(crate::state::scene_coil_id(design_id, local_id), points)
    }

    /// A bare `App` holding just what `flag_coincident_visible_designs` reads and
    /// writes, with `Coils` set to `coils` and no `CoilsChanged` written yet.
    fn coincidence_test_app(coils: Vec<Coil>) -> App {
        let mut app = App::new();
        app.add_message::<CoilsChanged>()
            .init_resource::<CoincidentVisibleDesigns>()
            .insert_resource(Coils(CoilSet::from_coils(coils)))
            .add_systems(PreUpdate, flag_coincident_visible_designs);
        app
    }

    fn coincident_pairs(app: &App) -> &[CoincidentDesignPair] {
        &app.world().resource::<CoincidentVisibleDesigns>().0
    }

    #[test]
    fn two_visible_designs_tracing_one_curve_report_one_group_of_every_stacked_coil() {
        let mut app = coincidence_test_app(vec![
            design_coil(0, "banana_001", 0.0),
            design_coil(0, "banana_002", 3.0),
            design_coil(1, "banana_001", 0.0),
            design_coil(1, "banana_002", 3.0),
        ]);
        app.world_mut().write_message(CoilsChanged);
        app.update();

        assert_eq!(
            coincident_pairs(&app),
            [CoincidentDesignPair {
                design_a: 0,
                design_b: 1,
                coil_count: 2,
            }],
            "both stacked coils belong to the one design pair that spans them"
        );
    }

    #[test]
    fn a_designs_own_duplicate_coils_are_never_reported() {
        // Coincidence is a "which design is hiding behind which" question. Two coils
        // of ONE design at one place are that design's own geometry — reporting them
        // would tell the user to Solo a design against itself. The far second design
        // keeps this past the "fewer than two designs" early-out, so the
        // within-design rule itself is what has to reject the stacked pair.
        let mut app = coincidence_test_app(vec![
            design_coil(0, "banana_001", 0.0),
            design_coil(0, "banana_002", 0.0),
            design_coil(1, "banana_001", 10.0),
        ]);
        app.world_mut().write_message(CoilsChanged);
        app.update();

        assert!(
            coincident_pairs(&app).is_empty(),
            "a coil stacked on its own design's sibling spans no design pair"
        );
    }

    #[test]
    fn a_single_visible_design_reports_nothing() {
        let mut app = coincidence_test_app(vec![
            design_coil(0, "banana_001", 0.0),
            design_coil(0, "banana_002", 0.0),
        ]);
        app.world_mut().write_message(CoilsChanged);
        app.update();

        assert!(
            coincident_pairs(&app).is_empty(),
            "one visible design can never span a design pair"
        );
    }

    #[test]
    fn designs_whose_coils_stand_apart_report_nothing() {
        let mut app = coincidence_test_app(vec![
            design_coil(0, "banana_001", 0.0),
            design_coil(1, "banana_001", 2.0 * COINCIDENT_CENTERLINE_TOL_M),
            design_coil(2, "banana_001", 10.0),
        ]);
        app.world_mut().write_message(CoilsChanged);
        app.update();

        assert!(
            coincident_pairs(&app).is_empty(),
            "a 13.1 mm offset and a 10 m offset are both separations, not overlaps"
        );
    }

    #[test]
    fn hiding_one_of_two_stacked_designs_clears_the_report() {
        let stacked = vec![
            design_coil(0, "banana_001", 0.0),
            design_coil(1, "banana_001", 0.0),
        ];
        let mut app = coincidence_test_app(stacked.clone());
        app.world_mut().write_message(CoilsChanged);
        app.update();
        assert_eq!(coincident_pairs(&app).len(), 1, "both designs visible");

        // Hiding a design rebuilds `Coils` from the visible subset and writes
        // `CoilsChanged`; the report must follow it down, not latch.
        app.world_mut()
            .insert_resource(Coils(CoilSet::from_coils(stacked[..1].to_vec())));
        app.world_mut().write_message(CoilsChanged);
        app.update();

        assert!(
            coincident_pairs(&app).is_empty(),
            "hiding one design leaves nothing for the other to hide behind"
        );
    }

    #[test]
    fn an_unchanged_visible_coil_set_leaves_the_report_unmarked() {
        // The HUD warning rebuilds on `is_changed()`; a verdict recomputed to the
        // same value must not mark the resource, or every `CoilsChanged` (each
        // visibility click, each design load) would rebuild the banner for nothing.
        let mut app = coincidence_test_app(vec![
            design_coil(0, "banana_001", 0.0),
            design_coil(1, "banana_001", 0.0),
        ]);
        app.world_mut().write_message(CoilsChanged);
        app.update();

        let first_tick = app
            .world()
            .resource_ref::<CoincidentVisibleDesigns>()
            .last_changed();
        app.world_mut().write_message(CoilsChanged);
        app.update();

        assert_eq!(
            app.world()
                .resource_ref::<CoincidentVisibleDesigns>()
                .last_changed(),
            first_tick,
            "recomputing the same verdict must leave CoincidentVisibleDesigns unmarked"
        );
    }
}
