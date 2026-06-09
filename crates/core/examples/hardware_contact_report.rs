//! Machine-readable raw hardware-contact reporter.
//!
//! Loads a `*.viewer.json` design + the static HBT-EP hardware GLB exactly like
//! [`hardware_phase_scan`] does (same GLB path, same group construction), but at
//! Δφ = 0 only (NO rotation): it answers "as built, which coils touch hardware?".
//! Downstream audit tooling consumes the single JSON object this prints to stdout;
//! this binary is a pure reporter and never decides buildability or promotion.
//!
//! Usage:
//!   cargo run --release -p hbt-clearance-core --example hardware_contact_report -- \
//!     <viewer-artifact.json> [bracket-width-mm] [bracket-depth-mm]
//!
//! Optional bracket-size arguments override the artifact/default winding-pack
//! cross-section for investigation runs without re-optimizing the coil geometry.
//!
//! Output (exactly one JSON object on stdout):
//!   {"schema_version":1,"design":"<name>","total_coils":N,"hits":M,
//!    "bracket_width_mm":46.1772,"bracket_depth_mm":16.256,
//!    "hardware_groups":["vessel","shells",...],
//!    "vessel_shell_included":true,
//!    "contacts":[{"coil":"<id>","touching":["<group>",...]},...]}
//!
//! Exit code: 0 whether or not there are hits (gate logic lives in Python). Only
//! a load/processing error exits nonzero, with the message on stderr.

use hbt_clearance_core::{hardware_contacts, parse_boozer_render_artifact, Mesh};
use serde_json::json;

const GLB_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../hbt_assembly.glb");

/// Static-hardware groups, mirroring the viewer's `Group::is_static_hardware`
/// inclusion set and node mapping (state.rs); identical to `hardware_phase_scan`'s
/// `GROUPS` so the reporter and the scan check the exact same hardware envelope.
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
    if let Err(error) = run() {
        eprintln!("hardware_contact_report: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let artifact_path = std::env::args()
        .nth(1)
        .ok_or("missing argument: <viewer-artifact.json> path")?;

    let text = std::fs::read_to_string(&artifact_path)
        .map_err(|e| format!("read viewer artifact '{artifact_path}': {e}"))?;
    let artifact = parse_boozer_render_artifact(&text)
        .map_err(|e| format!("parse viewer artifact '{artifact_path}': {e}"))?;
    let mut params = artifact.to_params();
    // Investigation override: optional args 2,3 set the Type KK outer-channel
    // cross-section (mm) without re-optimizing the coils.
    if let Some(w) = std::env::args().nth(2).and_then(|s| s.parse::<f64>().ok()) {
        params.bracket_w_mm = w;
    }
    if let Some(d) = std::env::args().nth(3).and_then(|s| s.parse::<f64>().ok()) {
        params.bracket_d_mm = d;
    }
    let coils = artifact.to_coil_set();

    let (document, buffers, _images) =
        gltf::import(GLB_PATH).map_err(|e| format!("import hardware GLB '{GLB_PATH}': {e}"))?;
    let hardware: Vec<(String, Mesh)> = GROUPS
        .iter()
        .map(|(label, names)| {
            (
                (*label).to_string(),
                extract_meshes(&document, &buffers, names),
            )
        })
        .collect();

    let contacts = hardware_contacts(&coils, &params, &hardware);
    let hits: Vec<&_> = contacts.iter().filter(|c| c.overlapping()).collect();
    let hardware_groups: Vec<&str> = GROUPS.iter().map(|(label, _)| *label).collect();
    let vessel_shell_included = hardware_groups.contains(&"vessel")
        && hardware_groups.contains(&"shells");

    let report = json!({
        "schema_version": 1,
        "design": artifact.source.display_name,
        "winding_R0_m": params.winding_r0,
        "winding_a_m": params.winding_a,
        "bracket_width_mm": params.bracket_w_mm,
        "bracket_depth_mm": params.bracket_d_mm,
        "hardware_groups": hardware_groups,
        "vessel_shell_included": vessel_shell_included,
        "total_coils": contacts.len(),
        "hits": hits.len(),
        "contacts": hits
            .iter()
            .map(|c| json!({ "coil": c.coil, "touching": c.touching }))
            .collect::<Vec<_>>(),
    });
    println!("{report}");
    Ok(())
}

// --- GLB extraction (same approach as hardware_phase_scan / tests/interference.rs) ---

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
