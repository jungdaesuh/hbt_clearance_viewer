//! Hover picking → part / per-coil tooltip (replaces the HTML `THREE.Raycaster`
//! `hover`). Adds `MeshPickingPlugin`, owns one cursor-tracking `bevy_ui` tooltip,
//! and reads the hovered entity's `PartLabel` / `CoilTag` (+ per-coil `cc` and the
//! as-built figure) through two global observers so it covers the machine parts
//! and the coil meshes alike — both of which the scene/coils plugins spawn only
//! after startup.

use bevy::picking::mesh_picking::MeshPickingPlugin;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use hbt_clearance_core::HardwareSeverity;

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
    clearance: Res<Clearance>,
    params: Res<AppParams>,
    hardware: Res<HardwareContacts>,
    coils: Res<Coils>,
    mut tooltip: Query<(&mut Text, &mut Node), With<Tooltip>>,
) {
    over.propagate(false);
    let Ok((label, coil, group, surface)) = hovered.get(over.entity) else {
        return;
    };
    let text = match (coil, surface, label) {
        (Some(coil), _, _) => coil_tooltip(coil, &clearance, params.0.bracket_w_mm),
        (None, Some(surface), _) => Some(surface_tooltip(surface)),
        (None, None, Some(label)) => Some(part_tooltip(label, group, &hardware, &coils)),
        (None, None, None) => None,
    };
    let (Some(text), Ok((mut tip_text, mut tip_node))) = (text, tooltip.single_mut()) else {
        return;
    };
    tip_text.0 = text;
    tip_node.display = Display::Flex;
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

/// Clearance summary line for one static-hardware target: its worst severity and the
/// visible coils contacting it, each with its gap (`hit` for an overlap, `N.N mm`
/// otherwise). `None` when no report exists yet or no visible coil contacts the
/// target. Only coils in the current `Coils` set count, so a hidden design never
/// shows a stale contact (mirrors `scene::target_severity`).
fn hardware_clearance_line(
    hardware: &HardwareContacts,
    coils: &Coils,
    target_key: &str,
) -> Option<String> {
    let violations = hardware.0.as_ref()?;
    let mut worst = HardwareSeverity::Clear;
    let mut offenders: Vec<String> = Vec::new();
    for violation in violations
        .iter()
        .filter(|violation| coils.0.iter().any(|coil| coil.id == violation.coil))
    {
        for target in violation
            .targets
            .iter()
            .filter(|target| target.target_key == target_key)
        {
            if target.contact.overlapping {
                worst = HardwareSeverity::Hit;
                offenders.push(format!("{} hit", violation.coil));
            } else {
                if worst == HardwareSeverity::Clear {
                    worst = HardwareSeverity::Near;
                }
                offenders.push(format!(
                    "{} {:.1} mm",
                    violation.coil, target.contact.gap_mm
                ));
            }
        }
    }
    if offenders.is_empty() {
        return None;
    }
    let label = match worst {
        HardwareSeverity::Hit => "HIT",
        HardwareSeverity::Near => "near",
        HardwareSeverity::Clear => "clear",
    };
    Some(format!("{label}: {}", offenders.join(", ")))
}

/// `On<Pointer<Out>>`: hide the tooltip when the pointer leaves any pickable mesh,
/// matching the HTML `else tip.style.display='none'`.
fn on_out(mut out: On<Pointer<Out>>, mut tooltip: Query<&mut Node, With<Tooltip>>) {
    out.propagate(false);
    if let Ok(mut node) = tooltip.single_mut() {
        node.display = Display::None;
    }
}

/// Build the per-coil tooltip line `Coil {id} · cc {cc}mm (as-built {cc-w}mm)`
/// from the analytic report and the as-built bracket width. `None` when no report
/// exists yet (the bundled boot scene) or the id has no entry in it (geometry
/// without a clearance row should show nothing).
fn coil_tooltip(coil: &CoilTag, clearance: &Clearance, bracket_w_mm: f64) -> Option<String> {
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
