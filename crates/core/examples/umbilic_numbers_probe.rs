//! Machine-readable banana/umbilic clearance probe for raw source inputs.
//!
//! Usage:
//!   cargo run --release -p hbt-clearance-core --example umbilic_numbers_probe -- \
//!     <raw-boozer.json> <umbilic-coil.txt>...
//!
//! The reporter prints one JSON object and exits successfully for completed
//! analyses regardless of contact verdict. Input, decoding, or GLB failures exit
//! nonzero. It is an investigation tool, not a promotion gate.

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::{
    coil_pair_contacts_with_degraded, decode_boozer_surface_json, decode_umbilic_coil_txt,
    hardware_violations, CoilFamily, CoilPairSeverity, CoilSet, HardwareSeverity,
};
use serde_json::json;
use std::path::Path;

fn main() {
    if let Err(error) = run() {
        eprintln!("umbilic_numbers_probe: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let boozer_path = args.next().ok_or("missing <raw-boozer.json>")?;
    let umbilic_paths: Vec<String> = args.collect();
    if umbilic_paths.is_empty() {
        return Err("missing one or more <umbilic-coil.txt> paths".into());
    }

    let boozer_text = std::fs::read_to_string(&boozer_path)?;
    let boozer_name = display_name(&boozer_path);
    let banana_artifact = decode_boozer_surface_json(&boozer_text, &boozer_name)?;
    let params = banana_artifact.to_params();

    let mut coils: Vec<hbt_clearance_core::Coil> =
        banana_artifact.to_coil_set().iter().cloned().collect();
    let banana_ids: Vec<String> = coils.iter().map(|coil| coil.id.clone()).collect();
    let mut umbilic_ids: Vec<String> = Vec::new();

    for path in &umbilic_paths {
        let text = std::fs::read_to_string(path)?;
        let name = display_name(path);
        let artifact = decode_umbilic_coil_txt(&text, &name)?;
        for coil in artifact.to_coil_set().iter() {
            umbilic_ids.push(coil.id.clone());
            coils.push(coil.clone());
        }
    }

    let coil_set = CoilSet::from_coils(coils);
    let (pair_contacts, degraded) = coil_pair_contacts_with_degraded(&coil_set, &params);
    for (coil, clash) in &degraded {
        eprintln!(
            "WARNING {coil}: accessories replayed into the conductor {clash:?}; audited \
             conductor-only — its gaps exclude clamp bodies (~31-36 mm proud)"
        );
    }
    let cross_family_rows: Vec<_> = pair_contacts
        .iter()
        .filter(|pair| {
            let family_a = coil_set
                .get(&pair.a)
                .map(hbt_clearance_core::Coil::family)
                .expect("pair coil exists");
            let family_b = coil_set
                .get(&pair.b)
                .map(hbt_clearance_core::Coil::family)
                .expect("pair coil exists");
            family_a != family_b
        })
        .map(|pair| {
            json!({
                "a": pair.a,
                "b": pair.b,
                "gap_mm": pair.contact.gap_mm,
                "overlapping": pair.contact.overlapping,
                "severity": coil_pair_severity_name(CoilPairSeverity::from_contact(&pair.contact)),
                "witness": pair.contact.witness.map(|witness| json!({
                    "on_a_m": witness.on_a,
                    "on_b_m": witness.on_b,
                })),
            })
        })
        .collect();

    let hardware = load_static_hardware(HARDWARE_GLB_PATH)?;
    let hardware_rows: Vec<_> = hardware_violations(&coil_set, &params, &hardware)
        .iter()
        .filter(|violation| umbilic_ids.iter().any(|id| id == &violation.coil))
        .map(|violation| {
            json!({
                "coil": violation.coil,
                "severity": hardware_severity_name(violation.severity()),
                "targets": violation.targets.iter().map(|target| json!({
                    "target": target.target_key,
                    "label": target.target_label,
                    "severity": hardware_severity_name(target.severity()),
                    "gap_mm": target.contact.gap_mm,
                    "overlapping": target.contact.overlapping,
                    "deepest_mm": target.deepest_mm(),
                    "depth_is_lower_bound": target.depth_is_lower_bound(),
                    "marker": target.marker.map(|marker| json!({
                        "coil_surface_m": marker.on_a,
                        "hardware_surface_m": marker.on_b,
                    })),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();

    let centerline_extents: Vec<_> = coil_set
        .iter()
        .filter(|coil| coil.family() == CoilFamily::Umbilic)
        .map(|coil| {
            let mut min_radius_m = f64::INFINITY;
            let mut max_radius_m = f64::NEG_INFINITY;
            let mut min_z_m = f64::INFINITY;
            let mut max_z_m = f64::NEG_INFINITY;
            for [x, y, z] in &coil.points {
                let radius_m = (x * x + y * y).sqrt();
                min_radius_m = min_radius_m.min(radius_m);
                max_radius_m = max_radius_m.max(radius_m);
                min_z_m = min_z_m.min(*z);
                max_z_m = max_z_m.max(*z);
            }
            json!({
                "coil": coil.id,
                "points": coil.points.len(),
                "centerline_R_min_m": min_radius_m,
                "centerline_R_max_m": max_radius_m,
                "centerline_Z_min_m": min_z_m,
                "centerline_Z_max_m": max_z_m,
            })
        })
        .collect();

    println!(
        "{}",
        json!({
            "banana_source": boozer_path,
            "banana_count": banana_ids.len(),
            "umbilic_ids": umbilic_ids,
            "params": {
                "winding_R0_m": params.winding_r0,
                "winding_a_m": params.winding_a,
                "banana_width_mm": params.bracket_w_mm,
                "banana_depth_mm": params.bracket_d_mm,
            },
            "umbilic_outer": {
                "width_mm": 1.086_f64 * 25.4_f64,
                "depth_mm": 0.640_f64 * 25.4_f64,
            },
            "centerline_extents": centerline_extents,
            "banana_umbilic_pairs": cross_family_rows,
            // Non-empty means those coils' gaps exclude the ~31-36 mm-proud
            // clamp bodies (audited conductor-only after an accessory clash).
            "degraded_coils": degraded.iter().map(|(coil, clash)| json!({
                "coil": coil,
                "clashing_accessories": clash,
            })).collect::<Vec<_>>(),
            "umbilic_hardware": hardware_rows,
        })
    );
    Ok(())
}

fn display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_owned()
}

fn coil_pair_severity_name(severity: CoilPairSeverity) -> &'static str {
    match severity {
        CoilPairSeverity::Clear => "clear",
        CoilPairSeverity::Near => "near",
        CoilPairSeverity::Hit => "hit",
    }
}

fn hardware_severity_name(severity: HardwareSeverity) -> &'static str {
    match severity {
        HardwareSeverity::Clear => "clear",
        HardwareSeverity::Near => "near",
        HardwareSeverity::Hit => "hit",
    }
}
