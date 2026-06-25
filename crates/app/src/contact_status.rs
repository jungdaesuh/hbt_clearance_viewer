//! Shared hardware-contact status wording for inspector rows and hover tooltips.
//!
//! The report, marker layer, and tooltip all read the same
//! `HardwareTargetContact`; this module keeps their user-facing severity text from
//! drifting into separate meanings.

use std::cmp::Ordering;

use bevy::prelude::Color;
use hbt_clearance_core::{HardwareSeverity, HardwareTargetContact, HARDWARE_NEAR_MISS_MM};

use crate::palette::Severity;

/// Status of one static-hardware target relative to one coil or target rollup.
/// Unrecorded targets are `Clear` by more than the near-miss band; the report only
/// stores targets that overlap or sit within `HARDWARE_NEAR_MISS_MM`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TargetRowStatus {
    /// Overlapping. `depth_mm` is the deepest penetration in mm when the report
    /// extracted contact regions; `lower_bound` marks non-convex targets where that
    /// depth can under-state the true penetration.
    Hit {
        depth_mm: Option<f32>,
        lower_bound: bool,
    },
    Near(f32),
    Clear,
}

/// Inspector/tooltip status for one recorded coil↔target contact, trusting the
/// report's own severity rather than re-deriving it from the overlap flag.
pub(crate) fn row_status(target: &HardwareTargetContact) -> TargetRowStatus {
    match target.severity() {
        HardwareSeverity::Hit => TargetRowStatus::Hit {
            depth_mm: target.deepest_mm(),
            lower_bound: target.depth_is_lower_bound(),
        },
        HardwareSeverity::Near => TargetRowStatus::Near(target.contact.gap_mm),
        HardwareSeverity::Clear => TargetRowStatus::Clear,
    }
}

/// Palette severity for a target row. `Severity`'s `Ord` is worsening order, so
/// row sorting and colour/glyph selection share one rank.
pub(crate) fn row_severity(status: TargetRowStatus) -> Severity {
    match status {
        TargetRowStatus::Hit { .. } => Severity::Hit,
        TargetRowStatus::Near(_) => Severity::Near,
        TargetRowStatus::Clear => Severity::Ok,
    }
}

/// Worst-first ordering: hits by descending penetration depth, then near misses
/// by ascending gap; stable callers keep input order within ties.
pub(crate) fn target_row_order(a: TargetRowStatus, b: TargetRowStatus) -> Ordering {
    row_severity(b)
        .cmp(&row_severity(a))
        .then_with(|| match (a, b) {
            (
                TargetRowStatus::Hit {
                    depth_mm: depth_a, ..
                },
                TargetRowStatus::Hit {
                    depth_mm: depth_b, ..
                },
            ) => depth_b.unwrap_or(0.0).total_cmp(&depth_a.unwrap_or(0.0)),
            (TargetRowStatus::Near(gap_a), TargetRowStatus::Near(gap_b)) => gap_a.total_cmp(&gap_b),
            _ => Ordering::Equal,
        })
}

/// Short severity word used in prose: all-caps only for actual overlaps.
pub(crate) fn status_label(status: TargetRowStatus) -> &'static str {
    match status {
        TargetRowStatus::Hit { .. } => "HIT",
        TargetRowStatus::Near(_) => "near",
        TargetRowStatus::Clear => "clear",
    }
}

/// Millimetre text without a leading glyph, used after a coil id in dense
/// hover text. Hits use negative clearance; near/clear use positive bounds.
pub(crate) fn status_measure_text(status: TargetRowStatus) -> String {
    match status {
        TargetRowStatus::Hit {
            depth_mm: Some(depth_mm),
            lower_bound,
        } => {
            let sign = if lower_bound { "≤-" } else { "-" };
            format!("{sign}{depth_mm:.1} mm")
        }
        TargetRowStatus::Hit { depth_mm: None, .. } => "≤0.0 mm".to_string(),
        TargetRowStatus::Near(gap) => format!("{gap:.1} mm"),
        TargetRowStatus::Clear => format!(">{HARDWARE_NEAR_MISS_MM:.0} mm"),
    }
}

/// Badge text + colour for one target row. The glyph is the non-colour severity
/// channel; the measure text is the same one hover details use.
pub(crate) fn target_status_text(status: TargetRowStatus) -> (String, Color) {
    let severity = row_severity(status);
    (
        format!("{} {}", severity.glyph(), status_measure_text(status)),
        severity.color(),
    )
}

/// Target status text with a `×N` coil-count suffix when more than one coil is at
/// the same status.
pub(crate) fn target_status_text_with_count(
    status: TargetRowStatus,
    coils: usize,
) -> (String, Color) {
    let (text, color) = target_status_text(status);
    if coils > 1 {
        (format!("{text} ×{coils}"), color)
    } else {
        (text, color)
    }
}

/// Number of visible 3D marker entities a target contact can spawn. Region hits
/// fan out one marker per region; near misses and region-less hits use one
/// witness marker. A missing marker witness means the report row has no marker.
pub(crate) fn marker_count_for_target(target: &HardwareTargetContact) -> usize {
    if target.marker.is_some() {
        target.regions.len().max(1)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbt_clearance_core::{Contact, ContactRegion, Witness};

    fn target(overlapping: bool, gap_mm: f32) -> HardwareTargetContact {
        HardwareTargetContact {
            target_key: "vessel".to_string(),
            target_label: "Vacuum vessel".to_string(),
            contact: Contact {
                gap_mm,
                witness: None,
                overlapping,
            },
            severity: if overlapping {
                HardwareSeverity::Hit
            } else {
                HardwareSeverity::Near
            },
            marker: Some(Witness {
                on_a: [0.0, 0.0, 0.0],
                on_b: [0.0, 0.0, 0.0],
            }),
            regions: Vec::new(),
            target_convex: true,
        }
    }

    #[test]
    fn target_status_text_carries_a_non_colour_severity_glyph() {
        assert_eq!(
            target_status_text(TargetRowStatus::Hit {
                depth_mm: None,
                lower_bound: false
            })
            .0,
            "✕ ≤0.0 mm"
        );
        assert_eq!(target_status_text(TargetRowStatus::Near(0.5)).0, "△ 0.5 mm");
        assert_eq!(target_status_text(TargetRowStatus::Clear).0, "✓ >5 mm");
    }

    #[test]
    fn hit_depth_status_reads_as_negative_gap_with_lower_bound_when_needed() {
        assert_eq!(
            status_measure_text(TargetRowStatus::Hit {
                depth_mm: Some(4.2),
                lower_bound: false
            }),
            "-4.2 mm"
        );
        assert_eq!(
            target_status_text(TargetRowStatus::Hit {
                depth_mm: Some(4.2),
                lower_bound: true
            })
            .0,
            "✕ ≤-4.2 mm"
        );
    }

    #[test]
    fn target_status_text_appends_coil_count_only_when_plural() {
        assert_eq!(
            target_status_text_with_count(
                TargetRowStatus::Hit {
                    depth_mm: None,
                    lower_bound: false
                },
                10
            )
            .0,
            "✕ ≤0.0 mm ×10"
        );
        assert_eq!(
            target_status_text_with_count(TargetRowStatus::Near(0.4), 2).0,
            "△ 0.4 mm ×2"
        );
        assert_eq!(
            target_status_text_with_count(
                TargetRowStatus::Hit {
                    depth_mm: None,
                    lower_bound: false
                },
                1
            )
            .0,
            "✕ ≤0.0 mm"
        );
    }

    #[test]
    fn hit_rows_sort_by_depth_then_regionless_hits() {
        assert_eq!(
            target_row_order(
                TargetRowStatus::Hit {
                    depth_mm: Some(6.5),
                    lower_bound: false
                },
                TargetRowStatus::Hit {
                    depth_mm: Some(2.0),
                    lower_bound: false
                }
            ),
            Ordering::Less
        );
        assert_eq!(
            target_row_order(
                TargetRowStatus::Hit {
                    depth_mm: Some(2.0),
                    lower_bound: false
                },
                TargetRowStatus::Hit {
                    depth_mm: None,
                    lower_bound: false
                }
            ),
            Ordering::Less
        );
    }

    #[test]
    fn marker_count_matches_region_fanout_contract() {
        let mut region_hit = target(true, 0.0);
        region_hit.regions = vec![
            ContactRegion {
                representative: [0.0, 0.0, 0.0],
                deepest_mm: Some(1.0),
            },
            ContactRegion {
                representative: [1.0, 0.0, 0.0],
                deepest_mm: Some(2.0),
            },
        ];
        assert_eq!(marker_count_for_target(&region_hit), 2);

        let regionless_hit = target(true, 0.0);
        assert_eq!(marker_count_for_target(&regionless_hit), 1);

        let mut no_marker = target(false, 0.4);
        no_marker.marker = None;
        assert_eq!(marker_count_for_target(&no_marker), 0);
    }
}
