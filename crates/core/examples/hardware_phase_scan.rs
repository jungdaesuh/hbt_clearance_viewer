//! Analysis: can a rigid toroidal rotation of a loaded design dodge the static
//! hardware, or is a reshaped design needed?
//!
//! HBT-EP's background field is axisymmetric, so rotating the whole coil set by
//! Δφ about Z is physics-preserving; only the registration against the discrete
//! hardware (sensor stations, mounts, frame) changes. This scans Δφ over a full
//! turn and reports, per angle, how many coils touch hardware and which groups —
//! the same boolean parry query the viewer's contact coloring uses.
//!
//! Usage:
//!   cargo run --release -p hbt-clearance-core --example hardware_phase_scan -- \
//!     <viewer-artifact.json> [step_deg]
//!
//! Caveats (engineering, not geometry): a real re-phasing still needs mounting
//! and lead/feed port access at the new angle, and the segmented conducting
//! shells make rotation only first-order physics-equivalent.

use hbt_clearance_core::{hardware_contacts, parse_boozer_render_artifact, Coil, CoilSet, Mesh};

const GLB_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../hbt_assembly.glb");

/// Static-hardware groups, mirroring the viewer's `Group::is_static_hardware`
/// inclusion set and node mapping (state.rs); vessel/shell included so a rotation
/// that trades a sensor hit for a port hit is caught.
const GROUPS: &[(&str, &[&str])] = &[
    ("vessel", &["vessel_large_ports", "vessel_small_ports"]),
    ("shells", &["shells"]),
    ("sensors", &["sensors_PA", "sensors_TA"]),
    ("solenoid", &["mounts_HFS_sol", "mounts_LFS_sol"]),
    (
        "remc",
        &["remc_end_flange", "remc_mid_chamber", "remc_shaft_collars"],
    ),
    (
        "frame",
        &[
            "frame_piece_bend",
            "frame_piece_body1",
            "frame_piece_body2",
            "frame_piece_body3",
            "frame_piece_body4",
            "frame_piece_body5",
            "frame_piece_body6",
            "frame_piece_end",
        ],
    ),
    (
        "sample",
        &["sample_HFS_angled", "sample_HFS_flat", "sample_LFS_angled"],
    ),
    ("banana-frame", &["banana_frame_channel", "banana_collars"]),
];

fn main() {
    let mut args = std::env::args().skip(1);
    let artifact_path = args.expect_arg("viewer-artifact.json path");
    let step_deg: f64 = args.next().map_or(2.0, |s| {
        s.parse().expect("step_deg must be a number of degrees")
    });

    let text = std::fs::read_to_string(&artifact_path).expect("read viewer artifact");
    let artifact = parse_boozer_render_artifact(&text).expect("parse viewer artifact");
    let params = artifact.to_params();
    let coils = artifact.to_coil_set();
    println!(
        "design: {} ({} coils), hardware: {}, step: {step_deg}°",
        artifact.source.display_name,
        coils.len(),
        GLB_PATH
    );

    let (document, buffers, _images) = gltf::import(GLB_PATH).expect("import hbt_assembly.glb");
    let hardware: Vec<(String, Mesh)> = GROUPS
        .iter()
        .map(|(label, names)| {
            (
                label.to_string(),
                extract_meshes(&document, &buffers, names),
            )
        })
        .collect();

    let mut clear_angles: Vec<f64> = Vec::new();
    let mut phi: f64 = 0.0;
    while phi < 360.0 {
        let rotated = rotate_about_z(&coils, phi.to_radians());
        let contacts = hardware_contacts(&rotated, &params, &hardware);
        let hit_coils: Vec<&_> = contacts.iter().filter(|c| c.overlapping()).collect();
        let mut groups: Vec<&str> = hit_coils
            .iter()
            .flat_map(|c| c.touching.iter().map(String::as_str))
            .collect();
        groups.sort_unstable();
        groups.dedup();
        if hit_coils.is_empty() {
            clear_angles.push(phi);
            println!("Δφ = {phi:6.1}°  CLEAR");
        } else {
            println!(
                "Δφ = {phi:6.1}°  {:2}/{} coils touch [{}]",
                hit_coils.len(),
                contacts.len(),
                groups.join(", ")
            );
        }
        phi += step_deg;
    }

    println!();
    if clear_angles.is_empty() {
        println!(
            "NO clear toroidal phase exists at this step — rigid repositioning cannot \
             dodge the hardware; the coil shapes need re-optimization with keep-out \
             constraints."
        );
    } else {
        println!(
            "CLEAR phases ({} of {} sampled): {}",
            clear_angles.len(),
            (360.0 / step_deg) as usize,
            clear_angles
                .iter()
                .map(|a| format!("{a:.1}°"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

/// Rotate every coil centerline rigidly about the machine (Z) axis.
fn rotate_about_z(coils: &CoilSet, phi: f64) -> CoilSet {
    let (sin, cos) = phi.sin_cos();
    CoilSet::from_coils(
        coils
            .iter()
            .map(|coil| Coil {
                id: coil.id.clone(),
                points: coil
                    .points
                    .iter()
                    .map(|&[x, y, z]| [x * cos - y * sin, x * sin + y * cos, z])
                    .collect(),
            })
            .collect(),
    )
}

trait ExpectArg {
    fn expect_arg(&mut self, what: &str) -> String;
}

impl ExpectArg for std::iter::Skip<std::env::Args> {
    fn expect_arg(&mut self, what: &str) -> String {
        self.next().unwrap_or_else(|| {
            eprintln!("missing argument: {what}");
            std::process::exit(2);
        })
    }
}

// --- GLB extraction (same approach as tests/interference.rs) -----------------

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
    if node.name().is_some_and(|n| names.contains(&n)) {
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
        for prim in mesh.primitives() {
            let reader = prim.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
            let positions: Vec<[f32; 3]> = reader
                .read_positions()
                .expect("primitive has POSITION")
                .map(|p| world.transform_point3(glam::Vec3::from(p)).to_array())
                .collect();
            let base = out.positions.len() as u32;
            let indices: Vec<u32> = reader
                .read_indices()
                .expect("primitive has indices")
                .into_u32()
                .map(|i| i + base)
                .collect();
            out.positions.extend(positions);
            out.indices.extend(indices);
        }
    }
    for child in node.children() {
        append_node_meshes(&child, world, buffers, out);
    }
}
