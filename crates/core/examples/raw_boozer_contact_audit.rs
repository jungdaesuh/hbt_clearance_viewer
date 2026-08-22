//! SCRATCH AUDIT TOOL (2026-06-12): headless reproduction of the GUI's
//! hardware-contact log for a *raw* Simsopt/SIMSON BoozerSurface JSON, plus a
//! centerline dump for independent (Python) cross-checking.
//!
//! Mirrors the app path exactly: `decode_boozer_surface_json` → `to_params()` →
//! `MachineShapes::machine_report` at `HARDWARE_NEAR_MISS_MM`, against the same
//! `hbt_assembly.glb` static-hardware groups the viewer harvests.
//!
//! A raw JSON carries no winding or hardware contract of its own, so the decode
//! supplies the measured run-of-path section of the corrected 52 mm customer
//! sweep (52.5564 x 13.0821 mm, `step_52mm_hardware_contract`). It is NOT the
//! Type KK 46.1772 x 16.256 mm `Params::default` pack; numbers from before that
//! change are at the old section and are not comparable.
//!
//! Usage:
//!   cargo run --release -p hbt-clearance-core --example raw_boozer_contact_audit -- \
//!     <raw-boozer.json> <centerline-out-dir>

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::{
    decode_boozer_surface_json, CoilPairSeverity, HardwareSeverity, MachineShapes,
    HARDWARE_NEAR_MISS_MM,
};
use serde_json::json;
use std::io::Write;

fn main() {
    if let Err(error) = run() {
        eprintln!("raw_boozer_contact_audit: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let json_path = args.next().ok_or("missing <raw-boozer.json> argument")?;
    let out_dir = args.next().ok_or("missing <centerline-out-dir> argument")?;

    let text = std::fs::read_to_string(&json_path)?;
    let display_name = std::path::Path::new(&json_path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("raw.json")
        .to_string();
    let artifact = decode_boozer_surface_json(&text, &display_name)?;
    let params = artifact.to_params();
    let coils = artifact.to_coil_set();

    std::fs::create_dir_all(&out_dir)?;
    for coil in coils.iter() {
        let mut file = std::fs::File::create(format!("{out_dir}/{}.csv", coil.id))?;
        writeln!(file, "x,y,z")?;
        for &[x, y, z] in &coil.points {
            writeln!(file, "{x:.17},{y:.17},{z:.17}")?;
        }
    }

    let hardware = load_static_hardware(HARDWARE_GLB_PATH)?;
    for target in &hardware {
        let positions = &target.mesh.positions;
        let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        for p in positions {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        eprintln!(
            "target {}: {} verts, {} tris, aabb_lo={lo:?}, aabb_hi={hi:?}",
            target.key,
            positions.len(),
            target.mesh.indices.len() / 3
        );
    }
    let shapes = MachineShapes::build(&hardware)?;
    let report = shapes.machine_report(&coils, &params, HARDWARE_NEAR_MISS_MM);
    for (coil, clash) in &report.interference.degraded {
        eprintln!(
            "WARNING {coil}: accessories replayed into the conductor {clash:?} (name, \
             penetrating vertices); audited conductor-only — hardware and coil-coil gaps \
             exclude clamp bodies that stand ~31-36 mm proud on the generating design"
        );
    }

    let coil_pair_contacts: Vec<_> = report
        .interference
        .coil_coil
        .iter()
        .map(|pair| {
            let severity = CoilPairSeverity::from_contact(&pair.contact);
            json!({
                "a": &pair.a,
                "b": &pair.b,
                "severity": coil_pair_severity_name(severity),
                "gap_mm": pair.contact.gap_mm,
                "overlapping": pair.contact.overlapping,
                "witness": pair.contact.witness.map(|witness| json!({
                    "a_surface_m": witness.on_a,
                    "b_surface_m": witness.on_b,
                })),
            })
        })
        .collect();
    let coil_pair_hits = report
        .interference
        .coil_coil
        .iter()
        .filter(|pair| CoilPairSeverity::from_contact(&pair.contact) == CoilPairSeverity::Hit)
        .count();
    let coil_pair_near_misses = report
        .interference
        .coil_coil
        .iter()
        .filter(|pair| CoilPairSeverity::from_contact(&pair.contact) == CoilPairSeverity::Near)
        .count();

    let contacts: Vec<_> = report
        .hardware
        .iter()
        .map(|violation| {
            json!({
                "coil": &violation.coil,
                "severity": severity_name(violation.severity()),
                "targets": violation.targets.iter().map(|target| json!({
                    "key": &target.target_key,
                    "label": &target.target_label,
                    "severity": severity_name(target.severity()),
                    "gap_mm": target.contact.gap_mm,
                    "overlapping": target.contact.overlapping,
                    "regions": target.regions.iter().map(|region| json!({
                        "representative_m": region.representative,
                        "deepest_mm": region.deepest_mm,
                    })).collect::<Vec<_>>(),
                    "marker": target.marker.map(|marker| json!({
                        "coil_surface_m": marker.on_a,
                        "hardware_surface_m": marker.on_b,
                    })),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();

    let payload = json!({
        "design": display_name,
        "points_per_coil": coils.iter().map(|c| c.points.len()).collect::<Vec<_>>(),
        "winding_R0_m": params.winding_r0,
        "bracket_width_mm": params.bracket_w_mm,
        "bracket_depth_mm": params.bracket_d_mm,
        // Part of the swept envelope, so it belongs in the receipt: width and
        // depth alone no longer determine where the section sits.
        "bracket_depth_offset_mm": params.bracket_d_offset_mm,
        "tf_current_kA": params.tf_ka,
        "total_coils": report.hardware.len(),
        "hits": report.hardware.iter().filter(|c| c.overlapping()).count(),
        "coil_coil": {
            "total_pairs": report.interference.coil_coil.len(),
            "hits": coil_pair_hits,
            "near_misses": coil_pair_near_misses,
            "cc_min_mm": report.interference.cc_min_mm,
            "cc_min_pair": report.interference.cc_min_pair,
            "contacts": coil_pair_contacts,
        },
        "contacts": contacts,
    });
    println!("{payload}");
    Ok(())
}

fn coil_pair_severity_name(severity: CoilPairSeverity) -> &'static str {
    match severity {
        CoilPairSeverity::Clear => "clear",
        CoilPairSeverity::Near => "near",
        CoilPairSeverity::Hit => "hit",
    }
}

fn severity_name(severity: HardwareSeverity) -> &'static str {
    match severity {
        HardwareSeverity::Clear => "clear",
        HardwareSeverity::Near => "near",
        HardwareSeverity::Hit => "hit",
    }
}
