use hbt_clearance_core::{HardwareGroup, HardwareTarget, Mesh};

pub const HARDWARE_GLB_PATH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../../hbt_assembly.glb");

pub fn load_static_hardware(glb_path: &str) -> Result<Vec<HardwareTarget>, gltf::Error> {
    load_hardware_targets(
        glb_path,
        HardwareGroup::STATIC_HARDWARE
            .iter()
            .map(|group| (group.key(), group.label(), group.exact_node_names())),
    )
}

/// Load named GLB node groups into keyed contact targets in input order.
pub fn load_hardware_targets<'a>(
    glb_path: &str,
    groups: impl IntoIterator<Item = (&'a str, &'a str, &'a [&'a str])>,
) -> Result<Vec<HardwareTarget>, gltf::Error> {
    let (document, buffers, _images) = gltf::import(glb_path)?;
    Ok(groups
        .into_iter()
        .map(|(key, label, node_names)| {
            HardwareTarget::new(key, label, extract_meshes(&document, &buffers, node_names))
        })
        .collect())
}

fn extract_meshes(
    document: &gltf::Document,
    buffers: &[gltf::buffer::Data],
    names: &[&str],
) -> Mesh {
    let mut out = Mesh {
        positions: Vec::new(),
        indices: Vec::new(),
    };
    let scene = document.default_scene().expect("default scene");
    for node in scene.nodes() {
        collect_named(&node, glam::Mat4::IDENTITY, buffers, names, &mut out);
    }
    assert!(
        !out.positions.is_empty(),
        "no vertices extracted for {names:?}"
    );
    out
}

fn collect_named(
    node: &gltf::Node,
    parent: glam::Mat4,
    buffers: &[gltf::buffer::Data],
    names: &[&str],
    out: &mut Mesh,
) {
    let local = glam::Mat4::from_cols_array_2d(&node.transform().matrix());
    let world = parent * local;
    if node.name().is_some_and(|name| names.contains(&name)) {
        append_node_meshes(node, parent, buffers, out);
        return;
    }
    for child in node.children() {
        collect_named(&child, world, buffers, names, out);
    }
}

fn append_node_meshes(
    node: &gltf::Node,
    parent: glam::Mat4,
    buffers: &[gltf::buffer::Data],
    out: &mut Mesh,
) {
    let local = glam::Mat4::from_cols_array_2d(&node.transform().matrix());
    let world = parent * local;
    if let Some(mesh) = node.mesh() {
        for primitive in mesh.primitives() {
            let reader = primitive.reader(|buffer| buffers.get(buffer.index()).map(|d| &d.0[..]));
            let positions: Vec<[f32; 3]> = reader
                .read_positions()
                .expect("primitive has POSITION")
                .map(|position| {
                    world
                        .transform_point3(glam::Vec3::from(position))
                        .to_array()
                })
                .collect();
            let base = out.positions.len() as u32;
            let indices: Vec<u32> = reader
                .read_indices()
                .expect("primitive has indices")
                .into_u32()
                .map(|index| index + base)
                .collect();
            out.positions.extend(positions);
            out.indices.extend(indices);
        }
    }
    for child in node.children() {
        append_node_meshes(&child, world, buffers, out);
    }
}
