//! Shared signed-gap JSON mapping for hardware_contact_report and
//! limiter_axisym_contact_report. Only those two examples compile this module.

use hbt_clearance_core::{
    HardwareSeverity, HardwareTarget, HardwareTargetContact, HardwareViolation, SignedClearance,
};
use serde_json::json;

pub fn severity_name(severity: HardwareSeverity) -> &'static str {
    match severity {
        HardwareSeverity::Clear => "clear",
        HardwareSeverity::Near => "near",
        HardwareSeverity::Hit => "hit",
    }
}

pub fn target_json(target: &HardwareTargetContact) -> serde_json::Value {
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

pub fn signed_fields(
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

pub fn coil_contact_json(contact: &HardwareViolation) -> serde_json::Value {
    json!({
        "coil": &contact.coil,
        "severity": severity_name(contact.severity()),
        "worst_gap_mm": contact.targets.iter()
            .filter(|target| target.severity() != HardwareSeverity::Clear)
            .map(|target| target.contact.gap_mm)
            .reduce(f32::min),
        "targets": contact.targets.iter()
            .filter(|target| target.severity() != HardwareSeverity::Clear)
            .map(target_json)
            .collect::<Vec<_>>(),
    })
}

pub fn minimum_signed_gap_by_group(
    contacts: &[HardwareViolation],
    hardware: &[HardwareTarget],
) -> Vec<serde_json::Value> {
    hardware
        .iter()
        .map(|hardware_target| {
            let collected = contacts
                .iter()
                .filter_map(|coil| {
                    coil.targets
                        .iter()
                        .find(|target| target.target_key == hardware_target.key)
                        .map(|target| (coil.coil.as_str(), target))
                })
                .collect::<Vec<_>>();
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
