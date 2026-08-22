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
//!   cargo run --release -p hbt-clearance-core --example hardware_contact_report -- \
//!     <viewer-artifact.json> [bracket-width-mm] [bracket-depth-mm] \
//!     --probe-coil all --probe-side inboard --probe-r-le-m 0.765 \
//!     --probe-half-depth-relief-mm 1.25
//!
//! Optional bracket-size arguments override the artifact/default winding-pack
//! cross-section for investigation runs without re-optimizing the coil geometry.
//! Probe flags run a non-promotable, report-only asymmetric inboard relief study.
//!
//! Output (exactly one JSON object on stdout):
//!   {"schema_version":2,"design":"<name>","total_coils":N,"hits":M,
//!    "bracket_width_mm":46.1772,"bracket_depth_mm":16.256,
//!    "near_threshold_mm":5.0,
//!    "hardware_groups":["vessel","shells",...],
//!    "vessel_shell_included":true,
//!    "signed_gap_contract":"+separation; -exact penetration; null otherwise",
//!    "minimum_signed_gap_by_group":[{"key":"vessel",
//!      "signed_gap_mm":12.3,"status":"EXACT_SEPARATION","reason":null,
//!      "binding_coil":"banana_004"}],
//!    "contacts":[{"coil":"<id>","severity":"hit","worst_gap_mm":0.0,
//!      "targets":[{"key":"vessel","label":"Vacuum vessel","gap_mm":0.0,
//!      "overlapping":true,"severity":"hit","signed_gap_mm":null,
//!      "signed_gap_status":"PENETRATION_NOT_EXACT",
//!      "signed_gap_reason":"penetration_depth_lower_bound_only"}]}]}
//!
//! Exit code: 0 whether or not there are hits (gate logic lives in Python). Only
//! a load/processing error exits nonzero, with the message on stderr.

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::{
    hardware_clearances, hardware_clearances_with_coil_meshes, parse_boozer_render_artifact,
    u_channel_from_params_framed, u_channel_inboard_relief_from_params_framed, HardwareSeverity,
    HardwareTarget, HardwareTargetContact, HardwareViolation, SignedClearance,
    HARDWARE_NEAR_MISS_MM,
};
use serde_json::json;
use sha2::{Digest, Sha256};

struct Cli {
    artifact_path: String,
    bracket_width_mm: Option<f64>,
    bracket_depth_mm: Option<f64>,
    relief_probe: Option<ReliefProbe>,
}

struct ReliefProbe {
    coil: String,
    cylindrical_radius_le_m: f64,
    half_depth_relief_mm: f64,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("hardware_contact_report: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = parse_cli(std::env::args().skip(1).collect())?;

    let text = std::fs::read_to_string(&cli.artifact_path)
        .map_err(|e| format!("read viewer artifact '{}': {e}", cli.artifact_path))?;
    let artifact = parse_boozer_render_artifact(&text)
        .map_err(|e| format!("parse viewer artifact '{}': {e}", cli.artifact_path))?;
    let mut params = artifact.to_params();
    // Investigation override: optional args 2,3 set the Type KK outer-channel
    // cross-section (mm) without re-optimizing the coils.
    if let Some(width_mm) = cli.bracket_width_mm {
        params.bracket_w_mm = width_mm;
    }
    if let Some(depth_mm) = cli.bracket_depth_mm {
        params.bracket_d_mm = depth_mm;
    }
    let coils = artifact.to_coil_set();

    let hardware_glb_path = std::fs::canonicalize(HARDWARE_GLB_PATH)?;
    let hardware_glb_sha256 = format!("{:x}", Sha256::digest(std::fs::read(&hardware_glb_path)?));
    let hardware = load_static_hardware(HARDWARE_GLB_PATH)
        .map_err(|e| format!("import hardware GLB '{HARDWARE_GLB_PATH}': {e}"))?;

    let (contacts, probe_payload) = if let Some(probe) = &cli.relief_probe {
        let nominal_half_depth_mm = params.bracket_d_mm / 2.0;
        if probe.half_depth_relief_mm <= 0.0 {
            return Err("--probe-half-depth-relief-mm must be positive".into());
        }
        let inboard_half_depth_mm = nominal_half_depth_mm - probe.half_depth_relief_mm;
        if inboard_half_depth_mm <= 3.0 {
            return Err(format!(
                "probe leaves {inboard_half_depth_mm:.3} mm inboard half-depth; must exceed 3.000 mm wall"
            )
            .into());
        }

        let mut applied_coils = Vec::new();
        let coil_meshes = coils
            .iter()
            .map(|coil| {
                let mesh = if probe.coil == "all" || coil.id == probe.coil {
                    applied_coils.push(coil.id.clone());
                    u_channel_inboard_relief_from_params_framed(
                        coil,
                        &params,
                        inboard_half_depth_mm,
                        Some(probe.cylindrical_radius_le_m),
                    )
                } else {
                    u_channel_from_params_framed(coil, &params)
                };
                (coil.id.clone(), mesh)
            })
            .collect::<Vec<_>>();
        if applied_coils.is_empty() {
            return Err(format!(
                "--probe-coil '{}' was not found in the artifact",
                probe.coil
            )
            .into());
        }

        let contacts = hardware_clearances_with_coil_meshes(&coil_meshes, &hardware);
        let probe_payload = json!({
            "coil_selector": probe.coil,
            "applied_coils": applied_coils,
            "side": "inboard",
            "ring_selector": "cylindrical_radius_le_m",
            "cylindrical_radius_le_m": probe.cylindrical_radius_le_m,
            "base_bracket_depth_mm": params.bracket_d_mm,
            "base_half_depth_mm": nominal_half_depth_mm,
            "inboard_half_depth_relief_mm": probe.half_depth_relief_mm,
            "inboard_half_depth_mm": inboard_half_depth_mm,
        });
        (contacts, Some(probe_payload))
    } else {
        (hardware_clearances(&coils, &params, &hardware), None)
    };
    let hits: Vec<&_> = contacts.iter().filter(|c| c.overlapping()).collect();
    let hardware_groups: Vec<&str> = hardware.iter().map(|target| target.key.as_str()).collect();
    let vessel_shell_included =
        hardware_groups.contains(&"vessel") && hardware_groups.contains(&"shells");

    let mut report = json!({
        "schema_version": 2,
        "design": artifact.source.display_name,
        "winding_R0_m": params.winding_r0,
        "winding_a_m": params.winding_a,
        "bracket_width_mm": params.bracket_w_mm,
        "bracket_depth_mm": params.bracket_d_mm,
        "near_threshold_mm": HARDWARE_NEAR_MISS_MM,
        "hardware_glb_path": hardware_glb_path,
        "hardware_glb_sha256": hardware_glb_sha256,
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
            .map(|c| json!({
                "coil": &c.coil,
                "severity": severity_name(c.severity()),
                "worst_gap_mm": c.targets.iter()
                    .filter(|target| target.severity() != HardwareSeverity::Clear)
                    .map(|target| target.contact.gap_mm)
                    .reduce(f32::min),
                "targets": c.targets.iter()
                    .filter(|target| target.severity() != HardwareSeverity::Clear)
                    .map(target_json)
                    .collect::<Vec<_>>()
            }))
            .collect::<Vec<_>>(),
    });
    if let Some(probe_payload) = probe_payload {
        let object = report
            .as_object_mut()
            .expect("hardware contact report is a JSON object");
        object.insert("schema_version".to_string(), json!(2));
        object.insert("report_kind".to_string(), json!("relief_probe"));
        object.insert("promotion_eligible".to_string(), json!(false));
        object.insert("probe".to_string(), probe_payload);
    }
    println!("{report}");
    Ok(())
}

fn target_json(target: &HardwareTargetContact) -> serde_json::Value {
    let (signed_gap_mm, signed_gap_status, signed_gap_reason, depth_lower_bound_mm) =
        signed_fields(target.signed_clearance());
    json!({
        "key": &target.target_key,
        "label": &target.target_label,
        "severity": severity_name(target.severity()),
        "gap_mm": target.contact.gap_mm,
        "overlapping": target.contact.overlapping,
        "signed_gap_mm": signed_gap_mm,
        "signed_gap_status": signed_gap_status,
        "signed_gap_reason": signed_gap_reason,
        "penetration_depth_lower_bound_mm": depth_lower_bound_mm,
        "marker": target.marker.map(|marker| json!({
            "coil_surface_m": marker.on_a,
            "hardware_surface_m": marker.on_b,
        })),
    })
}

fn signed_fields(
    signed: SignedClearance,
) -> (Option<f32>, &'static str, Option<&'static str>, Option<f32>) {
    match signed {
        SignedClearance::ExactSeparation(gap_mm) => (Some(gap_mm), "EXACT_SEPARATION", None, None),
        SignedClearance::ExactPenetration(signed_mm) => {
            (Some(signed_mm), "EXACT_PENETRATION", None, None)
        }
        SignedClearance::PenetrationDepthUnavailable => (
            None,
            "PENETRATION_NOT_EXACT",
            Some("penetration_depth_unavailable"),
            None,
        ),
        SignedClearance::PenetrationDepthLowerBoundOnly(depth_mm) => (
            None,
            "PENETRATION_NOT_EXACT",
            Some("penetration_depth_lower_bound_only"),
            Some(depth_mm),
        ),
    }
}

fn minimum_signed_gap_by_group(
    contacts: &[HardwareViolation],
    hardware: &[HardwareTarget],
) -> Vec<serde_json::Value> {
    hardware
        .iter()
        .map(|hardware_target| {
            let group_contacts = contacts.iter().filter_map(|coil| {
                coil.targets
                    .iter()
                    .find(|target| target.target_key == hardware_target.key)
                    .map(|target| (coil.coil.as_str(), target))
            });
            let collected = group_contacts.collect::<Vec<_>>();
            let overlaps = collected
                .iter()
                .copied()
                .filter(|(_, target)| target.contact.overlapping)
                .collect::<Vec<_>>();

            if overlaps.is_empty() {
                return match collected
                    .iter()
                    .copied()
                    .min_by(|a, b| a.1.contact.gap_mm.total_cmp(&b.1.contact.gap_mm))
                {
                    Some((coil, target)) => json!({
                        "key": &hardware_target.key,
                        "signed_gap_mm": target.contact.gap_mm,
                        "status": "EXACT_SEPARATION",
                        "reason": null,
                        "binding_coil": coil,
                        "penetration_depth_lower_bound_mm": null,
                    }),
                    None => json!({
                        "key": &hardware_target.key,
                        "signed_gap_mm": null,
                        "status": "NOT_MEASURED",
                        "reason": "no_coils",
                        "binding_coil": null,
                        "penetration_depth_lower_bound_mm": null,
                    }),
                };
            }

            let has_unavailable_depth = overlaps.iter().any(|(_, target)| {
                target.signed_clearance() == SignedClearance::PenetrationDepthUnavailable
            });
            let lower_bound_mm = overlaps
                .iter()
                .filter_map(|(_, target)| match target.signed_clearance() {
                    SignedClearance::PenetrationDepthLowerBoundOnly(depth_mm) => Some(depth_mm),
                    SignedClearance::ExactSeparation(_)
                    | SignedClearance::ExactPenetration(_)
                    | SignedClearance::PenetrationDepthUnavailable => None,
                })
                .reduce(f32::max);
            if has_unavailable_depth || lower_bound_mm.is_some() {
                return json!({
                    "key": &hardware_target.key,
                    "signed_gap_mm": null,
                    "status": "PENETRATION_NOT_EXACT",
                    "reason": if has_unavailable_depth {
                        "penetration_depth_unavailable"
                    } else {
                        "penetration_depth_lower_bound_only"
                    },
                    "binding_coil": null,
                    "penetration_depth_lower_bound_mm": if has_unavailable_depth {
                        None
                    } else {
                        lower_bound_mm
                    },
                });
            }

            let (coil, signed_mm) = overlaps
                .iter()
                .filter_map(|(coil, target)| {
                    target
                        .signed_clearance()
                        .exact_mm()
                        .map(|value| (*coil, value))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .expect("overlap with exact depths has a signed value");
            json!({
                "key": &hardware_target.key,
                "signed_gap_mm": signed_mm,
                "status": "EXACT_PENETRATION",
                "reason": null,
                "binding_coil": coil,
                "penetration_depth_lower_bound_mm": null,
            })
        })
        .collect()
}

fn parse_cli(args: Vec<String>) -> Result<Cli, String> {
    if args.is_empty() {
        return Err("missing argument: <viewer-artifact.json> path".to_string());
    }

    let artifact_path = args[0].clone();
    let mut positional = Vec::new();
    let mut probe_coil = None;
    let mut probe_side = None;
    let mut probe_r_le_m = None;
    let mut probe_half_depth_relief_mm = None;
    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "--probe-coil" => {
                index += 1;
                probe_coil = Some(flag_value(&args, index, "--probe-coil")?.to_string());
            }
            "--probe-side" => {
                index += 1;
                probe_side = Some(flag_value(&args, index, "--probe-side")?.to_string());
            }
            "--probe-r-le-m" => {
                index += 1;
                let value = flag_value(&args, index, "--probe-r-le-m")?;
                probe_r_le_m = Some(parse_f64("--probe-r-le-m", value)?);
            }
            "--probe-half-depth-relief-mm" => {
                index += 1;
                let value = flag_value(&args, index, "--probe-half-depth-relief-mm")?;
                probe_half_depth_relief_mm =
                    Some(parse_f64("--probe-half-depth-relief-mm", value)?);
            }
            _ if arg.starts_with("--") => {
                return Err(format!("unknown flag: {arg}"));
            }
            _ => {
                if positional.len() == 2 {
                    return Err(format!("unexpected extra positional argument: {arg}"));
                }
                positional.push(parse_f64("bracket-size positional argument", arg)?);
            }
        }
        index += 1;
    }

    if let Some(side) = probe_side.as_deref() {
        if side != "inboard" {
            return Err(format!(
                "unsupported --probe-side '{side}'; only 'inboard' is supported"
            ));
        }
    }

    let relief_probe = match (
        probe_coil,
        probe_r_le_m,
        probe_half_depth_relief_mm,
        probe_side,
    ) {
        (None, None, None, None) => None,
        (Some(coil), Some(cylindrical_radius_le_m), Some(half_depth_relief_mm), _) => {
            Some(ReliefProbe {
                coil,
                cylindrical_radius_le_m,
                half_depth_relief_mm,
            })
        }
        _ => {
            return Err(
                "probe mode requires --probe-coil, --probe-r-le-m, and --probe-half-depth-relief-mm"
                    .to_string(),
            );
        }
    };

    Ok(Cli {
        artifact_path,
        bracket_width_mm: positional.first().copied(),
        bracket_depth_mm: positional.get(1).copied(),
        relief_probe,
    })
}

fn flag_value<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str, String> {
    args.get(index)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} requires a value"))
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
