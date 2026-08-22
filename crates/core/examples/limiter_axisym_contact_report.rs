//! Real-limiter confirmation contact reporter.
//!
//! Identical in behaviour and JSON shape to [`hardware_contact_report`], but the
//! static hardware set has ONE extra target appended: the `limiters-axisym`
//! group, the real machine limiter as the surface of revolution of the
//! `HBT.limiter` contour (four plasma-facing wall runs revolved into watertight
//! slabs), harvested from the dedicated, committed
//! `crates/core/assets/limiters_axisym.glb`.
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

mod hardware_example_support;
mod hardware_report_json;

use hardware_example_support::{load_hardware_targets, load_static_hardware, HARDWARE_GLB_PATH};
use hardware_report_json::{coil_contact_json, minimum_signed_gap_by_group};
use hbt_clearance_core::{
    hardware_clearances_with_degraded, parse_boozer_render_artifact, HardwareSeverity,
    HARDWARE_NEAR_MISS_MM,
};
use serde_json::json;

/// Dedicated real-limiter asset (node `limiters_axisym`), built by
/// `oracle_confirm/build_limiters_axisym_glb.py`.
const LIMITER_AXISYM_GLB_PATH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/assets/limiters_axisym.glb");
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
    hardware.extend(
        load_hardware_targets(
            LIMITER_AXISYM_GLB_PATH,
            [(
                LIMITER_AXISYM_KEY,
                LIMITER_AXISYM_LABEL,
                LIMITER_AXISYM_NODES,
            )],
        )
        .map_err(|e| format!("import limiter GLB '{LIMITER_AXISYM_GLB_PATH}': {e}"))?,
    );

    let (contacts, degraded) = hardware_clearances_with_degraded(&coils, &params, &hardware);
    for (coil, clash) in &degraded {
        eprintln!(
            "WARNING {coil}: accessories replayed into the conductor {clash:?}; audited \
             conductor-only — hardware gaps exclude clamp bodies (~31-36 mm proud)"
        );
    }
    let hits: Vec<&_> = contacts.iter().filter(|c| c.overlapping()).collect();
    let hardware_groups: Vec<&str> = hardware.iter().map(|target| target.key.as_str()).collect();
    let vessel_shell_included =
        hardware_groups.contains(&"vessel") && hardware_groups.contains(&"shells");

    let report = json!({
        "schema_version": 2,
        "design": artifact.source.display_name,
        "winding_R0_m": params.winding_r0,
        "winding_a_m": params.winding_a,
        "bracket_width_mm": params.bracket_w_mm,
        "bracket_depth_mm": params.bracket_d_mm,
        // Part of the swept envelope, so it belongs in the receipt: width and
        // depth alone no longer determine where the section sits.
        "bracket_depth_offset_mm": params.bracket_d_offset_mm,
        "near_threshold_mm": HARDWARE_NEAR_MISS_MM,
        "hardware_groups": hardware_groups,
        "vessel_shell_included": vessel_shell_included,
        "signed_gap_contract_version": 1,
        "signed_gap_contract": "+ exact separation; - exact penetration; null when penetration is unavailable or only bounded",
        "minimum_signed_gap_by_group": minimum_signed_gap_by_group(&contacts, &hardware),
        "total_coils": contacts.len(),
        "hits": hits.len(),
        "contacts": contacts
            .iter()
            .filter(|contact| contact.severity() != HardwareSeverity::Clear)
            .map(coil_contact_json)
            .collect::<Vec<_>>(),
    });
    println!("{report}");
    Ok(())
}

fn parse_f64(label: &str, value: &str) -> Result<f64, String> {
    let parsed = value
        .parse::<f64>()
        .map_err(|e| format!("parse {label} value '{value}' as f64: {e}"))?;
    if !parsed.is_finite() {
        return Err(format!("{label} must be finite, got '{value}'"));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bracket_override_rejects_non_finite_dimensions() {
        let error = parse_f64("bracket-width-mm", "NaN")
            .expect_err("NaN must not reach swept-solid geometry");
        assert_eq!(error, "bracket-width-mm must be finite, got 'NaN'");
    }

    #[test]
    fn signed_gap_fields_do_not_collapse_unknown_depth_to_zero() {
        let (mm, status, reason, bound) = hardware_report_json::signed_fields(
            hbt_clearance_core::SignedClearance::PenetrationDepthUnavailable,
        );
        assert_eq!(mm, None);
        assert_eq!(status, "PENETRATION_NOT_EXACT");
        assert_eq!(reason, Some("penetration_depth_unavailable"));
        assert_eq!(bound, None);
    }
}
