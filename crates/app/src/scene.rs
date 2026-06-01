//! GLB load + per-group machine render.
//!
//! The `hbt_assembly.glb` carries geometry but no materials, so we walk its named
//! nodes, map each name → `Group`, and spawn the node's mesh under `MachineRoot`
//! with the group's [`ClipMaterial`] (a `StandardMaterial` plus the cutaway clip
//! plane), `GroupTag`, `PartLabel`, and default visibility. We use the named-node
//! path (not bare `SceneRoot`) so the mapping is explicit per node and the node's
//! own transform is applied — the nodes are identity in this asset, but applying
//! the transform keeps us correct regardless.
//!
//! On load we also harvest the vessel + shell triangle data into [`MachineMeshes`]
//! (in the coils' physical metre frame — the node transform only, NOT the render
//! `MachineRoot` rotation — so the swept-solid interference engine, which assumes
//! coils and structures share one frame, registers them correctly). A PreUpdate
//! system then keeps [`Clearance`] + [`Interference`] in sync with the coils.

use crate::materials::{clip_material, ClipMaterial};
use crate::state::{
    nice_label, AppParams, Clearance, Coils, CoilsChanged, Group, GroupTag, Interference,
    MachineMeshes, MachineRoot, PartLabel,
};
use bevy::ecs::system::SystemParam;
use bevy::gltf::{Gltf, GltfMesh, GltfNode};
use bevy::prelude::*;
use hbt_clearance_core::{compute, geom, interference};

/// Spawns the Z-up→Y-up `MachineRoot` and kicks off the GLB load at startup, then
/// skins + spawns each named machine mesh under the root once the asset is ready,
/// harvests the vessel/shell surfaces, and recomputes clearance + interference.
pub struct ScenePlugin;

impl Plugin for ScenePlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, setup_root_and_load)
            .add_systems(Update, spawn_machine_when_loaded)
            .add_systems(PreUpdate, recompute_reports);
    }
}

/// Handle to the loading GLB + a one-shot "already spawned" latch.
#[derive(Resource)]
struct MachineAsset {
    gltf: Handle<Gltf>,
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
        gltf: asset_server.load::<Gltf>("hbt_assembly.glb"),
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
    if !asset_server.is_loaded_with_dependencies(&machine.gltf) {
        return;
    }
    let Some(gltf) = assets.gltfs.get(&machine.gltf) else {
        return;
    };
    let Ok(root) = roots.single() else {
        return;
    };

    // Accumulate the vessel (large + small ports) and shell surfaces in the coils'
    // physical metre frame; both feed the swept-solid interference engine.
    let mut vessel = MeshAccum::default();
    let mut shell = MeshAccum::default();

    for (name, node_handle) in gltf.named_nodes.iter() {
        let Some(group) = Group::from_node_name(name) else {
            warn!("GLB node '{name}' has no group mapping; skipping");
            continue;
        };
        let Some(node) = assets.nodes.get(node_handle) else {
            continue;
        };
        let Some(mesh_handle) = node.mesh.as_ref() else {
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

        for primitive in &gltf_mesh.primitives {
            // Harvest vessel/shell triangles (physical frame = node transform only).
            match group {
                Group::Vessel => {
                    if let Some(mesh) = assets.meshes.get(&primitive.mesh) {
                        vessel.add(mesh, &node.transform);
                    }
                }
                Group::Shells => {
                    if let Some(mesh) = assets.meshes.get(&primitive.mesh) {
                        shell.add(mesh, &node.transform);
                    }
                }
                _ => {}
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
    }

    machine_meshes.vessel = vessel.into_mesh();
    machine_meshes.shell = shell.into_mesh();

    machine.spawned = true;
    info!(
        "machine spawned: {} named nodes; interference meshes ready={}",
        gltf.named_nodes.len(),
        machine_meshes.ready()
    );
}

/// Recompute the clearance + interference reports. Runs the analytic clearance
/// every time the coils change (it never needs the machine meshes), and the
/// swept-solid interference once the machine meshes are available and either the
/// coils changed or interference has not yet been computed. Cheap + idempotent:
/// it does nothing on a steady-state frame.
fn recompute_reports(
    mut coils_changed: MessageReader<CoilsChanged>,
    coils: Res<Coils>,
    params: Res<AppParams>,
    machine_meshes: Res<MachineMeshes>,
    mut clearance: ResMut<Clearance>,
    mut interference_report: ResMut<Interference>,
) {
    let coils_dirty = coils_changed.read().count() > 0;

    if coils_dirty {
        clearance.0 = compute(&coils.0, &params.0);
    }

    let interference_pending = interference_report.0.is_none();
    if machine_meshes.ready() && (coils_dirty || interference_pending) {
        // `ready()` guarantees both are `Some`.
        let (Some(vessel), Some(shell)) = (&machine_meshes.vessel, &machine_meshes.shell) else {
            return;
        };
        interference_report.0 = Some(interference(&coils.0, &params.0, vessel, shell));
    }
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
