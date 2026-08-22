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
use crate::state::design_group_of;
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
use hbt_clearance_core::{
    cad_surface_deviation, compute_grouped, geom, oriented_coil_trimesh, shell_outboard_segments,
    translated_fused_mesh, AuditCoil, CadDeviationError, CadDeviationReport, CoilAuditKey,
    CoilPairSeverity, CoilSet, HardwareGroup, HardwareSeverity, HardwareTarget, HardwareViolation,
    InterferenceReport, MachineShapes, TriMesh, HARDWARE_NEAR_MISS_MM,
};
use std::collections::HashMap;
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
                    recompute_reports.after(sync_shell_layout),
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
    pending_task: Option<Task<ReportComputeResult>>,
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
    /// `cache_generation`.
    trimesh_cache: CoilAuditCache,
    /// Highest job id allowed to prune the cache. A superseded job sees a
    /// newer value here and skips its prune, leaving the newest job's entries
    /// intact.
    cache_generation: Arc<AtomicU64>,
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
        report.worker.pending_job_id = None;
        report.worker.pending_task = None;
        report.status.pending = false;
    }

    // A shell-layout change affects only swept-solid hardware contacts. Keep the
    // independent analytic clearance and CAD centerline-deviation products intact.
    if shell_layout_dirty {
        report.interference.0 = None;
        report.hardware.0 = None;
        report.worker.pending_job_id = None;
        report.worker.pending_task = None;
        report.status.pending = false;
    }

    if !analysis_active || coils.0.is_empty() || !machine_meshes.ready() {
        return;
    }

    let report_missing = report.interference.0.is_none()
        || (!machine_meshes.cad_coils.is_empty() && report.cad_deviation.0.is_none());
    if report_missing && report.worker.pending_job_id.is_none() {
        let loaded_jsons = report.loaded_jsons.clone();
        start_report_job(
            &loaded_jsons,
            report.worker.as_mut(),
            report.status.as_mut(),
            &coils,
            &params,
            &machine_meshes,
        );
    }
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
    let Some(result) = block_on(future::poll_once(task)) else {
        return;
    };
    report.worker.pending_task = None;

    if report.worker.pending_job_id != Some(result.job_id) {
        info!("ignored stale swept-solid report job {}", result.job_id);
        return;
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

/// Build each coil's audited solid inside the report task. A cache hit skips
/// the assembly constructor entirely — trimesh AND clash verdict are both pure
/// in the key's inputs — so an incremental design drop really does rebuild
/// only the new coils. On a miss the constructor runs once; a degraded
/// assembly's own clash-check trimesh is reused directly (it IS the audited
/// conductor), so the dominant build never happens twice. The clash warning
/// here fires once per degraded coil per JOB (the display's fires per
/// rebuild); the verdict itself also reaches every consumer through
/// `InterferenceReport::degraded`.
fn build_audit_coils(
    cache: &Mutex<HashMap<u64, CachedAudit>>,
    generation: &AtomicU64,
    job_id: u64,
    coils: &CoilSet,
    coil_params: &[hbt_clearance_core::Params],
    keys: Vec<CoilAuditKey>,
) -> Vec<AuditCoil> {
    let mut used: Vec<u64> = Vec::with_capacity(keys.len());
    let audit_coils = coils
        .iter()
        .zip(coil_params)
        .zip(keys)
        .map(|((coil, params), key)| {
            let cache_key = coil_audit_cache_key(coil, params);
            used.push(cache_key);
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
                    .unwrap_or_else(|e| {
                        panic!("coil envelope TriMesh for coil {}: {e:?}", coil.id)
                    }),
                );
                if let Some(stored) = cache.lock().unwrap().get_mut(&cache_key) {
                    stored.trimesh = Some(Arc::clone(&built));
                }
                built
            });
            AuditCoil {
                id: coil.id.clone(),
                trimesh,
                key,
                clashing_accessories: entry.clashing,
            }
        })
        .collect();
    // Prune only if no newer job has started: a superseded job's body can
    // still be running here (its future has no await points to cancel at), and
    // its `used` set must not evict the newer job's freshly built entries. The
    // generation is read under the cache lock, so any newer job's inserts
    // (which happen only after it stored a newer generation) cannot interleave
    // with a stale prune.
    {
        let mut guard = cache.lock().unwrap();
        if generation.load(Ordering::Acquire) == job_id {
            guard.retain(|key, _| used.contains(key));
        }
    }
    audit_coils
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
    coils: &Coils,
    params: &AppParams,
    machine_meshes: &MachineMeshes,
) {
    let Some(shapes) = machine_meshes.shapes.clone() else {
        return;
    };

    let job_id = report_worker.next_job_id;
    report_worker.next_job_id += 1;
    report_worker.pending_job_id = Some(job_id);
    report_status.pending = true;

    // Each coil is swept at ITS OWN design's section. One `AppParams` names a single
    // design's contract, so sweeping a multi-design scene through it reported every
    // coil at the most-recently-loaded design's metal. Only the cheap per-coil
    // params resolution happens here; the assembly sweeps, clash checks, and
    // ORIENTED trimesh builds all run inside the task, off the main thread.
    let coil_params = loaded_jsons.coil_design_params(&coils.0, &params.0);
    let audit_keys = LoadedJsonDesigns::coil_audit_keys(&coils.0);
    let trimesh_cache = report_worker.trimesh_cache.clone();
    let cache_generation = Arc::clone(&report_worker.cache_generation);
    cache_generation.store(job_id, Ordering::Release);
    let coils = coils.0.clone();
    let sections_disagree = loaded_jsons.visible_sections_disagree();
    let cad_coils = machine_meshes.cad_coils.clone();
    let coil_count = coils.len();

    report_worker.pending_task = Some(AsyncComputeTaskPool::get().spawn(async move {
        let started_at = Instant::now();
        let audit_coils = build_audit_coils(
            &trimesh_cache.0,
            &cache_generation,
            job_id,
            &coils,
            &coil_params,
            audit_keys,
        );
        let report = shapes.machine_report_with_audit_coils(&audit_coils, HARDWARE_NEAR_MISS_MM);
        let coil_pair_summary = summarize_coil_pair_contacts(&coils, &report.interference);
        let cad_deviation = if cad_coils.is_empty() {
            None
        } else {
            Some(cad_surface_deviation(&coils, &cad_coils))
        };
        ReportComputeResult {
            job_id,
            elapsed: started_at.elapsed(),
            interference: report.interference,
            coil_pair_summary,
            cad_deviation,
            hardware_contacts: Some(report.hardware),
        }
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
    /// entries the latest job no longer uses are pruned.
    #[test]
    fn audit_coil_cache_reuses_and_prunes() {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let generation = AtomicU64::new(1);
        let params = vec![
            hbt_clearance_core::Params::default(),
            hbt_clearance_core::Params::default(),
        ];

        let first_set = hbt_clearance_core::CoilSet::from_coils(vec![
            square_coil("a", 0.0),
            square_coil("b", 5.0),
        ]);
        let first = build_audit_coils(
            &cache,
            &generation,
            1,
            &first_set,
            &params,
            vec![banana_key(); 2],
        );
        assert_eq!(cache.lock().unwrap().len(), 2);

        // Second job: coil `a` unchanged, coil `b` replaced by `c` elsewhere.
        generation.store(2, super::Ordering::Release);
        let second_set = hbt_clearance_core::CoilSet::from_coils(vec![
            square_coil("a", 0.0),
            square_coil("c", 9.0),
        ]);
        let second = build_audit_coils(
            &cache,
            &generation,
            2,
            &second_set,
            &params,
            vec![banana_key(); 2],
        );
        assert!(
            Arc::ptr_eq(&first[0].trimesh, &second[0].trimesh),
            "the unchanged coil must reuse the cached audit, not rebuild it"
        );
        assert_eq!(
            cache.lock().unwrap().len(),
            2,
            "the dropped coil's entry is pruned; the cache tracks the latest job"
        );
        assert!(
            !Arc::ptr_eq(&first[1].trimesh, &second[1].trimesh),
            "a different coil is a different audit"
        );
    }

    /// A superseded job's body can still be running after its `Task` handle is
    /// dropped (no await points to cancel at). Its prune must NOT evict the
    /// entries a newer job just built — that would silently defeat the cache
    /// on exactly the rapid-edit sequences it exists for.
    #[test]
    fn a_stale_job_does_not_prune_the_newer_jobs_cache() {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let generation = AtomicU64::new(2);
        let params = vec![hbt_clearance_core::Params::default()];

        // Newer job (id 2) populates the cache.
        let newer_set = hbt_clearance_core::CoilSet::from_coils(vec![square_coil("n", 3.0)]);
        let _newer = build_audit_coils(
            &cache,
            &generation,
            2,
            &newer_set,
            &params,
            vec![banana_key()],
        );
        assert_eq!(cache.lock().unwrap().len(), 1);

        // Stale job (id 1) finishes afterwards with a disjoint coil set. Its
        // prune is skipped, so the newer job's entry survives (2 entries: the
        // stale job still inserted its own, which the NEXT job will prune).
        let stale_set = hbt_clearance_core::CoilSet::from_coils(vec![square_coil("s", 7.0)]);
        let _stale = build_audit_coils(
            &cache,
            &generation,
            1,
            &stale_set,
            &params,
            vec![banana_key()],
        );
        assert_eq!(
            cache.lock().unwrap().len(),
            2,
            "stale job must not evict the newer job's entries"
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
}
