//! `bevy_ui` chrome: title, legend/controls, cutaway panel, HUD, tool buttons.
//!
//! A hand-rolled dark-glass widget kit (panel, section header, segmented control,
//! checkbox, slider, button) drives every control the original HTML viewer exposed,
//! ported 1:1: the Filament/As-built + ±pair/Clearance segmented controls
//! ([`ViewMode`]/[`ColorMode`]), a per-[`Group`] visibility checkbox, the vessel-α
//! slider (mutating the Vessel group's [`ClipMaterial`] alpha), the cutaway
//! mode + position controls ([`CutawayState`]), the Spin/Reset camera buttons
//! (driving the public [`crate::camera::Orbit`] resource), the load-design button
//! (writing [`OpenDesignDialogRequest`]), and a live HUD bound to [`Clearance`]
//! + [`Interference`] with red/amber/green status dots matching the HTML thresholds.
//!
//! UI renders on the existing `Camera3d` (Bevy 0.18 `UiRenderPlugin` targets the
//! primary camera; no separate UI camera is spawned). Clicks/drags arrive as
//! `Pointer` observer events (`UiPickingPlugin` ships in `DefaultPlugins`).

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::ui::RelativeCursorPosition;

use crate::camera::Orbit;
use crate::csv_load::OpenDesignDialogRequest;
use crate::materials::ClipMaterial;
use crate::state::{
    design_violation_summary, AppParams, CadDeviation, CadOverlayInfo, Clearance, Coils,
    CoilsChanged, ColorMode, CutawayMode, CutawayState, DesignLoadSeverity, DesignLoadStatus,
    DesignViolationSummary, Group, GroupTag, HardwareContacts, Interference, LoadedDesignEntityTag,
    LoadedDesignId, LoadedDesignInfo, LoadedJsonDesign, LoadedJsonDesigns, MachineMeshes,
    ReportComputeStatus, ViewMode,
};
use hbt_clearance_core::{HardwareSeverity, HardwareTargetContact};

/// Installs the UI: one startup spawn of the whole tree, plus the per-frame
/// systems that reflect resource state back into the widgets (segmented
/// highlights, group visibility, vessel α, cutaway slider visibility, HUD text).
pub struct UiPlugin;

impl Plugin for UiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VesselAlpha>()
            .init_resource::<ViolationFilter>()
            .add_systems(Startup, spawn_ui)
            .add_systems(
                Update,
                (
                    sync_segmented_highlights,
                    sync_group_visibility,
                    sync_vessel_alpha,
                    sync_cutaway_slider_visibility,
                    sync_slider_fills,
                    update_hud,
                    hide_loading_overlay,
                    update_warning_banner,
                    update_design_load_target,
                    sync_violation_filter_toggle,
                    sync_loaded_design_list,
                ),
            );
    }
}

// --- Palette + metrics (SSOT, ported from the HTML `:root` custom properties) ---

const PANEL_BG: Color = Color::srgba(18.0 / 255.0, 22.0 / 255.0, 30.0 / 255.0, 0.88);
const LINE: Color = Color::srgb(
    0x2a as f32 / 255.0,
    0x31 as f32 / 255.0,
    0x42 as f32 / 255.0,
);
const TXT: Color = Color::srgb(
    0xdb as f32 / 255.0,
    0xe2 as f32 / 255.0,
    0xef as f32 / 255.0,
);
const DIM: Color = Color::srgb(
    0x8c as f32 / 255.0,
    0x97 as f32 / 255.0,
    0xad as f32 / 255.0,
);
const ACCENT: Color = Color::srgb(
    0x2d as f32 / 255.0,
    0x6c as f32 / 255.0,
    0xff as f32 / 255.0,
);
/// Inactive segmented / control fill (`#1b2333`).
const CONTROL_BG: Color = Color::srgb(
    0x1b as f32 / 255.0,
    0x23 as f32 / 255.0,
    0x33 as f32 / 255.0,
);
/// Tool-button hover fill (`#243049`).
const CONTROL_HOVER: Color = Color::srgb(
    0x24 as f32 / 255.0,
    0x30 as f32 / 255.0,
    0x49 as f32 / 255.0,
);
/// Status colours (`--ok` / `--warn` / `--bad`).
const OK: Color = Color::srgb(
    0x33 as f32 / 255.0,
    0xd1 as f32 / 255.0,
    0x7a as f32 / 255.0,
);
const WARN: Color = Color::srgb(
    0xe8 as f32 / 255.0,
    0xb1 as f32 / 255.0,
    0x3a as f32 / 255.0,
);
const BAD: Color = Color::srgb(
    0xef as f32 / 255.0,
    0x5b as f32 / 255.0,
    0x5b as f32 / 255.0,
);
/// Slider track + filled-portion colours (track `#1b2333`, fill `#5b9dff`).
const SLIDER_FILL: Color = Color::srgb(
    0x5b as f32 / 255.0,
    0x9d as f32 / 255.0,
    0xff as f32 / 255.0,
);

const PANEL_WIDTH: f32 = 236.0;
const BODY_FONT: f32 = 12.0;
const SMALL_FONT: f32 = 11.0;

// --- Action / marker components ---------------------------------------------

/// The control's effect when clicked. One enum keeps every click handler routed
/// through a single observer (SSOT) instead of one observer kind per button.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
enum Action {
    SetView(ViewMode),
    SetColor(ColorMode),
    SetCutaway(CutawayMode),
    ToggleGroup(Group),
    ToggleSpin,
    ResetCamera,
    LoadDesign,
    ToggleLoadedDesign(LoadedDesignId),
    ToggleViolationFilter,
    FocusDesignViolation(LoadedDesignId),
}

/// A draggable slider track; the action says which resource the `[0,1]` value drives.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
enum SliderKind {
    /// Vessel-group `ClipMaterial` base-colour alpha.
    VesselAlpha,
    /// `CutawayState.position`.
    CutawayPosition,
}

/// Marks the inner "fill" node of a slider so its width can track the value.
#[derive(Component, Debug, Clone, Copy)]
struct SliderFill(SliderKind);

/// Tags a segmented button so the highlight sync can compare it to live state.
#[derive(Component, Debug, Clone, Copy)]
struct SegmentOf(Action);

/// Tags a checkbox's glyph `Text` so its visibility tracks the group's state.
#[derive(Component, Debug, Clone, Copy)]
struct CheckGlyph(Group);

/// Marks the whole cutaway position-slider row so it can be hidden when `Off`.
#[derive(Component, Debug, Clone, Copy)]
struct CutawaySliderRow;

/// The single live HUD `Text`; rewritten each frame from the reports.
#[derive(Component, Debug, Clone, Copy)]
struct HudText;

/// One HUD status dot, tagged with which clearance figure it reflects.
#[derive(Component, Debug, Clone, Copy)]
enum StatusDot {
    CoilCoil,
    Wall,
    Shell,
}

/// The full-window "Building viewer…" overlay (HTML `#load`); hidden once the
/// machine meshes finish loading.
#[derive(Component, Debug, Clone, Copy)]
struct LoadingOverlay;

/// The top-centre warning banner `Text` (HTML `#banner`); shown by `update_warning_banner`.
#[derive(Component, Debug, Clone, Copy)]
struct WarningBanner;

/// Marks the visible design-file drop/load target in the tools panel.
#[derive(Component, Debug, Clone, Copy)]
struct DesignLoadTargetText;

/// Container whose children are rebuilt from [`LoadedJsonDesigns`].
#[derive(Component, Debug, Clone, Copy)]
struct LoadedDesignList;

/// Tools-panel filter for the loaded-design list; scene geometry remains visible
/// according to each design's own checkbox.
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ViolationFilter {
    show_violations_only: bool,
}

#[derive(Component, Debug, Clone, Copy)]
struct ViolationOnlyGlyph;

// --- Spawn -------------------------------------------------------------------

/// Build the whole UI tree once at startup. Each panel is an absolutely-positioned
/// dark-glass `Node`; interactive leaves are spawned as standalone entities so they
/// can carry their own `Action`/observer, then parented in.
fn spawn_ui(mut commands: Commands, cad_info: Res<CadOverlayInfo>) {
    spawn_title(&mut commands);
    spawn_legend(&mut commands);
    spawn_cutaway_panel(&mut commands);
    spawn_hud(&mut commands);
    spawn_tools(&mut commands);
    spawn_warning_banner(&mut commands);
    spawn_loading_overlay(&mut commands, &cad_info);
}

/// Top-centre title block (two text lines), non-interactive.
fn spawn_title(commands: &mut Commands) {
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                top: px(12.0),
                left: percent(50.0),
                margin: UiRect::left(px(-180.0)),
                width: px(360.0),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                row_gap: px(2.0),
                ..default()
            },
            Pickable::IGNORE,
        ))
        .with_children(|p| {
            p.spawn((
                Text::new("HBT-EP - Banana Coil Clearance Viewer"),
                TextFont {
                    font_size: 15.0,
                    ..default()
                },
                TextColor(TXT),
            ));
            p.spawn((
                Text::new("filament <-> as-built · clearance heatmap · cutaway · load design"),
                TextFont {
                    font_size: SMALL_FONT,
                    ..default()
                },
                TextColor(DIM),
            ));
        });
}

/// Top-left legend: View + Color segmented controls, the per-group checkboxes
/// (split into machine + reference sub-sections, mirroring the HTML), and the
/// vessel-α slider.
fn spawn_legend(commands: &mut Commands) {
    let panel = commands
        .spawn(panel_node(Node {
            top: px(12.0),
            left: px(12.0),
            width: px(PANEL_WIDTH),
            max_height: percent(94.0),
            overflow: Overflow::scroll_y(),
            ..default()
        }))
        .id();

    add_section_header(commands, panel, "Coils");
    add_caption(commands, panel, "View");
    add_segmented(
        commands,
        panel,
        &[
            ("Filament", Action::SetView(ViewMode::Filament)),
            ("As-built", Action::SetView(ViewMode::AsBuilt)),
        ],
    );
    add_caption(commands, panel, "Color");
    add_segmented(
        commands,
        panel,
        &[
            ("± pair", Action::SetColor(ColorMode::Pair)),
            ("Clearance", Action::SetColor(ColorMode::Clearance)),
        ],
    );

    add_section_header(commands, panel, "Tokamak structure");
    // Machine groups first (HTML order), then the reference groups under a caption.
    for group in [
        Group::Vessel,
        Group::Shells,
        Group::Sensors,
        Group::Solenoid,
        Group::Remc,
    ] {
        add_checkbox(commands, panel, group);
    }
    add_caption(commands, panel, "Reference");
    for group in [Group::FramePieces, Group::Sample, Group::Banana] {
        add_checkbox(commands, panel, group);
    }
    add_caption(commands, panel, "CAD overlay");
    add_checkbox(commands, panel, Group::CadCoil);

    add_slider(
        commands,
        panel,
        "Vessel α",
        SliderKind::VesselAlpha,
        VESSEL_ALPHA_DEFAULT,
        false,
    );
}

/// Bottom-left cutaway panel: the Off/Toroidal/Equatorial segmented control plus a
/// position slider (the slider row is shown only when the mode is not `Off`).
fn spawn_cutaway_panel(commands: &mut Commands) {
    let panel = commands
        .spawn(panel_node(Node {
            bottom: px(12.0),
            left: px(12.0),
            width: px(PANEL_WIDTH),
            ..default()
        }))
        .id();

    add_section_header(commands, panel, "Cutaway");
    add_segmented(
        commands,
        panel,
        &[
            ("Off", Action::SetCutaway(CutawayMode::Off)),
            ("Toroidal", Action::SetCutaway(CutawayMode::Toroidal)),
            ("Equatorial", Action::SetCutaway(CutawayMode::Equatorial)),
        ],
    );
    // Hidden initially (default mode is Off); `sync_cutaway_slider_visibility` shows it.
    add_slider(
        commands,
        panel,
        "Position",
        SliderKind::CutawayPosition,
        0.5,
        true,
    );
}

/// Bottom-right HUD: the section header plus the live multi-line clearance text
/// with three leading status dots and the static methodology note.
fn spawn_hud(commands: &mut Commands) {
    let panel = commands
        .spawn(panel_node(Node {
            bottom: px(12.0),
            right: px(12.0),
            width: px(250.0),
            ..default()
        }))
        .id();

    add_section_header(commands, panel, "Clearance");

    // A row of three stacked dots aligned with the first three HUD lines, beside the
    // live text. The dots live in their own column so they line up with the rows.
    let body = commands
        .spawn(Node {
            flex_direction: FlexDirection::Row,
            column_gap: px(6.0),
            ..default()
        })
        .insert(ChildOf(panel))
        .id();

    commands
        .spawn(Node {
            flex_direction: FlexDirection::Column,
            row_gap: px(4.0),
            margin: UiRect::top(px(3.0)),
            ..default()
        })
        .insert(ChildOf(body))
        .with_children(|p| {
            for dot in [StatusDot::CoilCoil, StatusDot::Wall, StatusDot::Shell] {
                p.spawn((
                    Node {
                        width: px(8.0),
                        height: px(8.0),
                        border_radius: BorderRadius::all(percent(50.0)),
                        ..default()
                    },
                    BackgroundColor(DIM),
                    dot,
                ));
            }
        });

    commands
        .spawn((
            Text::new(hud_placeholder()),
            TextFont {
                font_size: BODY_FONT,
                ..default()
            },
            TextColor(TXT),
            // The "Loaded design" block prints the source filename, an
            // unbreakable token that must wrap mid-word inside the panel.
            TextLayout {
                linebreak: LineBreak::AnyCharacter,
                ..default()
            },
            HudText,
        ))
        .insert(ChildOf(body));

    commands
        .spawn((
            Text::new(
                "As-built subtracts the full bracket width = worst case. Wall/shell are analytic \
                 (toroidal); shell is a circular-plasma proxy. Limits: coil-coil 50 mm, \
                 coil-plasma 15 mm.",
            ),
            TextFont {
                font_size: 10.5,
                ..default()
            },
            TextColor(DIM),
            Node {
                margin: UiRect::top(px(6.0)),
                max_width: px(226.0),
                ..default()
            },
        ))
        .insert(ChildOf(panel));
}

/// Top-right tools: design load/drop target plus camera buttons.
fn spawn_tools(commands: &mut Commands) {
    let panel = commands
        .spawn(panel_node(Node {
            position_type: PositionType::Absolute,
            top: px(12.0),
            right: px(12.0),
            width: px(PANEL_WIDTH),
            row_gap: px(7.0),
            ..default()
        }))
        .id();

    add_design_load_target(commands, panel);
    add_violation_filter_toggle(commands, panel);
    add_loaded_design_list(commands, panel);

    let bar = commands
        .spawn(Node {
            flex_direction: FlexDirection::Row,
            column_gap: px(6.0),
            width: percent(100.0),
            ..default()
        })
        .insert(ChildOf(panel))
        .id();

    add_tool_button(commands, bar, "Load design", Action::LoadDesign);
    add_tool_button(commands, bar, "Spin", Action::ToggleSpin);
    add_tool_button(commands, bar, "Reset", Action::ResetCamera);
}

/// The clear/background colour (`--bg` = `#0b0e14`), used to make the loading
/// overlay fully occlude the 3D view until the machine has loaded.
const CLEAR_BG: Color = Color::srgb(
    0x0b as f32 / 255.0,
    0x0e as f32 / 255.0,
    0x14 as f32 / 255.0,
);
/// Warning-banner panel fill + border (HTML `rgba(40,30,10,.6)` / `#5a4a1a`).
const BANNER_BG: Color = Color::srgba(40.0 / 255.0, 30.0 / 255.0, 10.0 / 255.0, 0.6);
const BANNER_BORDER: Color = Color::srgb(
    0x5a as f32 / 255.0,
    0x4a as f32 / 255.0,
    0x1a as f32 / 255.0,
);

/// Full-window loading overlay (HTML `#load`): a centred "Building viewer…" label
/// over the clear colour, on top of everything (high z), ignoring picks. Visible at
/// startup; `hide_loading_overlay` collapses it once the machine meshes are ready.
fn spawn_loading_overlay(commands: &mut Commands, cad_info: &CadOverlayInfo) {
    commands.spawn((
        Node {
            position_type: PositionType::Absolute,
            top: px(0.0),
            left: px(0.0),
            right: px(0.0),
            bottom: px(0.0),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..default()
        },
        BackgroundColor(CLEAR_BG),
        GlobalZIndex(40),
        Pickable::IGNORE,
        LoadingOverlay,
        children![(
            Text::new(format!(
                "Building viewer...\nCAD STEP {} | {} triangles",
                cad_info.step_exported_at_utc, cad_info.mesh_triangles_total
            )),
            TextFont {
                font_size: 16.0,
                ..default()
            },
            TextColor(TXT),
        )],
    ));
}

/// Top-centre warning banner (HTML `#banner`): hidden by default, shown by
/// `update_warning_banner`. Amber text on a dark-amber panel; non-interactive.
fn spawn_warning_banner(commands: &mut Commands) {
    commands.spawn((
        Text::new(""),
        TextFont {
            font_size: SMALL_FONT,
            ..default()
        },
        TextColor(WARN),
        // Load-error messages quote the dropped file's name, an unbreakable
        // token that must wrap mid-word to respect `max_width`.
        TextLayout {
            linebreak: LineBreak::AnyCharacter,
            ..default()
        },
        Node {
            position_type: PositionType::Absolute,
            top: px(46.0),
            left: percent(50.0),
            margin: UiRect::left(px(-150.0)),
            max_width: px(300.0),
            padding: UiRect::axes(px(9.0), px(3.0)),
            border: UiRect::all(px(1.0)),
            border_radius: BorderRadius::all(px(6.0)),
            display: Display::None,
            ..default()
        },
        BackgroundColor(BANNER_BG),
        BorderColor::all(BANNER_BORDER),
        Pickable::IGNORE,
        WarningBanner,
    ));
}

// --- Reusable widget helpers (DRY) ------------------------------------------

/// Initial vessel-α (HTML slider `value="16"` of 100 → 0.16, matching the Vessel
/// material's starting alpha).
const VESSEL_ALPHA_DEFAULT: f32 = 0.16;

/// A dark-glass panel: the shared visual chrome, with the caller's positioning /
/// sizing merged into a vertical-flex container.
fn panel_node(layout: Node) -> impl Bundle {
    (
        Node {
            position_type: PositionType::Absolute,
            padding: UiRect::axes(px(11.0), px(9.0)),
            flex_direction: FlexDirection::Column,
            border: UiRect::all(px(1.0)),
            border_radius: BorderRadius::all(px(10.0)),
            ..layout
        },
        BackgroundColor(PANEL_BG),
        BorderColor::all(LINE),
    )
}

/// Uppercase dim section header (HTML `h2`).
fn add_section_header(commands: &mut Commands, parent: Entity, label: &str) {
    commands
        .spawn((
            Text::new(label.to_uppercase()),
            TextFont {
                font_size: 10.0,
                ..default()
            },
            TextColor(DIM),
            Node {
                margin: UiRect::new(px(0.0), px(0.0), px(6.0), px(6.0)),
                ..default()
            },
        ))
        .insert(ChildOf(parent));
}

/// Small dim caption above a sub-control (HTML `.sub`).
fn add_caption(commands: &mut Commands, parent: Entity, label: &str) {
    commands
        .spawn((
            Text::new(label.to_uppercase()),
            TextFont {
                font_size: 10.0,
                ..default()
            },
            TextColor(DIM),
            Node {
                margin: UiRect::new(px(0.0), px(0.0), px(7.0), px(2.0)),
                ..default()
            },
        ))
        .insert(ChildOf(parent));
}

/// A segmented control: a row of equal-width buttons, the active one highlighted by
/// `sync_segmented_highlights`. Each button carries its `Action` + a `SegmentOf`
/// tag and a click observer routing through `apply_action`.
fn add_segmented(commands: &mut Commands, parent: Entity, options: &[(&str, Action)]) {
    let row = commands
        .spawn(Node {
            flex_direction: FlexDirection::Row,
            column_gap: px(4.0),
            margin: UiRect::vertical(px(4.0)),
            width: percent(100.0),
            ..default()
        })
        .insert(ChildOf(parent))
        .id();

    for &(label, action) in options {
        commands
            .spawn((
                Button,
                Node {
                    flex_grow: 1.0,
                    flex_basis: px(0.0),
                    padding: UiRect::axes(px(4.0), px(5.0)),
                    border: UiRect::all(px(1.0)),
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    border_radius: BorderRadius::all(px(6.0)),
                    ..default()
                },
                BackgroundColor(CONTROL_BG),
                BorderColor::all(LINE),
                SegmentOf(action),
                children![(
                    Text::new(label),
                    TextFont {
                        font_size: 11.5,
                        ..default()
                    },
                    TextColor(TXT),
                )],
            ))
            .insert(ChildOf(row))
            .observe(on_action_click(action));
    }
}

/// A checkbox row: a small square box whose check glyph shows when the group is
/// visible, plus the group label. Clicking toggles the group's visibility.
fn add_checkbox(commands: &mut Commands, parent: Entity, group: Group) {
    let checked = group.default_visible();
    commands
        .spawn((
            Button,
            Node {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(8.0),
                padding: UiRect::all(px(3.0)),
                border_radius: BorderRadius::all(px(6.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
        ))
        .insert(ChildOf(parent))
        .observe(on_action_click(Action::ToggleGroup(group)))
        .with_children(|p| {
            // The box: a bordered 13px square holding the check glyph.
            p.spawn((
                Node {
                    width: px(13.0),
                    height: px(13.0),
                    border: UiRect::all(px(1.0)),
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    border_radius: BorderRadius::all(px(3.0)),
                    ..default()
                },
                BorderColor::all(LINE),
                BackgroundColor(CONTROL_BG),
            ))
            .with_children(|b| {
                b.spawn((
                    Text::new("x"),
                    TextFont {
                        font_size: 10.0,
                        ..default()
                    },
                    TextColor(ACCENT),
                    Node {
                        display: glyph_display(checked),
                        ..default()
                    },
                    CheckGlyph(group),
                ));
            });
            p.spawn((
                Text::new(group.label()),
                TextFont {
                    font_size: BODY_FONT,
                    ..default()
                },
                TextColor(TXT),
            ));
        });
}

/// A labelled horizontal slider: a fixed-height track containing a "fill" node whose
/// width tracks the value, draggable anywhere along the track. `hidden` starts the
/// whole row collapsed (used by the cutaway position slider until a mode is picked).
fn add_slider(
    commands: &mut Commands,
    parent: Entity,
    label: &str,
    kind: SliderKind,
    initial: f32,
    hidden: bool,
) {
    let mut row = commands.spawn((
        Node {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            column_gap: px(7.0),
            margin: UiRect::top(px(6.0)),
            display: if hidden { Display::None } else { Display::Flex },
            ..default()
        },
        Pickable::IGNORE,
    ));
    if matches!(kind, SliderKind::CutawayPosition) {
        row.insert(CutawaySliderRow);
    }
    let row = row.id();
    commands.entity(row).insert(ChildOf(parent));

    commands
        .spawn((
            Text::new(label),
            TextFont {
                font_size: 11.5,
                ..default()
            },
            TextColor(DIM),
        ))
        .insert(ChildOf(row));

    let track = commands
        .spawn((
            Node {
                flex_grow: 1.0,
                height: px(6.0),
                border_radius: BorderRadius::all(px(3.0)),
                ..default()
            },
            BackgroundColor(CONTROL_BG),
            kind,
            RelativeCursorPosition::default(),
        ))
        .insert(ChildOf(row))
        .observe(on_slider_press)
        .observe(on_slider_drag)
        .id();

    commands
        .spawn((
            Node {
                width: percent(initial * 100.0),
                height: percent(100.0),
                border_radius: BorderRadius::all(px(3.0)),
                ..default()
            },
            BackgroundColor(SLIDER_FILL),
            SliderFill(kind),
            Pickable::IGNORE,
        ))
        .insert(ChildOf(track));
}

/// A tool button (HTML `#tools button`), routed through `apply_action`.
fn add_tool_button(commands: &mut Commands, parent: Entity, label: &str, action: Action) {
    commands
        .spawn((
            Button,
            Node {
                padding: UiRect::axes(px(9.0), px(6.0)),
                border: UiRect::all(px(1.0)),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                border_radius: BorderRadius::all(px(7.0)),
                ..default()
            },
            BackgroundColor(CONTROL_BG),
            BorderColor::all(LINE),
            children![(
                Text::new(label),
                TextFont {
                    font_size: BODY_FONT,
                    ..default()
                },
                TextColor(TXT),
            )],
            HoverFill,
        ))
        .insert(ChildOf(parent))
        .observe(on_action_click(action))
        .observe(on_hover_enter)
        .observe(on_hover_leave);
}

fn add_design_load_target(commands: &mut Commands, parent: Entity) {
    commands
        .spawn((
            Node {
                width: percent(100.0),
                padding: UiRect::axes(px(8.0), px(7.0)),
                border: UiRect::all(px(1.0)),
                border_radius: BorderRadius::all(px(7.0)),
                flex_direction: FlexDirection::Column,
                row_gap: px(3.0),
                ..default()
            },
            BackgroundColor(Color::srgba(
                0x0b as f32 / 255.0,
                0x0e as f32 / 255.0,
                0x14 as f32 / 255.0,
                0.68,
            )),
            BorderColor::all(LINE),
            Pickable::IGNORE,
        ))
        .insert(ChildOf(parent))
        .with_children(|p| {
            p.spawn((
                Text::new(default_design_load_target_text()),
                TextFont {
                    font_size: 11.5,
                    ..default()
                },
                TextColor(TXT),
                // Filenames are single unbreakable tokens; without this they
                // would set the min-content width past the panel edge.
                TextLayout {
                    linebreak: LineBreak::AnyCharacter,
                    ..default()
                },
                DesignLoadTargetText,
            ));
            p.spawn((
                Text::new("Raw BoozerSurface JSON\nuses .viewer.json sidecar"),
                TextFont {
                    font_size: 10.0,
                    ..default()
                },
                TextColor(DIM),
            ));
        });
}

fn add_violation_filter_toggle(commands: &mut Commands, parent: Entity) {
    commands
        .spawn((
            Button,
            Node {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(8.0),
                padding: UiRect::all(px(3.0)),
                border_radius: BorderRadius::all(px(6.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
        ))
        .insert(ChildOf(parent))
        .observe(on_action_click(Action::ToggleViolationFilter))
        .with_children(|p| {
            p.spawn((
                Node {
                    width: px(13.0),
                    height: px(13.0),
                    border: UiRect::all(px(1.0)),
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    border_radius: BorderRadius::all(px(3.0)),
                    ..default()
                },
                BorderColor::all(LINE),
                BackgroundColor(CONTROL_BG),
            ))
            .with_children(|b| {
                b.spawn((
                    Text::new("x"),
                    TextFont {
                        font_size: 10.0,
                        ..default()
                    },
                    TextColor(ACCENT),
                    Node {
                        display: Display::None,
                        ..default()
                    },
                    ViolationOnlyGlyph,
                ));
            });
            p.spawn((
                Text::new("Show violations only"),
                TextFont {
                    font_size: BODY_FONT,
                    ..default()
                },
                TextColor(TXT),
            ));
        });
}

fn add_loaded_design_list(commands: &mut Commands, parent: Entity) {
    add_caption(commands, parent, "Hardware violations");
    commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: px(3.0),
                margin: UiRect::bottom(px(5.0)),
                ..default()
            },
            LoadedDesignList,
        ))
        .insert(ChildOf(parent));
}

/// `Display::Flex` when the check glyph should be shown, `Display::None` otherwise.
fn glyph_display(checked: bool) -> Display {
    if checked {
        Display::Flex
    } else {
        Display::None
    }
}

// --- Observers ---------------------------------------------------------------

/// Marks a button that brightens its background on hover (tool buttons).
#[derive(Component, Debug, Clone, Copy)]
struct HoverFill;

type MachineVisibilityQuery<'w, 's> = Query<'w, 's, (&'static GroupTag, &'static mut Visibility)>;
type LoadedDesignVisibilityQuery<'w, 's> =
    Query<'w, 's, (&'static LoadedDesignEntityTag, &'static mut Visibility)>;
type VisibilityQueries<'w, 's> = ParamSet<
    'w,
    's,
    (
        MachineVisibilityQuery<'w, 's>,
        LoadedDesignVisibilityQuery<'w, 's>,
    ),
>;

/// The resources + query a click handler may write. Bundled into one `SystemParam`
/// so the observer closure stays within the argument budget and `apply_action`
/// takes a single context. The two visibility queries share `Visibility`, so that
/// pair stays in a `ParamSet`; the resource writes are otherwise distinct.
#[derive(bevy::ecs::system::SystemParam)]
struct ClickCtx<'w, 's> {
    view: ResMut<'w, ViewMode>,
    color: ResMut<'w, ColorMode>,
    cutaway: ResMut<'w, CutawayState>,
    orbit: ResMut<'w, Orbit>,
    app_params: ResMut<'w, AppParams>,
    coils: ResMut<'w, Coils>,
    loaded_jsons: ResMut<'w, LoadedJsonDesigns>,
    violation_filter: ResMut<'w, ViolationFilter>,
    hardware: Res<'w, HardwareContacts>,
    design_load: MessageWriter<'w, OpenDesignDialogRequest>,
    coils_changed: MessageWriter<'w, CoilsChanged>,
    visibility: VisibilityQueries<'w, 's>,
}

/// Build a click observer that applies `action`. A factory keeps every clickable
/// widget routed through the one `apply_action` path (SSOT) while still carrying the
/// per-widget action by value.
fn on_action_click(action: Action) -> impl Fn(On<Pointer<Click>>, ClickCtx) {
    move |mut ev, mut ctx| {
        ev.propagate(false);
        apply_action(action, &mut ctx);
    }
}

/// Apply a control `Action` to the world. Centralises every click effect so the
/// per-button observers stay one-liners and the resource writes live in one place.
fn apply_action(action: Action, ctx: &mut ClickCtx) {
    match action {
        Action::SetView(v) => *ctx.view = v,
        Action::SetColor(c) => *ctx.color = c,
        Action::SetCutaway(mode) => ctx.cutaway.mode = mode,
        Action::ToggleGroup(group) => {
            for (tag, mut vis) in ctx.visibility.p0().iter_mut() {
                if tag.0 == group {
                    *vis = match *vis {
                        Visibility::Hidden => Visibility::Inherited,
                        _ => Visibility::Hidden,
                    };
                }
            }
        }
        Action::ToggleSpin => ctx.orbit.spin = !ctx.orbit.spin,
        // Reset to the fitted default framing — `Orbit::default()` is exactly the
        // state the camera plugin's `R` handler restores (same az/el, radius derived
        // from the fitted bounding sphere, target at origin, spin off).
        Action::ResetCamera => *ctx.orbit = Orbit::default(),
        Action::LoadDesign => {
            ctx.design_load.write(OpenDesignDialogRequest);
        }
        Action::ToggleViolationFilter => {
            ctx.violation_filter.show_violations_only = !ctx.violation_filter.show_violations_only;
        }
        Action::FocusDesignViolation(id) => {
            if let Some(target) = focus_point_for_design(&ctx.hardware, id) {
                ctx.orbit.target = target;
                ctx.orbit.radius = (ctx.orbit.fit_radius * 0.65)
                    .clamp(ctx.orbit.fit_radius * 0.15, ctx.orbit.fit_radius * 6.0);
                ctx.orbit.spin = false;
            }
        }
        Action::ToggleLoadedDesign(id) => {
            let Some(visible) = ctx.loaded_jsons.toggle_visible(id) else {
                return;
            };
            for (tag, mut visibility) in ctx.visibility.p1().iter_mut() {
                if tag.design_id == id {
                    *visibility = if visible {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    };
                }
            }
            ctx.app_params.0 = ctx.loaded_jsons.active_params();
            ctx.coils.0 = ctx.loaded_jsons.visible_coils();
            ctx.coils_changed.write(CoilsChanged);
        }
    }
}

fn focus_point_for_design(hardware: &HardwareContacts, design_id: LoadedDesignId) -> Option<Vec3> {
    let target = worst_target_for_design(hardware, design_id)?;
    let marker = target.marker?;
    let center = [
        (marker.on_a[0] + marker.on_b[0]) * 0.5,
        (marker.on_a[1] + marker.on_b[1]) * 0.5,
        (marker.on_a[2] + marker.on_b[2]) * 0.5,
    ];
    Some(zup_to_render(center))
}

fn worst_target_for_design(
    hardware: &HardwareContacts,
    design_id: LoadedDesignId,
) -> Option<&HardwareTargetContact> {
    hardware
        .0
        .as_ref()?
        .iter()
        .filter(|contact| crate::state::design_id_of_scene_coil(&contact.coil) == Some(design_id))
        .flat_map(|contact| contact.targets.iter())
        .max_by(|a, b| {
            severity_rank(a.severity())
                .cmp(&severity_rank(b.severity()))
                .then_with(|| b.contact.gap_mm.total_cmp(&a.contact.gap_mm))
        })
}

fn severity_rank(severity: HardwareSeverity) -> u8 {
    match severity {
        HardwareSeverity::Clear => 0,
        HardwareSeverity::Near => 1,
        HardwareSeverity::Hit => 2,
    }
}

fn zup_to_render(point: [f32; 3]) -> Vec3 {
    Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2) * Vec3::from_array(point)
}

/// Slider press: jump the value to the click position (HTML range click-to-set).
/// The slider's `SliderKind` lives on the track entity alongside its cursor data.
fn on_slider_press(
    ev: On<Pointer<Press>>,
    sliders: Query<(&RelativeCursorPosition, &SliderKind)>,
    cutaway: ResMut<CutawayState>,
    alpha: ResMut<VesselAlpha>,
) {
    if let Ok((rel, kind)) = sliders.get(ev.entity) {
        set_slider(*kind, rel, cutaway, alpha);
    }
}

/// Slider drag: continuously track the cursor's normalised X within the track.
fn on_slider_drag(
    ev: On<Pointer<Drag>>,
    sliders: Query<(&RelativeCursorPosition, &SliderKind)>,
    cutaway: ResMut<CutawayState>,
    alpha: ResMut<VesselAlpha>,
) {
    if let Ok((rel, kind)) = sliders.get(ev.entity) {
        set_slider(*kind, rel, cutaway, alpha);
    }
}

/// Write a slider's clamped `[0,1]` value to its target. The vessel-α value lives in
/// the `VesselAlpha` resource (consumed by `sync_vessel_alpha`); cutaway position
/// writes straight into `CutawayState`.
fn set_slider(
    kind: SliderKind,
    rel: &RelativeCursorPosition,
    mut cutaway: ResMut<CutawayState>,
    mut alpha: ResMut<VesselAlpha>,
) {
    // `normalized` is `Some` whenever the cursor position is known (even off the
    // track, where `.clamp` below pins it to the nearest end like a native range
    // slider). It is `None` only when the cursor leaves the window entirely.
    // note: in that off-window case the value freezes at its last point (minor UX);
    // clamping there would need the raw window cursor, not worth the plumbing.
    let Some(pos) = rel.normalized else {
        return;
    };
    // `RelativeCursorPosition::normalized` is centre-relative in Bevy 0.18: the
    // node's left edge is x = -0.5, centre 0.0, right edge +0.5 (see bevy_ui
    // `ComputedNode::normalize_point`). Shift by +0.5 to get the `[0,1]` track
    // fraction before clamping — without this the left half of every slider is
    // dead (clamps to 0) and the right half tops out at 0.5.
    let value = (pos.x + 0.5).clamp(0.0, 1.0);
    match kind {
        SliderKind::VesselAlpha => alpha.0 = value,
        SliderKind::CutawayPosition => cutaway.position = value,
    }
}

/// Hover-in: brighten a tool button's fill.
fn on_hover_enter(ev: On<Pointer<Over>>, mut q: Query<&mut BackgroundColor, With<HoverFill>>) {
    if let Ok(mut bg) = q.get_mut(ev.entity) {
        bg.0 = CONTROL_HOVER;
    }
}

/// Hover-out: restore a tool button's fill.
fn on_hover_leave(ev: On<Pointer<Out>>, mut q: Query<&mut BackgroundColor, With<HoverFill>>) {
    if let Ok(mut bg) = q.get_mut(ev.entity) {
        bg.0 = CONTROL_BG;
    }
}

// --- State → widget sync systems --------------------------------------------

/// The vessel-α slider's current value, owned by the UI (the slider writes it, and
/// `sync_vessel_alpha` pushes it into the shared Vessel `ClipMaterial`). Kept as a
/// resource so the input observer and the material-mutating system stay decoupled.
#[derive(Resource, Debug, Clone, Copy)]
struct VesselAlpha(f32);

impl Default for VesselAlpha {
    fn default() -> Self {
        Self(VESSEL_ALPHA_DEFAULT)
    }
}

/// Highlight the active button of each segmented control: accent fill/border when
/// its `Action` matches the live resource state, the dim control style otherwise.
fn sync_segmented_highlights(
    view: Res<ViewMode>,
    color: Res<ColorMode>,
    cutaway: Res<CutawayState>,
    mut q: Query<(&SegmentOf, &mut BackgroundColor, &mut BorderColor)>,
) {
    for (seg, mut bg, mut border) in q.iter_mut() {
        let active = match seg.0 {
            Action::SetView(v) => *view == v,
            Action::SetColor(c) => *color == c,
            Action::SetCutaway(m) => cutaway.mode == m,
            _ => false,
        };
        let (fill, line) = if active {
            (ACCENT, ACCENT)
        } else {
            (CONTROL_BG, LINE)
        };
        bg.0 = fill;
        *border = BorderColor::all(line);
    }
}

/// Mirror each checkbox glyph's visibility to its group's live `Visibility`. Reads
/// one entity per group (all entities of a group share a visibility), so the box
/// reflects external changes (e.g. a CSV reload) too, not just its own clicks.
fn sync_group_visibility(
    groups: Query<(&GroupTag, &Visibility)>,
    mut glyphs: Query<(&CheckGlyph, &mut Node)>,
) {
    for (glyph, mut node) in glyphs.iter_mut() {
        let visible = groups
            .iter()
            .find(|(tag, _)| tag.0 == glyph.0)
            .map(|(_, vis)| !matches!(vis, Visibility::Hidden));
        if let Some(visible) = visible {
            node.display = glyph_display(visible);
        }
    }
}

/// Push the UI's vessel-α value into the shared Vessel-group `ClipMaterial`,
/// mutating the base colour's alpha and flipping the alpha mode to blend below full
/// opacity (opaque at α = 1, so the cutaway shader still discards crisply). Only
/// touches materials referenced by a `GroupTag(Vessel)` entity, and only on change.
fn sync_vessel_alpha(
    alpha: Res<VesselAlpha>,
    tags: Query<(&GroupTag, &MeshMaterial3d<ClipMaterial>)>,
    mut materials: ResMut<Assets<ClipMaterial>>,
) {
    if !alpha.is_changed() {
        return;
    }
    for (tag, handle) in tags.iter() {
        if tag.0 != Group::Vessel {
            continue;
        }
        if let Some(mat) = materials.get_mut(&handle.0) {
            mat.base.base_color = mat.base.base_color.with_alpha(alpha.0);
            mat.base.alpha_mode = if alpha.0 >= 1.0 {
                AlphaMode::Opaque
            } else {
                AlphaMode::Blend
            };
        }
    }
}

/// Show the cutaway position slider only when a clip mode is active (HTML hides the
/// range while `cut-mode` is `off`).
fn sync_cutaway_slider_visibility(
    cutaway: Res<CutawayState>,
    mut rows: Query<&mut Node, With<CutawaySliderRow>>,
) {
    if !cutaway.is_changed() {
        return;
    }
    let display = if matches!(cutaway.mode, CutawayMode::Off) {
        Display::None
    } else {
        Display::Flex
    };
    for mut node in rows.iter_mut() {
        node.display = display;
    }
}

/// Keep each slider's fill width matching its driving value (vessel α from the
/// `VesselAlpha` resource, cutaway position from `CutawayState`).
fn sync_slider_fills(
    alpha: Res<VesselAlpha>,
    cutaway: Res<CutawayState>,
    mut fills: Query<(&SliderFill, &mut Node)>,
) {
    for (fill, mut node) in fills.iter_mut() {
        let value = match fill.0 {
            SliderKind::VesselAlpha => alpha.0,
            SliderKind::CutawayPosition => cutaway.position,
        };
        node.width = percent(value.clamp(0.0, 1.0) * 100.0);
    }
}

/// Collapse the loading overlay once the GLB hardware shapes are built (the
/// HTML fades `#load` out after the first build). Cheap: only writes when the
/// overlay is still shown, and `MachineMeshes::ready()` is one `Option` check.
fn hide_loading_overlay(
    machine: Res<MachineMeshes>,
    mut overlay: Query<&mut Node, With<LoadingOverlay>>,
) {
    if !machine.ready() {
        return;
    }
    for mut node in overlay.iter_mut() {
        node.display = Display::None;
    }
}

/// Drive the warning banner from the last load attempt plus `AppParams` (HTML's
/// two original `#banner` conditions): load errors first, then TF over the 80 kA
/// hardware limit, then a stale-run notice, else hidden.
fn update_warning_banner(
    params: Res<AppParams>,
    load_status: Res<DesignLoadStatus>,
    mut banner: Query<(&mut Text, &mut Node), With<WarningBanner>>,
) {
    if !params.is_changed() && !load_status.is_changed() {
        return;
    }
    let message = if load_status.severity == DesignLoadSeverity::Error {
        load_status
            .message
            .as_ref()
            .map(|message| format!("! {message}"))
    } else if let Some(tf) = params.0.tf_ka.filter(|tf| tf.abs() > 80.0) {
        Some(format!("! TF={tf} kA exceeds 80 kA hardware limit"))
    } else if params.0.run_id.to_lowercase().contains("stale") {
        Some("! Showing stale coils - drag-drop a corrected set to update".to_string())
    } else {
        None
    };
    if let Ok((mut text, mut node)) = banner.single_mut() {
        match message {
            Some(msg) => {
                text.0 = msg;
                node.display = Display::Flex;
            }
            None => node.display = Display::None,
        }
    }
}

fn update_design_load_target(
    loaded_design: Res<LoadedDesignInfo>,
    load_status: Res<DesignLoadStatus>,
    mut labels: Query<&mut Text, With<DesignLoadTargetText>>,
) {
    if !loaded_design.is_changed() && !load_status.is_changed() {
        return;
    }
    let text = design_load_target_text(&loaded_design, &load_status);
    for mut label in labels.iter_mut() {
        label.0 = text.clone();
    }
}

fn sync_violation_filter_toggle(
    filter: Res<ViolationFilter>,
    mut glyphs: Query<&mut Node, With<ViolationOnlyGlyph>>,
) {
    if !filter.is_changed() {
        return;
    }
    for mut node in glyphs.iter_mut() {
        node.display = glyph_display(filter.show_violations_only);
    }
}

fn sync_loaded_design_list(
    mut commands: Commands,
    loaded_jsons: Res<LoadedJsonDesigns>,
    hardware: Res<HardwareContacts>,
    status: Res<ReportComputeStatus>,
    filter: Res<ViolationFilter>,
    lists: Query<Entity, With<LoadedDesignList>>,
) {
    // Rebuild on design changes and when the contact report lands/clears, so each
    // row's hardware-contact badge stays live with the async check.
    if !loaded_jsons.is_changed()
        && !hardware.is_changed()
        && !status.is_changed()
        && !filter.is_changed()
    {
        return;
    }
    let Ok(list) = lists.single() else {
        return;
    };

    commands.entity(list).despawn_related::<Children>();
    if loaded_jsons.is_empty() {
        commands
            .spawn((
                Text::new("No JSON loaded"),
                TextFont {
                    font_size: 11.0,
                    ..default()
                },
                TextColor(DIM),
            ))
            .insert(ChildOf(list));
        return;
    }

    let mut visible_rows = 0usize;
    for design in &loaded_jsons.designs {
        let summary = design
            .visible
            .then(|| design_violation_summary(&hardware, design.id))
            .flatten();
        if filter.show_violations_only && !keep_in_violation_filter(design.visible, summary) {
            continue;
        }
        visible_rows += 1;
        add_loaded_design_row(
            &mut commands,
            list,
            design,
            design_badge(design.visible, summary),
            design
                .visible
                .then(|| design_violation_detail(&hardware, design.id))
                .flatten(),
        );
    }
    if visible_rows == 0 {
        commands
            .spawn((
                Text::new("No visible violations"),
                TextFont {
                    font_size: 11.0,
                    ..default()
                },
                TextColor(DIM),
            ))
            .insert(ChildOf(list));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesignBadge {
    Hidden,
    Checking,
    Clear,
    Near { coils: usize },
    Hit { coils: usize },
}

fn design_badge(visible: bool, summary: Option<DesignViolationSummary>) -> DesignBadge {
    if !visible {
        return DesignBadge::Hidden;
    }
    let Some(summary) = summary else {
        return DesignBadge::Checking;
    };
    match summary.severity() {
        HardwareSeverity::Hit => DesignBadge::Hit {
            coils: summary.hit_coils,
        },
        HardwareSeverity::Near => DesignBadge::Near {
            coils: summary.near_coils,
        },
        HardwareSeverity::Clear => DesignBadge::Clear,
    }
}

fn keep_in_violation_filter(visible: bool, summary: Option<DesignViolationSummary>) -> bool {
    visible
        && summary
            .map(|summary| summary.has_violation())
            .unwrap_or(true)
}

fn design_violation_detail(
    hardware: &HardwareContacts,
    design_id: LoadedDesignId,
) -> Option<String> {
    let target = worst_target_for_design(hardware, design_id)?;
    if target.contact.overlapping {
        Some(format!("{} hit", target.target_label))
    } else {
        Some(format!(
            "{} {:.1} mm",
            target.target_label, target.contact.gap_mm
        ))
    }
}

fn add_loaded_design_row(
    commands: &mut Commands,
    parent: Entity,
    design: &LoadedJsonDesign,
    badge: DesignBadge,
    detail: Option<String>,
) {
    let checked = design.visible;
    let label = loaded_design_row_label(design);
    commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: px(3.0),
                padding: UiRect::all(px(3.0)),
                border_radius: BorderRadius::all(px(6.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
        ))
        .insert(ChildOf(parent))
        .with_children(|p| {
            p.spawn((
                Button,
                Node {
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(7.0),
                    padding: UiRect::all(px(1.0)),
                    ..default()
                },
                BackgroundColor(Color::NONE),
            ))
            .observe(on_action_click(Action::ToggleLoadedDesign(design.id)))
            .with_children(|b| {
                b.spawn((
                    Node {
                        width: px(13.0),
                        height: px(13.0),
                        flex_shrink: 0.0,
                        border: UiRect::all(px(1.0)),
                        justify_content: JustifyContent::Center,
                        align_items: AlignItems::Center,
                        border_radius: BorderRadius::all(px(3.0)),
                        ..default()
                    },
                    BorderColor::all(LINE),
                    BackgroundColor(CONTROL_BG),
                ))
                .with_children(|box_parent| {
                    box_parent.spawn((
                        Text::new("x"),
                        TextFont {
                            font_size: 10.0,
                            ..default()
                        },
                        TextColor(ACCENT),
                        Node {
                            display: glyph_display(checked),
                            ..default()
                        },
                    ));
                });
                b.spawn((
                    Text::new(label),
                    TextFont {
                        font_size: 11.0,
                        ..default()
                    },
                    TextColor(TXT),
                    TextLayout {
                        linebreak: LineBreak::AnyCharacter,
                        ..default()
                    },
                ));
            });
            p.spawn(Node {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(7.0),
                margin: UiRect::left(px(21.0)),
                ..default()
            })
            .with_children(|status| {
                add_badge_text(status, badge);
                if let Some(detail) = detail {
                    status.spawn((
                        Text::new(detail),
                        TextFont {
                            font_size: 10.0,
                            ..default()
                        },
                        TextColor(DIM),
                    ));
                }
                if matches!(badge, DesignBadge::Hit { .. } | DesignBadge::Near { .. }) {
                    status
                        .spawn((
                            Button,
                            Node {
                                padding: UiRect::axes(px(5.0), px(2.0)),
                                flex_shrink: 0.0,
                                border: UiRect::all(px(1.0)),
                                border_radius: BorderRadius::all(px(5.0)),
                                ..default()
                            },
                            BackgroundColor(CONTROL_BG),
                            BorderColor::all(LINE),
                            children![(
                                Text::new("Focus"),
                                TextFont {
                                    font_size: 10.5,
                                    ..default()
                                },
                                TextColor(TXT),
                            )],
                        ))
                        .observe(on_action_click(Action::FocusDesignViolation(design.id)));
                }
            });
        });
}

fn add_badge_text(parent: &mut ChildSpawnerCommands, badge: DesignBadge) {
    let (text, color) = match badge {
        DesignBadge::Hidden => ("hidden".to_string(), DIM),
        DesignBadge::Checking => ("checking".to_string(), DIM),
        DesignBadge::Clear => ("clear".to_string(), OK),
        DesignBadge::Near { coils } => (format!("near {coils}"), WARN),
        DesignBadge::Hit { coils } => (format!("hit {coils}"), BAD),
    };
    parent.spawn((
        Text::new(text),
        TextFont {
            font_size: 11.0,
            ..default()
        },
        TextColor(color),
    ));
}

fn loaded_design_row_label(design: &LoadedJsonDesign) -> String {
    format!(
        "{}  {} coils",
        design.info.source_name, design.info.coil_count
    )
}

fn design_load_target_text(
    loaded_design: &LoadedDesignInfo,
    load_status: &DesignLoadStatus,
) -> String {
    if load_status.severity == DesignLoadSeverity::Error {
        if load_status
            .message
            .as_deref()
            .is_some_and(|message| message.contains("raw Simsopt"))
        {
            return format!(
                "Rejected: create .viewer.json sidecar\nCurrent: {}",
                loaded_design.source_name
            );
        }
        return format!(
            "Rejected: see banner\nCurrent: {}",
            loaded_design.source_name
        );
    }
    if load_status.message.is_some() {
        format!(
            "Loaded: {}\n{}",
            loaded_design.source_name,
            design_load_prompt()
        )
    } else {
        default_design_load_target_text()
    }
}

fn default_design_load_target_text() -> String {
    format!("{}\n.csv or viewer artifact .json", design_load_prompt())
}

#[cfg(not(target_arch = "wasm32"))]
fn design_load_prompt() -> &'static str {
    "Drop here or load design"
}

#[cfg(target_arch = "wasm32")]
fn design_load_prompt() -> &'static str {
    "Load design"
}

// --- HUD ---------------------------------------------------------------------

/// The HUD body before the first report is available.
fn hud_placeholder() -> String {
    "Coil-coil (centerline)   - mm\n\
       as-built (worst)      - mm\n\
     Coil-wall                - mm\n\
     Coil-shell ~             - mm"
        .to_string()
}

/// Round an mm value the way the HTML HUD does (`toFixed(0)`), as `i64` to avoid a
/// `-0 mm` artifact on tiny negatives.
fn mm(value: f64) -> i64 {
    value.round() as i64
}

#[derive(SystemParam)]
struct HudParams<'w, 's> {
    clearance: Res<'w, Clearance>,
    interference: Res<'w, Interference>,
    cad_deviation: Res<'w, CadDeviation>,
    cad_info: Res<'w, CadOverlayInfo>,
    coils: Res<'w, Coils>,
    loaded_design: Res<'w, LoadedDesignInfo>,
    load_status: Res<'w, DesignLoadStatus>,
    report_status: Res<'w, ReportComputeStatus>,
    params: Res<'w, AppParams>,
    hud: Query<'w, 's, &'static mut Text, With<HudText>>,
    dots: Query<'w, 's, (&'static StatusDot, &'static mut BackgroundColor)>,
}

/// Rewrite the HUD text + recolour the three status dots from the live reports each
/// frame. Mirrors the HTML `updateHUD`: the analytic figures drive the four lines
/// and the dot bands, and the swept-solid `Interference` (when present) appends a
/// "TRUE interference" block with the real coil-coil / vessel / shell gaps.
fn update_hud(mut hud_params: HudParams) {
    if hud_params.coils.0.is_empty() {
        let mut body = "No visible Boozer JSON design".to_string();
        append_loaded_design(
            &mut body,
            &hud_params.loaded_design,
            &hud_params.load_status,
        );
        if let Ok(mut text) = hud_params.hud.single_mut() {
            text.0 = body;
        }
        for (_, mut bg) in hud_params.dots.iter_mut() {
            bg.0 = DIM;
        }
        return;
    }

    let c = &hud_params.clearance.0;

    let wall_suffix = if c.outboard_fits {
        ""
    } else {
        "  (frame can't fit outboard)"
    };

    let mut body = format!(
        "Coil-coil (centerline)   {} mm\n\
           as-built (worst)      {} mm\n\
         Coil-wall                {} mm{}\n\
         Coil-shell ~             {} mm",
        mm(c.cc_min),
        mm(c.cc_asbuilt),
        mm(c.wall_min),
        wall_suffix,
        mm(c.shell_min),
    );

    if hud_params.report_status.pending {
        body.push_str("\n\nTRUE interference / CAD overlay\ncomputing...");
    } else if let Some(itf) = &hud_params.interference.0 {
        body.push_str(&format!(
            "\n\nTRUE interference (swept solid)\n\
             coil-coil   {} mm\n\
             vessel      {} mm\n\
             shell       {} mm",
            mm(itf.cc_min_mm as f64),
            mm(itf.vessel_min_mm as f64),
            mm(itf.shell_min_mm as f64),
        ));
    }

    if !hud_params.report_status.pending {
        if let Some(cad) = &hud_params.cad_deviation.0 {
            match cad {
                Ok(cad) => {
                    body.push_str(&format!(
                        "\n\nCAD overlay (STEP {})\n\
                         centerline -> surface\n\
                         mean        {} mm\n\
                         max         {} mm ({})",
                        hud_params.cad_info.step_exported_at_utc,
                        mm(cad.mean_mm as f64),
                        mm(cad.max_mm as f64),
                        cad.max_coil,
                    ));
                }
                Err(err) => {
                    body.push_str(&format!(
                        "\n\nCAD overlay (STEP {})\n\
                         centerline -> surface unavailable\n\
                         {err}",
                        hud_params.cad_info.step_exported_at_utc,
                    ));
                }
            }
        }
    }

    append_loaded_design(
        &mut body,
        &hud_params.loaded_design,
        &hud_params.load_status,
    );

    if let Ok(mut text) = hud_params.hud.single_mut() {
        text.0 = body;
    }

    // Dot bands, ported verbatim from the HTML thresholds. The contract limits are
    // read from the live `AppParams` (SSOT) — the HTML reads `PARAMS.cc_limit_mm` /
    // `PARAMS.coil_plasma_limit_mm`, so this tracks the active run rather than a
    // freshly-constructed default.
    for (dot, mut bg) in hud_params.dots.iter_mut() {
        bg.0 = match dot {
            StatusDot::CoilCoil => {
                if c.cc_min < hud_params.params.0.cc_limit_mm {
                    WARN
                } else {
                    OK
                }
            }
            StatusDot::Wall => {
                if c.outboard_fits {
                    OK
                } else {
                    BAD
                }
            }
            StatusDot::Shell => {
                if c.shell_min < hud_params.params.0.coil_plasma_limit_mm {
                    BAD
                } else {
                    WARN
                }
            }
        };
    }
}

fn append_loaded_design(
    body: &mut String,
    loaded_design: &LoadedDesignInfo,
    load_status: &DesignLoadStatus,
) {
    body.push_str(&format!(
        "\n\nLoaded design\nsource      {}\nkind        {}\ncoils       {}",
        loaded_design.source_name, loaded_design.source_kind, loaded_design.coil_count,
    ));
    if let Some(family) = &loaded_design.contract_family {
        body.push_str(&format!("\ncontract    {family}"));
    }
    if let Some(class) = &loaded_design.source_object_class {
        body.push_str(&format!("\nobject      {class}"));
    }
    if let Some(mode) = &loaded_design.conversion_mode {
        body.push_str(&format!("\nmode        {mode}"));
    }
    if loaded_design.mesh_triangle_count > 0 {
        body.push_str(&format!(
            "\nmesh tris   {}",
            loaded_design.mesh_triangle_count
        ));
    }
    if let Some(sha) = &loaded_design.source_sha256 {
        let end = sha.len().min(12);
        body.push_str(&format!("\nsha256      {}", &sha[..end]));
    }
    if let Some(vacuum) = loaded_design.vacuum_lineage_ok {
        body.push_str(&format!("\nvacuum      {}", pass_fail(vacuum)));
    }
    if let Some(finite_i) = loaded_design.finite_current_lineage_ok {
        body.push_str(&format!("\nfinite-I    {}", pass_fail(finite_i)));
    }
    if let Some(promotion) = loaded_design.promotion_eligible {
        body.push_str(&format!("\npromotion   {}", pass_fail(promotion)));
    }
    if let (Some(mean), Some(max)) = (
        loaded_design.validation_mean_mm,
        loaded_design.validation_max_mm,
    ) {
        body.push_str(&format!("\nsource fit  {} / {} mm", mm(mean), mm(max),));
    }
    if load_status.severity == DesignLoadSeverity::Error {
        if let Some(message) = &load_status.message {
            body.push_str(&format!("\n\nLast load error\n{message}"));
        }
    }
}

fn pass_fail(value: bool) -> &'static str {
    if value {
        "pass"
    } else {
        "fail"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn design_load_target_default_names_supported_inputs() {
        let text = default_design_load_target_text();

        assert!(text.contains(".csv"));
        assert!(text.contains("viewer artifact .json"));
    }

    #[test]
    fn design_load_target_success_reports_loaded_source() {
        let loaded = LoadedDesignInfo::csv("coils.csv", 10);
        let status = DesignLoadStatus {
            severity: DesignLoadSeverity::Info,
            message: Some("loaded 10 coils from CSV 'coils.csv'".to_string()),
        };

        let text = design_load_target_text(&loaded, &status);

        assert!(text.contains("Loaded: coils.csv"));
        assert!(text.contains(".csv"));
    }

    #[test]
    fn design_load_target_raw_boozer_error_points_to_converter() {
        let loaded = LoadedDesignInfo::csv("sample_coils.csv", 10);
        let status = DesignLoadStatus {
            severity: DesignLoadSeverity::Error,
            message: Some(
                "JSON load rejected: raw Simsopt/SIMSON BoozerSurface JSON is not a viewer render artifact"
                    .to_string(),
            ),
        };

        let text = design_load_target_text(&loaded, &status);

        assert!(text.contains("create .viewer.json sidecar"));
        assert!(text.contains("Current: sample_coils.csv"));
    }

    #[test]
    fn hidden_design_badge_never_reports_clear() {
        let summary = Some(DesignViolationSummary {
            hit_coils: 0,
            near_coils: 0,
        });

        assert_eq!(design_badge(false, summary), DesignBadge::Hidden);
        assert_eq!(design_badge(true, summary), DesignBadge::Clear);
    }

    #[test]
    fn violation_badge_distinguishes_hit_and_near() {
        assert_eq!(
            design_badge(
                true,
                Some(DesignViolationSummary {
                    hit_coils: 2,
                    near_coils: 4
                })
            ),
            DesignBadge::Hit { coils: 2 }
        );
        assert_eq!(
            design_badge(
                true,
                Some(DesignViolationSummary {
                    hit_coils: 0,
                    near_coils: 4
                })
            ),
            DesignBadge::Near { coils: 4 }
        );
    }

    #[test]
    fn violation_filter_keeps_unknown_visible_designs() {
        let clear = Some(DesignViolationSummary {
            hit_coils: 0,
            near_coils: 0,
        });
        let hit = Some(DesignViolationSummary {
            hit_coils: 1,
            near_coils: 0,
        });

        assert!(keep_in_violation_filter(true, None));
        assert!(!keep_in_violation_filter(true, clear));
        assert!(keep_in_violation_filter(true, hit));
        assert!(!keep_in_violation_filter(false, hit));
    }
}
