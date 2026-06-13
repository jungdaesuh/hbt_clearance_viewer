//! SCRATCH AUDIT TOOL (2026-06-12): expose parry3d self-contradictions on the
//! disputed coil↔vessel / coil↔sensors pairs by comparing its own query paths
//! (`intersection_test` vs `closest_points` vs `distance`) on identical inputs.

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::{decode_boozer_surface_json, trimesh_from_mesh, u_channel_from_params};
use parry3d::math::Pose;
use parry3d::query::{self, ClosestPoints};
use std::io::Write;

/// Dump a mesh as raw little-endian buffers: `<name>.f32` (xyz positions) and
/// `<name>.u32` (triangle indices), for the external exact-arithmetic arbiter.
fn dump_mesh(dir: &str, name: &str, mesh: &hbt_clearance_core::Mesh) -> std::io::Result<()> {
    let mut pos = std::fs::File::create(format!("{dir}/{name}.f32"))?;
    for p in &mesh.positions {
        for v in p {
            pos.write_all(&v.to_le_bytes())?;
        }
    }
    let mut idx = std::fs::File::create(format!("{dir}/{name}.u32"))?;
    for i in &mesh.indices {
        idx.write_all(&i.to_le_bytes())?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let json_path = args.next().ok_or("missing <raw-boozer.json>")?;
    let dump_dir = args.next().ok_or("missing <dump-dir>")?;
    std::fs::create_dir_all(&dump_dir)?;

    let text = std::fs::read_to_string(&json_path)?;
    let artifact = decode_boozer_surface_json(&text, "probe")?;
    let params = artifact.to_params();
    let coils = artifact.to_coil_set();

    let hardware = load_static_hardware(HARDWARE_GLB_PATH)?;
    let id = Pose::IDENTITY;

    for (coil_id, target_key) in [
        ("banana_001", "vessel"),
        ("banana_008", "vessel"),
        ("banana_002", "sensors"),
        ("banana_003", "sensors"),
        ("banana_003", "solenoid"), // control
    ] {
        let coil = coils
            .iter()
            .find(|c| c.id == coil_id)
            .ok_or_else(|| format!("no coil {coil_id}"))?;
        let coil_mesh = u_channel_from_params(&coil.points, &params);
        dump_mesh(&dump_dir, coil_id, &coil_mesh)?;
        let coil_tm = trimesh_from_mesh(&coil_mesh)?;
        let target = hardware
            .iter()
            .find(|t| t.key == target_key)
            .ok_or_else(|| format!("no target {target_key}"))?;
        dump_mesh(&dump_dir, target_key, &target.mesh)?;
        let target_tm = trimesh_from_mesh(&target.mesh)?;

        let intersects = query::intersection_test(&id, &coil_tm, &id, &target_tm)?;
        let distance_m = query::distance(&id, &coil_tm, &id, &target_tm)?;
        let closest = query::closest_points(&id, &coil_tm, &id, &target_tm, 10.0)?;
        let closest_desc = match closest {
            ClosestPoints::Intersecting => "Intersecting".to_string(),
            ClosestPoints::WithinMargin(a, b) => {
                format!("WithinMargin gap={:.4} mm", (b - a).length() * 1000.0)
            }
            ClosestPoints::Disjoint => "Disjoint".to_string(),
        };
        // Swapped argument order, the composite dispatch is order-sensitive.
        let closest_swapped = query::closest_points(&id, &target_tm, &id, &coil_tm, 10.0)?;
        let swapped_desc = match closest_swapped {
            ClosestPoints::Intersecting => "Intersecting".to_string(),
            ClosestPoints::WithinMargin(a, b) => {
                format!("WithinMargin gap={:.4} mm", (b - a).length() * 1000.0)
            }
            ClosestPoints::Disjoint => "Disjoint".to_string(),
        };
        println!(
            "{coil_id} vs {target_key}: intersection_test={intersects}, \
             distance={:.4} mm, closest_points(coil,hw)={closest_desc}, \
             closest_points(hw,coil)={swapped_desc}",
            distance_m * 1000.0
        );
    }
    Ok(())
}
