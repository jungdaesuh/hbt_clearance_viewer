//! Hover picking → part / per-coil tooltip (replaces the HTML `THREE.Raycaster`
//! `hover`). Adds `MeshPickingPlugin`, owns one cursor-tracking `bevy_ui` tooltip,
//! and reads the hovered entity's `PartLabel` / `CoilTag` (+ per-coil `cc` and the
//! as-built figure) through two global observers so it covers the machine parts
//! and the coil meshes alike — both of which the scene/coils plugins spawn only
//! after startup.

use bevy::ecs::system::SystemParam;
use bevy::picking::mesh_picking::MeshPickingPlugin;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use hbt_clearance_core::CoilPairSeverity;

use crate::coil_pairs::{CoilPairRow, CoilPairView};
use crate::contact_status::{
    marker_count_for_target, row_severity, row_status, status_label, status_measure_text,
    target_row_order, TargetRowStatus,
};
use crate::palette::Severity;
use crate::state::{
    AppParams, Clearance, CoilTag, Coils, FluxSurfaceTag, GroupTag, HardwareContacts, PartLabel,
};

/// Picking + hover tooltip. Global observers (not per-entity `.observe`) cover the
/// GLB parts and coil meshes that are spawned after startup; a cursor-follow system
/// keeps the one tooltip node under the pointer.
pub struct PickingPlugin;

impl Plugin for PickingPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(MeshPickingPlugin)
            .add_systems(Startup, spawn_tooltip)
            .add_observer(on_over)
            .add_observer(on_out)
            .add_systems(Update, follow_cursor);
    }
}

/// Marks the single tooltip node this plugin owns.
#[derive(Component)]
struct Tooltip;

/// Pixel offset from the cursor to the tooltip's top-left corner (HTML `+12`).
const CURSOR_OFFSET_PX: f32 = 12.0;

/// Spawn the one tooltip node, hidden, mirroring the HTML `#tip` style: dark glass
/// `#0c1018ee`, `--line` `#2a3142` border, 6px radius, `3px 7px` padding, 12px
/// white text, absolute and non-interactive so it never blocks the picker beneath.
fn spawn_tooltip(mut commands: Commands) {
    commands.spawn((
        Tooltip,
        Node {
            position_type: PositionType::Absolute,
            display: Display::None,
            padding: UiRect::axes(px(7.0), px(3.0)),
            border: UiRect::all(px(1.0)),
            border_radius: BorderRadius::all(px(6.0)),
            ..default()
        },
        BackgroundColor(Color::srgba_u8(0x0c, 0x10, 0x18, 0xee)),
        BorderColor::all(Color::srgb_u8(0x2a, 0x31, 0x42)),
        GlobalZIndex(9),
        Pickable::IGNORE,
        Text::new(""),
        TextFont {
            font_size: 12.0,
            ..default()
        },
        TextColor(Color::WHITE),
    ));
}

/// `On<Pointer<Over>>`: resolve the hovered entity's tooltip text and show it.
/// A `CoilTag` formats the per-coil clearance line (HTML `Coil {id} · cc … as-built
/// …`); a `PartLabel` is shown verbatim, and a static-hardware part appends its worst
/// coil-contact severity + the offending coils' gaps from the latest report.
/// Propagation is stopped so the same hover does not re-fire on the entity's
/// machine-root / coil-group parent.
type HoveredTargets<'w, 's> = Query<
    'w,
    's,
    (
        Option<&'static PartLabel>,
        Option<&'static CoilTag>,
        Option<&'static GroupTag>,
        Option<&'static FluxSurfaceTag>,
    ),
>;

fn on_over(
    mut over: On<Pointer<Over>>,
    hovered: HoveredTargets,
    inputs: HoverTooltipInputs,
    mut tooltip: Query<(&mut Text, &mut Node), With<Tooltip>>,
) {
    over.propagate(false);
    let Ok((label, coil, group, surface)) = hovered.get(over.entity) else {
        return;
    };
    let text = match (coil, surface, label) {
        (Some(coil), _, _) => coil_tooltip(
            coil,
            &inputs.clearance,
            inputs.params.0.bracket_w_mm,
            &inputs.pair_view,
        ),
        (None, Some(surface), _) => Some(surface_tooltip(surface)),
        (None, None, Some(label)) => {
            Some(part_tooltip(label, group, &inputs.hardware, &inputs.coils))
        }
        (None, None, None) => None,
    };
    let (Some(text), Ok((mut tip_text, mut tip_node))) = (text, tooltip.single_mut()) else {
        return;
    };
    tip_text.0 = text;
    tip_node.display = Display::Flex;
}

/// Read-only resources used to resolve hover text. Kept together so the observer's
/// signature stays under Bevy/clippy's argument-count budget as tooltip sources grow.
#[derive(SystemParam)]
struct HoverTooltipInputs<'w> {
    clearance: Res<'w, Clearance>,
    params: Res<'w, AppParams>,
    hardware: Res<'w, HardwareContacts>,
    coils: Res<'w, Coils>,
    pair_view: Res<'w, CoilPairView>,
}

fn surface_tooltip(surface: &FluxSurfaceTag) -> String {
    match surface.volume_label {
        Some(label) => format!(
            "Flux surface {}\nvolume {:.6}",
            surface.surface_index + 1,
            label
        ),
        None => format!("Flux surface {}", surface.surface_index + 1),
    }
}

/// A machine-part tooltip: the part label, plus a clearance line for static hardware.
/// When the hovered part is a contact target, the suffix names its worst severity and
/// the visible coils touching/near it with their gaps — the same `HardwareContacts`
/// rollup the scene tint uses, surfaced on hover so the physicist reads the clearance
/// without opening the panel. Parts with no contact (or before any report) show only
/// the label.
fn part_tooltip(
    label: &PartLabel,
    group: Option<&GroupTag>,
    hardware: &HardwareContacts,
    coils: &Coils,
) -> String {
    let Some(group) = group.filter(|group| group.0.is_static_hardware()) else {
        return label.0.clone();
    };
    match hardware_clearance_line(hardware, coils, group.0.target_key()) {
        Some(line) => format!("{}\n{line}", label.0),
        None => label.0.clone(),
    }
}

/// Clearance summary line for one static-hardware target. The headline names the
/// same severity/count the report row would show, while each coil uses the shared
/// signed-clearance text (`≤0.0 mm`, `-N.N mm`, or `N.N mm`). Region hits can spawn
/// more 3D balls than coils, so the headline adds a marker count when it differs.
/// `None` when no report exists yet or no visible coil contacts the target. Only
/// coils in the current `Coils` set count, so a hidden design never shows a stale
/// contact (mirrors `scene::target_severity`).
fn hardware_clearance_line(
    hardware: &HardwareContacts,
    coils: &Coils,
    target_key: &str,
) -> Option<String> {
    let violations = hardware.0.as_ref()?;
    let mut offenders: Vec<HardwareTooltipContact> = Vec::new();
    for violation in violations
        .iter()
        .filter(|violation| coils.0.iter().any(|coil| coil.id == violation.coil))
    {
        for target in violation
            .targets
            .iter()
            .filter(|target| target.target_key == target_key)
        {
            offenders.push(HardwareTooltipContact {
                coil: violation.coil.clone(),
                status: row_status(target),
                marker_count: marker_count_for_target(target),
            });
        }
    }
    if offenders.is_empty() {
        return None;
    }
    offenders
        .sort_by(|a, b| target_row_order(a.status, b.status).then_with(|| a.coil.cmp(&b.coil)));
    Some(format!(
        "{}: {}",
        hardware_tooltip_headline(&offenders),
        offenders
            .iter()
            .map(HardwareTooltipContact::detail_text)
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

struct HardwareTooltipContact {
    coil: String,
    status: TargetRowStatus,
    marker_count: usize,
}

impl HardwareTooltipContact {
    fn detail_text(&self) -> String {
        format!("{} {}", self.coil, status_measure_text(self.status))
    }
}

fn hardware_tooltip_headline(offenders: &[HardwareTooltipContact]) -> String {
    [Severity::Hit, Severity::Near]
        .into_iter()
        .filter_map(|severity| hardware_tooltip_group(offenders, severity))
        .collect::<Vec<_>>()
        .join("; ")
}

fn hardware_tooltip_group(
    offenders: &[HardwareTooltipContact],
    severity: Severity,
) -> Option<String> {
    let matching: Vec<&HardwareTooltipContact> = offenders
        .iter()
        .filter(|offender| row_severity(offender.status) == severity)
        .collect();
    let count = matching.len();
    if count == 0 {
        return None;
    }
    let marker_count: usize = matching.iter().map(|offender| offender.marker_count).sum();
    let marker_suffix = if severity == Severity::Hit && marker_count > count {
        format!(" · {marker_count} markers")
    } else {
        String::new()
    };
    let status = matching[0].status;
    Some(format!(
        "{} {} {}{}{}",
        severity.glyph(),
        status_label(status),
        count,
        plural("coil", count),
        marker_suffix
    ))
}

fn plural(noun: &str, count: usize) -> String {
    if count == 1 {
        format!(" {noun}")
    } else {
        format!(" {noun}s")
    }
}

/// `On<Pointer<Out>>`: hide the tooltip when the pointer leaves any pickable mesh,
/// matching the HTML `else tip.style.display='none'`.
fn on_out(mut out: On<Pointer<Out>>, mut tooltip: Query<&mut Node, With<Tooltip>>) {
    out.propagate(false);
    if let Ok(mut node) = tooltip.single_mut() {
        node.display = Display::None;
    }
}

/// Build the per-coil tooltip from the legacy analytic clearance and, when
/// available, the swept-solid banana↔umbilic pair rows. These are distinct
/// measurements, so the swept pair line is shown explicitly instead of folding it
/// into the older `cc`/as-built line.
fn coil_tooltip(
    coil: &CoilTag,
    clearance: &Clearance,
    bracket_w_mm: f64,
    pair_view: &CoilPairView,
) -> Option<String> {
    let analytic = analytic_coil_tooltip(coil, clearance, bracket_w_mm);
    let swept = swept_pair_tooltip_line(&coil.id, pair_view);
    match (analytic, swept) {
        (Some(analytic), Some(swept)) => Some(format!("{analytic}\n{swept}")),
        (Some(analytic), None) => Some(analytic),
        (None, Some(swept)) => Some(format!("Coil {}\n{swept}", coil.id)),
        (None, None) => None,
    }
}

fn analytic_coil_tooltip(
    coil: &CoilTag,
    clearance: &Clearance,
    bracket_w_mm: f64,
) -> Option<String> {
    clearance
        .0
        .as_ref()?
        .per
        .iter()
        .find(|(id, _)| *id == coil.id)
        .map(|(_, per)| {
            format!(
                "Coil {} · cc {:.0}mm (as-built {:.0}mm)",
                coil.id,
                per.cc,
                per.cc - bracket_w_mm
            )
        })
}

fn swept_pair_tooltip_line(coil_id: &str, pair_view: &CoilPairView) -> Option<String> {
    if !pair_view.both_families_loaded() {
        return None;
    }
    let rows = pair_view.contacts_of(coil_id);
    let mut failing_rows = rows
        .into_iter()
        .filter(|row| row.cross_type && row.severity != CoilPairSeverity::Clear);
    let Some(row) = failing_rows.next() else {
        return Some("swept banana↔umbilic: no hit for this coil".to_string());
    };
    let other_coil = row.other(coil_id)?;
    let extra_count = failing_rows.count();
    let extra = if extra_count == 0 {
        String::new()
    } else {
        format!(" (+{extra_count} more)")
    };
    Some(format!(
        "swept banana↔umbilic {}: {} {}{}",
        pair_severity_text(row.severity),
        other_coil,
        pair_gap_text(row),
        extra
    ))
}

fn pair_severity_text(severity: CoilPairSeverity) -> &'static str {
    match severity {
        CoilPairSeverity::Hit => "HIT",
        CoilPairSeverity::Near => "near",
        CoilPairSeverity::Clear => "clear",
    }
}

fn pair_gap_text(row: &CoilPairRow) -> String {
    if row.severity == CoilPairSeverity::Hit && row.overlapping {
        status_measure_text(TargetRowStatus::Hit {
            depth_mm: row.depth_mm,
            lower_bound: row.lower_bound,
        })
    } else {
        format!("{:.1} mm", row.gap_mm)
    }
}

/// Keep the tooltip's top-left a fixed offset below-right of the cursor each frame
/// (HTML `tip.style.left/top = clientX/Y + 12`). `cursor_position` is logical px,
/// top-left origin — the same frame `Node` `left`/`top` use.
fn follow_cursor(
    window: Query<&Window, With<PrimaryWindow>>,
    mut tooltip: Query<&mut Node, With<Tooltip>>,
) {
    let (Ok(window), Ok(mut node)) = (window.single(), tooltip.single_mut()) else {
        return;
    };
    if let Some(cursor) = window.cursor_position() {
        node.left = px(cursor.x + CURSOR_OFFSET_PX);
        node.top = px(cursor.y + CURSOR_OFFSET_PX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coil_pairs::build_coil_pair_view;
    use crate::state::CoilKind;
    use hbt_clearance_core::{
        Coil, CoilFamily, CoilSet, Contact, ContactRegion, Frame, HardwareSeverity,
        HardwareTargetContact, HardwareViolation, PairContact, Witness,
    };

    fn coil(id: &str, family: CoilFamily) -> Coil {
        let points = vec![[0.0, 0.0, 0.0], [0.1, 0.0, 0.0]];
        match family {
            CoilFamily::Banana => Coil::new(id.to_string(), points),
            CoilFamily::Umbilic => Coil {
                id: id.to_string(),
                frames: Some(vec![
                    Frame {
                        tangent: [1.0, 0.0, 0.0],
                        radial: [0.0, 1.0, 0.0],
                        tangential: [0.0, 0.0, 1.0],
                    };
                    points.len()
                ]),
                points,
                section: None,
            },
        }
    }

    fn pair(a: &str, b: &str, gap_mm: f32, overlapping: bool) -> PairContact {
        PairContact {
            a: a.to_string(),
            b: b.to_string(),
            contact: Contact {
                gap_mm,
                witness: None,
                overlapping,
            },
            regions: Vec::new(),
        }
    }

    /// An overlapping pair carrying a single region of the given penetration depth,
    /// so the swept-pair tooltip has a coil↔coil depth to render.
    fn overlapping_pair(a: &str, b: &str, depth_mm: f32) -> PairContact {
        PairContact {
            a: a.to_string(),
            b: b.to_string(),
            contact: Contact {
                gap_mm: 0.0,
                witness: None,
                overlapping: true,
            },
            regions: vec![ContactRegion {
                representative: [0.0, 0.0, 0.0],
                deepest_mm: Some(depth_mm),
            }],
        }
    }

    fn target_contact(
        target_key: &str,
        overlapping: bool,
        gap_mm: f32,
        depths: &[f32],
    ) -> HardwareTargetContact {
        HardwareTargetContact {
            target_key: target_key.to_string(),
            target_label: "Conducting shells".to_string(),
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
            regions: depths
                .iter()
                .map(|&deepest_mm| ContactRegion {
                    representative: [0.0, 0.0, 0.0],
                    deepest_mm: Some(deepest_mm),
                })
                .collect(),
            target_convex: true,
        }
    }

    #[test]
    fn coil_tooltip_reports_swept_cross_family_hit() {
        let coils = CoilSet::from_coils(vec![
            coil("json15:banana_007", CoilFamily::Banana),
            coil("json17:coil1", CoilFamily::Umbilic),
        ]);
        let pair_view = build_coil_pair_view(
            &coils,
            vec![pair("json15:banana_007", "json17:coil1", 0.0, true)],
        );
        let tooltip = coil_tooltip(
            &CoilTag {
                id: "json15:banana_007".to_string(),
                kind: CoilKind::Tube,
            },
            &Clearance(None),
            46.0,
            &pair_view,
        )
        .expect("swept pair row should produce a tooltip without analytic clearance");

        assert!(tooltip.contains("swept banana↔umbilic HIT: json17:coil1 ≤0.0 mm"));
    }

    /// Fails against the old tooltip: `pair_gap_text` printed the flat "≤0.0 mm" for
    /// every overlapping pair; it now renders the coil↔coil penetration depth, the
    /// same signed lower bound the inspector row shows.
    #[test]
    fn coil_tooltip_reports_swept_cross_family_penetration_depth() {
        let coils = CoilSet::from_coils(vec![
            coil("json15:banana_007", CoilFamily::Banana),
            coil("json17:coil1", CoilFamily::Umbilic),
        ]);
        let pair_view = build_coil_pair_view(
            &coils,
            vec![overlapping_pair("json15:banana_007", "json17:coil1", 4.2)],
        );
        let tooltip = coil_tooltip(
            &CoilTag {
                id: "json15:banana_007".to_string(),
                kind: CoilKind::Tube,
            },
            &Clearance(None),
            46.0,
            &pair_view,
        )
        .expect("swept pair row should produce a tooltip without analytic clearance");

        assert!(tooltip.contains("swept banana↔umbilic HIT: json17:coil1 ≤-4.2 mm"));
    }

    #[test]
    fn coil_tooltip_marks_cross_family_clear_for_hovered_coil() {
        let coils = CoilSet::from_coils(vec![
            coil("json15:banana_007", CoilFamily::Banana),
            coil("json17:coil1", CoilFamily::Umbilic),
        ]);
        let pair_view = build_coil_pair_view(
            &coils,
            vec![pair("json15:banana_007", "json17:coil1", 59.0, false)],
        );
        let tooltip = coil_tooltip(
            &CoilTag {
                id: "json15:banana_007".to_string(),
                kind: CoilKind::Tube,
            },
            &Clearance(None),
            46.0,
            &pair_view,
        )
        .expect("loaded cross-family rows should produce a swept status line");

        assert!(tooltip.contains("swept banana↔umbilic: no hit for this coil"));
    }

    #[test]
    fn hardware_tooltip_uses_report_status_text_and_marker_count() {
        let hardware = HardwareContacts(Some(vec![
            HardwareViolation {
                coil: "json3:coil1".to_string(),
                targets: vec![target_contact("shells", true, 0.0, &[])],
            },
            HardwareViolation {
                coil: "json4:coil2".to_string(),
                targets: vec![target_contact("shells", true, 0.0, &[6.5, 1.0])],
            },
        ]));
        let coils = Coils(CoilSet::from_coils(vec![
            coil("json3:coil1", CoilFamily::Umbilic),
            coil("json4:coil2", CoilFamily::Umbilic),
        ]));

        let line = hardware_clearance_line(&hardware, &coils, "shells")
            .expect("visible shell hits should produce tooltip text");

        assert_eq!(
            line,
            "✕ HIT 2 coils · 3 markers: json4:coil2 -6.5 mm, json3:coil1 ≤0.0 mm"
        );
    }
}
