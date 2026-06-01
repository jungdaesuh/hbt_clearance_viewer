//! GLB load + per-group machine render.
//!
//! The `hbt_assembly.glb` carries geometry but no materials, so we walk its named
//! nodes, map each name → `Group`, and spawn the node's mesh under `MachineRoot`
//! with the group's `StandardMaterial`, `GroupTag`, `PartLabel`, and default
//! visibility. We use the named-node path (not bare `SceneRoot`) so the mapping
//! is explicit per node and the node's own transform is applied — the nodes are
//! identity in this asset, but applying the transform keeps us correct regardless.

use crate::state::{nice_label, GroupTag, MachineRoot, PartLabel};
use bevy::gltf::{Gltf, GltfMesh};
use bevy::prelude::*;

/// Spawns the Z-up→Y-up `MachineRoot` and kicks off the GLB load at startup, then
/// skins + spawns each named machine mesh under the root once the asset is ready.
pub struct ScenePlugin;

impl Plugin for ScenePlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, setup_root_and_load)
            .add_systems(Update, spawn_machine_when_loaded);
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

/// Once the `Gltf` is loaded, spawn each named node's mesh as a child of
/// `MachineRoot` with its per-group material, tags, and default visibility.
/// Runs at most once (guarded by the `spawned` latch).
fn spawn_machine_when_loaded(
    mut commands: Commands,
    mut machine: ResMut<MachineAsset>,
    gltfs: Res<Assets<Gltf>>,
    gltf_meshes: Res<Assets<GltfMesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    roots: Query<Entity, With<MachineRoot>>,
    nodes: Res<Assets<bevy::gltf::GltfNode>>,
) {
    if machine.spawned {
        return;
    }
    let Some(gltf) = gltfs.get(&machine.gltf) else {
        return;
    };
    let Ok(root) = roots.single() else {
        return;
    };

    for (name, node_handle) in gltf.named_nodes.iter() {
        let Some(group) = crate::state::Group::from_node_name(name) else {
            warn!("GLB node '{name}' has no group mapping; skipping");
            continue;
        };
        let Some(node) = nodes.get(node_handle) else {
            continue;
        };
        let Some(mesh_handle) = node.mesh.as_ref() else {
            continue;
        };
        let Some(gltf_mesh) = gltf_meshes.get(mesh_handle) else {
            continue;
        };

        // One material per group (each primitive of this node shares it).
        let material = materials.add(group.material());
        let visibility = group.default_visibility();
        let label = nice_label(name);

        for primitive in &gltf_mesh.primitives {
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

    machine.spawned = true;
    info!("machine spawned: {} named nodes", gltf.named_nodes.len());
}
