//! Real-limiter confirmation contact reporter.
//!
//! Identical in behaviour and JSON shape to [`hardware_contact_report`], but the
//! static hardware set has ONE extra target appended: the `limiters-axisym`
//! group, the real machine limiter as the surface of revolution of the
//! `HBT.limiter` contour (four plasma-facing wall runs revolved into watertight
//! slabs), harvested from a dedicated `limiters_axisym.glb` next to
//! `hbt_assembly.glb`.
//!
//! This exists so the swept-solid parry3d oracle can be pointed at the real
//! limiter for the a0.145 keepout backfill confirmation WITHOUT disturbing the
//! canonical `hbt_assembly.glb`, `HardwareGroup::STATIC_HARDWARE`, or the
//! checked-in static-hardware key manifest — the production checker
//! (`hardware_contact_report`) and its 10-group verdict are unchanged. The extra
//! group is registered here (not in the shared `HardwareGroup` enum, which is
//! mirrored 1:1 by the interactive app's `Group` enum) as a confirmation-only
//! target, following the same key/label/node convention as every enum group:
//! stable kebab-case key `limiters-axisym`, harvested from GLB node
//! `limiters_axisym`. Keeping it local to this example leaves the shared enum and
//! its downstream match sites (core + app) byte-for-byte unchanged.
//!
//! Usage (same CLI as hardware_contact_report):
//!   limiter_axisym_contact_report <viewer-artifact.json> [bracket-width-mm] [bracket-depth-mm]
//!
//! Output: exactly one JSON object on stdout, same schema as hardware_contact_report,
//! with `hardware_groups` extended by `"limiters-axisym"`.

use hbt_clearance_core::{
    hardware_violations, parse_boozer_render_artifact, HardwareGroup, HardwareSeverity,
    HardwareTarget, Mesh,
};
use serde_json::json;

/// Canonical HBT static-hardware assembly (the 10 STATIC_HARDWARE groups), the
/// same asset the production `hardware_contact_report` loads.
const HARDWARE_GLB_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../hbt_assembly.glb");
/// Dedicated real-limiter asset (node `limiters_axisym`), built by
/// `oracle_confirm/build_limiters_axisym_glb.py`.
const LIMITER_AXISYM_GLB_PATH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../../limiters_axisym.glb");
/// Registration of the confirmation-only real-limiter group (mirrors the
/// key/label/node convention of the shared `HardwareGroup` inventory).
const LIMITER_AXISYM_KEY: &str = "limiters-axisym";
const LIMITER_AXISYM_LABEL: &str = "Limiter (axisymmetric real contour)";
const LIMITER_AXISYM_NODES: &[&str] = &["limiters_axisym"];

fn main() {
    if let Err(error) = run() {
        eprintln!("limiter_axisym_contact_report: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let artifact_path = args
        .first()
        .ok_or("missing argument: <viewer-artifact.json> path")?;
    let bracket_width_mm = args
        .get(1)
        .map(|v| parse_f64("bracket-width-mm", v))
        .transpose()?;
    let bracket_depth_mm = args
        .get(2)
        .map(|v| parse_f64("bracket-depth-mm", v))
        .transpose()?;

    let text = std::fs::read_to_string(artifact_path)
        .map_err(|e| format!("read viewer artifact '{artifact_path}': {e}"))?;
    let artifact = parse_boozer_render_artifact(&text)
        .map_err(|e| format!("parse viewer artifact '{artifact_path}': {e}"))?;
    let mut params = artifact.to_params();
    if let Some(width_mm) = bracket_width_mm {
        params.bracket_w_mm = width_mm;
    }
    if let Some(depth_mm) = bracket_depth_mm {
        params.bracket_d_mm = depth_mm;
    }
    let coils = artifact.to_coil_set();

    // Standard 10 static-hardware targets from the canonical assembly, harvested
    // exactly as the production checker does, then the real-limiter target appended.
    let mut hardware = load_static_hardware(HARDWARE_GLB_PATH)
        .map_err(|e| format!("import hardware GLB '{HARDWARE_GLB_PATH}': {e}"))?;
    hardware.push(
        load_group_target(
            LIMITER_AXISYM_GLB_PATH,
            LIMITER_AXISYM_KEY,
            LIMITER_AXISYM_LABEL,
            LIMITER_AXISYM_NODES,
        )
        .map_err(|e| format!("import limiter GLB '{LIMITER_AXISYM_GLB_PATH}': {e}"))?,
    );

    let contacts = hardware_violations(&coils, &params, &hardware);
    let hits: Vec<&_> = contacts.iter().filter(|c| c.overlapping()).collect();
    let hardware_groups: Vec<&str> = hardware.iter().map(|target| target.key.as_str()).collect();
    let vessel_shell_included =
        hardware_groups.contains(&"vessel") && hardware_groups.contains(&"shells");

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
        "contacts": contacts
            .iter()
            .filter(|contact| contact.severity() != HardwareSeverity::Clear)
            .map(|c| json!({
                "coil": &c.coil,
                "severity": severity_name(c.severity()),
                "worst_gap_mm": c.worst_gap_mm(),
                "targets": c.targets.iter().map(|target| json!({
                    "key": &target.target_key,
                    "label": &target.target_label,
                    "severity": severity_name(target.severity()),
                    "gap_mm": target.contact.gap_mm,
                    "overlapping": target.contact.overlapping,
                    "marker": target.marker.map(|marker| json!({
                        "coil_surface_m": marker.on_a,
                        "hardware_surface_m": marker.on_b,
                    })),
                })).collect::<Vec<_>>()
            }))
            .collect::<Vec<_>>(),
    });
    println!("{report}");
    Ok(())
}

fn parse_f64(label: &str, value: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .map_err(|e| format!("parse {label} value '{value}' as f64: {e}"))
}

fn severity_name(severity: HardwareSeverity) -> &'static str {
    match severity {
        HardwareSeverity::Clear => "clear",
        HardwareSeverity::Near => "near",
        HardwareSeverity::Hit => "hit",
    }
}

// ── GLB harvest (self-contained; mirrors hardware_example_support so the shared
//    module and the production hardware_contact_report binary stay untouched) ──

/// Load the 10 `STATIC_HARDWARE` targets from `glb_path`, byte-for-byte the same
/// harvest the production checker performs.
fn load_static_hardware(glb_path: &str) -> Result<Vec<HardwareTarget>, gltf::Error> {
    let (document, buffers, _images) = gltf::import(glb_path)?;
    Ok(HardwareGroup::STATIC_HARDWARE
        .iter()
        .map(|group| {
            HardwareTarget::new(
                group.key(),
                group.label(),
                extract_meshes(&document, &buffers, group.exact_node_names()),
            )
        })
        .collect())
}

/// Harvest a single group's node(s) from a dedicated GLB into a keyed target.
fn load_group_target(
    glb_path: &str,
    key: &str,
    label: &str,
    node_names: &[&str],
) -> Result<HardwareTarget, gltf::Error> {
    let (document, buffers, _images) = gltf::import(glb_path)?;
    let mesh = extract_meshes(&document, &buffers, node_names);
    Ok(HardwareTarget::new(key, label, mesh))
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
