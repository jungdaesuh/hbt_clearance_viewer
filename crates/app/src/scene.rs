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

use crate::materials::{clip_material, ClipMaterial};
use crate::state::{
    nice_label, AppParams, CadDeviation, Clearance, Coils, CoilsChanged, Group, GroupTag,
    HardwareContacts, Interference, MachineMeshes, MachineRoot, PartLabel, ReportComputeStatus,
};
use bevy::ecs::system::SystemParam;
use bevy::gltf::{Gltf, GltfMesh, GltfNode};
use bevy::prelude::*;
use bevy::tasks::{block_on, futures_lite::future, AsyncComputeTaskPool, Task};
use hbt_clearance_core::{
    cad_surface_deviation, compute, geom, CadDeviationError, CadDeviationReport, HardwareGroup,
    HardwareSeverity, HardwareTarget, HardwareViolation, InterferenceReport, MachineShapes,
    HARDWARE_NEAR_MISS_MM,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Spawns the Z-up→Y-up `MachineRoot` and kicks off the GLB load at startup, then
/// skins + spawns each named machine mesh under the root once the asset is ready,
/// harvests the vessel/shell surfaces, and recomputes clearance + interference.
pub struct ScenePlugin;

impl Plugin for ScenePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ReportComputeWorker>()
            .add_systems(Startup, setup_root_and_load)
            .add_systems(
                Update,
                (
                    spawn_machine_when_loaded,
                    tint_hardware_on_violations,
                    draw_hardware_violation_markers,
                ),
            )
            .add_systems(PreUpdate, recompute_reports);
    }
}

#[derive(Resource, Default)]
struct ReportComputeWorker {
    next_job_id: u64,
    pending_job_id: Option<u64>,
    pending_task: Option<Task<ReportComputeResult>>,
}

struct ReportComputeResult {
    job_id: u64,
    elapsed: Duration,
    interference: InterferenceReport,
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
    meshes: Res<'w, Assets<Mesh>>,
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
    mut materials: ResMut<Assets<ClipMaterial>>,
    mut machine_meshes: ResMut<MachineMeshes>,
    roots: Query<Entity, With<MachineRoot>>,
) {
    if machine.spawned {
        return;
    }
    // Wait for the GLB *and its sub-assets* (meshes) to finish loading before the
    // one-shot spawn: the vessel/shell harvest below reads the mesh CPU data out of
    // `Assets<Mesh>` directly, and the `spawned` latch means a too-early read never
    // retries — which would leave `MachineMeshes` empty (no interference).
    if !asset_server.is_loaded_with_dependencies(&machine.assembly)
        || !asset_server.is_loaded_with_dependencies(&machine.bananas)
        || !asset_server.is_loaded_with_dependencies(&machine.generated)
    {
        return;
    }
    let Some(assembly) = assets.gltfs.get(&machine.assembly) else {
        return;
    };
    let Some(bananas) = assets.gltfs.get(&machine.bananas) else {
        return;
    };
    let Some(generated) = assets.gltfs.get(&machine.generated) else {
        return;
    };
    let Ok(root) = roots.single() else {
        return;
    };

    // Accumulate every static-hardware group's surface in the coils' physical
    // metre frame; the vessel + shells targets double as the interference
    // engine's structures. The CAD banana solids are accumulated separately for
    // centerline→surface deviation, not for hardware interference.
    let mut harvested = MeshHarvest::default();

    let assembly_nodes = spawn_gltf_nodes(
        &mut commands,
        assembly,
        &assets,
        &mut materials,
        root,
        HarvestKind::Assembly,
        &mut harvested,
    );
    let cad_nodes = spawn_gltf_nodes(
        &mut commands,
        bananas,
        &assets,
        &mut materials,
        root,
        HarvestKind::CadBananas,
        &mut harvested,
    );
    let generated_nodes = spawn_gltf_nodes(
        &mut commands,
        generated,
        &assets,
        &mut materials,
        root,
        HarvestKind::Generated,
        &mut harvested,
    );

    let MeshHarvest {
        cad_coils,
        mut hardware,
    } = harvested;
    machine_meshes.cad_coils = cad_coils;
    // Per-group contact targets in `Group::ALL` order (deterministic labels),
    // prebuilt into parry shapes once; every report job shares them by `Arc`.
    let targets: Vec<HardwareTarget> = HardwareGroup::STATIC_HARDWARE
        .into_iter()
        .filter_map(|group| {
            let mesh = hardware
                .remove(&Group::from_hardware_group(group))?
                .into_mesh()?;
            Some(HardwareTarget::new(group.key(), group.label(), mesh))
        })
        .collect();
    machine_meshes.shapes = match MachineShapes::build(&targets) {
        Ok(shapes) => Some(Arc::new(shapes)),
        Err(err) => {
            warn!("static hardware shapes unavailable; no interference reports: {err}");
            None
        }
    };

    machine.spawned = true;
    info!(
        "machine spawned: {assembly_nodes} assembly nodes + {cad_nodes} CAD banana nodes + {generated_nodes} generated nodes; interference meshes ready={}; cad_surfaces={}",
        machine_meshes.ready(),
        machine_meshes.cad_coils.len()
    );
}

fn spawn_gltf_nodes(
    commands: &mut Commands,
    gltf: &Gltf,
    assets: &GltfAssets,
    materials: &mut Assets<ClipMaterial>,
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

        // One material per group (each primitive of this node shares it). The clip
        // plane starts disabled, so the look matches the bare StandardMaterial.
        let material = materials.add(clip_material(group.material()));
        let visibility = group.default_visibility();
        let label = nice_label(name);
        let mut cad_surface = MeshAccum::default();

        for primitive in &gltf_mesh.primitives {
            // Harvest triangles in the physical frame (node transform only). The
            // per-group `hardware` surfaces take every static-hardware group by
            // membership (not `HarvestKind`), so `Group::Banana` is captured from
            // whichever GLB carries it; the vessel + shells groups double as the
            // interference report's structures.
            if group.is_static_hardware() {
                if let Some(mesh) = assets.meshes.get(&primitive.mesh) {
                    harvested
                        .hardware
                        .entry(group)
                        .or_default()
                        .add(mesh, &node.transform);
                }
            }
            if group == Group::CadCoil && harvest_kind == HarvestKind::CadBananas {
                if let Some(mesh) = assets.meshes.get(&primitive.mesh) {
                    cad_surface.add(mesh, &node.transform);
                }
            }

            commands
                .spawn((
                    Mesh3d(primitive.mesh.clone()),
                    MeshMaterial3d(material.clone()),
                    node.transform,
                    visibility,
                    GroupTag(group),
                    PartLabel(label.clone()),
                ))
                .insert(ChildOf(root));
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
    /// Accumulated across all GLBs by group membership, so `Group::Banana` is
    /// captured wherever it ships; the per-group split lets the contact report
    /// name which hardware a coil touches.
    hardware: HashMap<Group, MeshAccum>,
}

/// Recompute the clearance + interference reports. Runs the analytic clearance
/// every time the coils change (it never needs the machine meshes), and the
/// swept-solid interference once the machine meshes are available and either the
/// coils changed or interference has not yet been computed. Cheap + idempotent:
/// it does nothing on a steady-state frame.
#[derive(SystemParam)]
struct ReportCtx<'w> {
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
    machine_meshes: Res<MachineMeshes>,
    mut report: ReportCtx,
) {
    drain_report_worker(&mut report);

    let coils_dirty = coils_changed.read().count() > 0;

    if coils_dirty {
        report.clearance.0 = compute(&coils.0, &params.0);
        report.interference.0 = None;
        report.hardware.0 = None;
        report.cad_deviation.0 = None;
        report.worker.pending_job_id = None;
        report.worker.pending_task = None;
        report.status.pending = false;
    }

    if coils.0.is_empty() || !machine_meshes.ready() {
        return;
    }

    let report_missing = report.interference.0.is_none()
        || (!machine_meshes.cad_coils.is_empty() && report.cad_deviation.0.is_none());
    if report_missing && report.worker.pending_job_id.is_none() {
        start_report_job(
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
                .map(|target| {
                    if target.contact.overlapping {
                        format!("{} hit", target.target_label)
                    } else {
                        format!("{} {:.1} mm", target.target_label, target.contact.gap_mm)
                    }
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

fn start_report_job(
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

    let coils = coils.0.clone();
    let params = params.0.clone();
    let cad_coils = machine_meshes.cad_coils.clone();
    let coil_count = coils.len();

    report_worker.pending_task = Some(AsyncComputeTaskPool::get().spawn(async move {
        let started_at = Instant::now();
        let report = shapes.machine_report(&coils, &params, HARDWARE_NEAR_MISS_MM);
        let cad_deviation = if cad_coils.is_empty() {
            None
        } else {
            Some(cad_surface_deviation(&coils, &cad_coils))
        };
        ReportComputeResult {
            job_id,
            elapsed: started_at.elapsed(),
            interference: report.interference,
            cad_deviation,
            hardware_contacts: Some(report.hardware),
        }
    }));

    info!("scheduled swept-solid report job {job_id} for {coil_count} coils");
}

fn tint_hardware_on_violations(
    hardware: Res<HardwareContacts>,
    coils: Res<Coils>,
    tags: Query<(&GroupTag, &MeshMaterial3d<ClipMaterial>)>,
    mut materials: ResMut<Assets<ClipMaterial>>,
) {
    if !hardware.is_changed() && !coils.is_changed() {
        return;
    }
    for (tag, handle) in &tags {
        if !tag.0.is_static_hardware() {
            continue;
        }
        let severity = target_severity(&hardware, &coils, tag.0.target_key());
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
            HardwareSeverity::Hit => LinearRgba::rgb(0.85, 0.05, 0.05),
            HardwareSeverity::Near => LinearRgba::rgb(0.55, 0.32, 0.02),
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
        if target.contact.overlapping {
            return HardwareSeverity::Hit;
        }
        severity = HardwareSeverity::Near;
    }
    severity
}

fn draw_hardware_violation_markers(
    hardware: Res<HardwareContacts>,
    coils: Res<Coils>,
    mut gizmos: Gizmos,
) {
    let Some(violations) = hardware.0.as_ref() else {
        return;
    };
    for violation in violations
        .iter()
        .filter(|violation| violation.severity() != HardwareSeverity::Clear)
    {
        let Some(coil) = coils.0.iter().find(|coil| coil.id == violation.coil) else {
            continue;
        };
        for target in &violation.targets {
            let Some(marker) = target.marker else {
                continue;
            };
            let color = match target.severity() {
                HardwareSeverity::Hit => hardware_hit_color(),
                HardwareSeverity::Near => hardware_near_color(),
                HardwareSeverity::Clear => continue,
            };
            let center = [
                (marker.on_a[0] + marker.on_b[0]) * 0.5,
                (marker.on_a[1] + marker.on_b[1]) * 0.5,
                (marker.on_a[2] + marker.on_b[2]) * 0.5,
            ];
            gizmos.sphere(zup_to_render(center), 0.014, color);
            draw_nearest_coil_region(&mut gizmos, coil, center, color);
        }
    }
}

fn draw_nearest_coil_region(
    gizmos: &mut Gizmos,
    coil: &hbt_clearance_core::Coil,
    marker: [f32; 3],
    color: Color,
) {
    if coil.points.len() < 2 {
        return;
    }
    let marker = Vec3::from_array(marker);
    let nearest = coil
        .points
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let da = (point64_to_vec3(**a) - marker).length_squared();
            let db = (point64_to_vec3(**b) - marker).length_squared();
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

fn zup_to_render(point: [f32; 3]) -> Vec3 {
    Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2) * Vec3::from_array(point)
}

fn zup_to_render64(point: [f64; 3]) -> Vec3 {
    zup_to_render([point[0] as f32, point[1] as f32, point[2] as f32])
}

fn point64_to_vec3(point: [f64; 3]) -> Vec3 {
    Vec3::new(point[0] as f32, point[1] as f32, point[2] as f32)
}

fn hardware_hit_color() -> Color {
    Color::srgb_u8(0xef, 0x5b, 0x5b)
}

fn hardware_near_color() -> Color {
    Color::srgb_u8(0xe8, 0xb1, 0x3a)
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
    /// implicit run `0,1,2,…` (every 3 consecutive vertices = one triangle).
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
        Some(geom::Mesh {
            positions: self.positions,
            indices: self.indices,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::tasks::TaskPoolBuilder;
    use hbt_clearance_core::{Coil, CoilSet, Params};
    use std::time::Duration;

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
        }]);
        let params = Params::default();
        let clearance = compute(&coils, &params);

        let mut app = App::new();
        app.add_message::<CoilsChanged>()
            .init_resource::<ReportComputeWorker>()
            .insert_resource(AppParams(params))
            .insert_resource(Coils(coils))
            .insert_resource(Clearance(clearance))
            .insert_resource(Interference::default())
            .insert_resource(HardwareContacts::default())
            .insert_resource(CadDeviation::default())
            .insert_resource(ReportComputeStatus::default())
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
            .init_resource::<SawChange>()
            .insert_resource(AppParams(Params::default()))
            .insert_resource(Coils(CoilSet::default()))
            .insert_resource(Clearance(compute(&CoilSet::default(), &Params::default())))
            .insert_resource(Interference::default())
            .insert_resource(HardwareContacts::default())
            .insert_resource(CadDeviation::default())
            .insert_resource(ReportComputeStatus::default())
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
        };
        let hardware = HardwareContacts(Some(vec![HardwareViolation {
            coil: "json2:banana_001".to_string(),
            targets: vec![target],
        }]));
        let visible = Coils(CoilSet::from_coils(vec![Coil {
            id: "json1:banana_001".to_string(),
            points: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
        }]));

        assert_eq!(
            target_severity(&hardware, &visible, "vessel"),
            HardwareSeverity::Clear
        );

        let visible = Coils(CoilSet::from_coils(vec![Coil {
            id: "json2:banana_001".to_string(),
            points: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
        }]));
        assert_eq!(
            target_severity(&hardware, &visible, "vessel"),
            HardwareSeverity::Hit
        );
    }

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
