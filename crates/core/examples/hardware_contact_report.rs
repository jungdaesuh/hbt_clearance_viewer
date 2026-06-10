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
//!    "contacts":[{"coil":"<id>","severity":"hit","worst_gap_mm":0.0,
//!      "targets":[{"key":"vessel","label":"Vacuum vessel","gap_mm":0.0,
//!      "overlapping":true,"severity":"hit"}]}]}
//!
//! Exit code: 0 whether or not there are hits (gate logic lives in Python). Only
//! a load/processing error exits nonzero, with the message on stderr.

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::{hardware_violations, parse_boozer_render_artifact, HardwareSeverity};
use serde_json::json;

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

    let hardware = load_static_hardware(HARDWARE_GLB_PATH)
        .map_err(|e| format!("import hardware GLB '{HARDWARE_GLB_PATH}': {e}"))?;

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

fn severity_name(severity: HardwareSeverity) -> &'static str {
    match severity {
        HardwareSeverity::Clear => "clear",
        HardwareSeverity::Near => "near",
        HardwareSeverity::Hit => "hit",
    }
}
