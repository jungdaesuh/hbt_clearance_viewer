//! `bevy_ui` chrome: title, legend/controls, cutaway panel, HUD, tool buttons.
//!
//! A hand-rolled dark-glass widget kit (panel, section header, segmented control,
//! checkbox, slider, button) drives every control the original HTML viewer exposed,
//! ported 1:1: the Filament/As-built + ±pair/Clearance segmented controls
//! ([`ViewMode`]/[`ColorMode`]), a per-[`Group`] visibility checkbox, the vessel-α
//! slider (mutating the Vessel group's [`ClipMaterial`] alpha), the cutaway
//! mode + position controls ([`CutawayState`]), the Spin/Reset camera buttons
//! (sending [`crate::camera::CameraCommand`]s to the controller), the load-design button
//! (writing [`OpenDesignDialogRequest`]), and a live HUD bound to [`Clearance`]
//! + [`Interference`] with red/amber/green status dots matching the HTML thresholds.
//!
//! UI renders on the existing `Camera3d` (Bevy 0.18 `UiRenderPlugin` targets the
//! primary camera; no separate UI camera is spawned). Clicks/drags arrive as
//! `Pointer` observer events (`UiPickingPlugin` ships in `DefaultPlugins`).

use bevy::ecs::system::SystemParam;
use bevy::input::mouse::{AccumulatedMouseScroll, MouseScrollUnit};
use bevy::picking::hover::HoverMap;
use bevy::picking::pointer::PointerId;
use bevy::picking::PickingSystems;
use bevy::prelude::*;
use bevy::ui::{ComputedNode, OverflowAxis, RelativeCursorPosition, ScrollPosition};

use crate::camera::{CameraCommand, CameraMode};
use crate::csv_load::{DropHover, OpenDesignDialogRequest};
use crate::materials::ClipMaterial;
use crate::orient::OrientationAids;
use crate::palette::Severity;
use crate::state::{
    design_violation_summary, AppParams, CadDeviation, CadOverlayInfo, Clearance, Coils,
    CoilsChanged, ColorMode, CutawayMode, CutawayState, DesignLoadSeverity, DesignLoadStatus,
    DesignViolationSummary, Group, GroupTag, HardwareContacts, Interference, LoadedDesignEntityTag,
    LoadedDesignId, LoadedDesignInfo, LoadedJsonDesign, LoadedJsonDesigns, MachineMeshes,
    ReportComputeStatus, ViewMode, ViolationFilter,
};
use hbt_clearance_core::{HardwareSeverity, HardwareTargetContact, Params};

/// Installs the UI: one startup spawn of the whole tree, plus the per-frame
/// systems that reflect resource state back into the widgets (segmented
/// highlights, group visibility, vessel α, cutaway slider visibility, HUD text).
pub struct UiPlugin;

impl Plugin for UiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VesselAlpha>()
            .init_resource::<PointerOverUi>()
            .init_resource::<ControlsOverlayVisible>()
            .init_resource::<ProvenanceVisible>()
            .add_systems(Startup, spawn_ui)
            // The UI-over-pointer flag is the SSOT both `scroll_panels` (this
            // module) and the camera gate (`camera.rs`) read so one wheel event
            // either scrolls a panel or zooms the scene, never both. It is set
            // after the picking hover state is final so it is fresh for the
            // camera's `PreUpdate` input system the same frame.
            .add_systems(PreUpdate, track_pointer_over_ui.after(PickingSystems::Last))
            .add_systems(
                Update,
                (
                    scroll_panels,
                    sync_segmented_highlights,
                    sync_group_visibility,
                    sync_vessel_alpha,
                    sync_cutaway_slider_visibility,
                    sync_slider_fills,
                    update_hud,
                    hide_loading_overlay,
                    update_warning_banner,
                    update_design_load_target,
                    sync_violation_toggles,
                    sync_aids_checkbox,
                    sync_loaded_design_list,
                    sync_controls_overlay,
                    sync_fly_badge,
                    update_drop_affordance,
                    sync_provenance_panel,
                ),
            );
    }
}

/// Whether the controls cheat-sheet overlay is shown. Toggled by the `?` button or
/// the `H` key; consumed by [`sync_controls_overlay`] to show/hide the panel.
#[derive(Resource, Debug, Clone, Copy, Default)]
struct ControlsOverlayVisible(bool);

/// Whether the HUD's loaded-design provenance sub-panel is expanded. The headline
/// clearance figures always show; the provenance block (source/kind/sha/lineage) is
/// collapsed by default to keep the HUD compact, expanded by the "Loaded design"
/// toggle. Consumed by [`sync_provenance_panel`].
#[derive(Resource, Debug, Clone, Copy, Default)]
struct ProvenanceVisible(bool);

/// Whether the mouse pointer is currently over any UI node. The single source of
/// truth gate between panel scrolling and scene zoom: [`scroll_panels`] only
/// scrolls a panel while this is `true`, and the camera (`camera.rs`) disables its
/// pan/orbit/zoom while this is `true`, so a wheel notch over a panel scrolls the
/// panel and a notch over the scene zoom — never both. Set by
/// [`track_pointer_over_ui`] from the picking [`HoverMap`].
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct PointerOverUi(pub bool);

/// Set [`PointerOverUi`] from the picking hover state: the pointer is "over UI" iff
/// the mouse pointer is hovering at least one UI node (an entity with a
/// [`ComputedNode`]). Panels without a `Pickable` component are hoverable and block
/// lower picks, so the panel background registers too — not just its widgets.
pub fn track_pointer_over_ui(
    hover_map: Res<HoverMap>,
    ui_nodes: Query<(), With<ComputedNode>>,
    mut over_ui: ResMut<PointerOverUi>,
) {
    let over = hover_map
        .get(&PointerId::Mouse)
        .is_some_and(|hits| hits.keys().any(|entity| ui_nodes.contains(*entity)));
    if over_ui.0 != over {
        over_ui.0 = over;
    }
}

/// Pixels per wheel line, for `MouseScrollUnit::Line` deltas (the canonical
/// `bevy_ui` scroll example uses 21; one notch is then a row of text).
const SCROLL_LINE_HEIGHT: f32 = 21.0;

/// Convert this frame's accumulated wheel delta into a vertical pixel offset to add
/// to a panel's `ScrollPosition.y`. Pure: positive scrolls the content down (wheel
/// up moves the view up), matching `ScrollPosition`'s top-left origin. Trackpad
/// (`Pixel`) deltas pass through 1:1; mouse (`Line`) deltas scale by the row height.
fn scroll_offset_pixels(scroll: &AccumulatedMouseScroll) -> f32 {
    let lines = -scroll.delta.y;
    match scroll.unit {
        MouseScrollUnit::Line => lines * SCROLL_LINE_HEIGHT,
        MouseScrollUnit::Pixel => lines,
    }
}

/// Clamp a proposed `ScrollPosition.y` to the node's scrollable range
/// `[0, content - viewport]`. Pure so the clamp is unit-tested without a `World`.
fn clamp_scroll_y(current: f32, delta: f32, viewport: f32, content: f32) -> f32 {
    let max_offset = (content - viewport).max(0.0);
    (current + delta).clamp(0.0, max_offset)
}

/// Route this frame's wheel delta to the hovered scrollable panel's
/// [`ScrollPosition`], clamped to its range. Gated on [`PointerOverUi`] so it only
/// fires over a panel — the camera's zoom is disabled in the same state, so a wheel
/// notch scrolls the panel XOR zooms the scene (the SSOT mutual exclusion). Finds
/// the hovered scroll node by walking the mouse pointer's hover hits for the (one)
/// `overflow: scroll_y` panel; mirrors the canonical `bevy_ui` scroll example, minus
/// its event-propagation indirection (our panels never nest scroll regions).
fn scroll_panels(
    over_ui: Res<PointerOverUi>,
    mode: Res<CameraMode>,
    scroll: Res<AccumulatedMouseScroll>,
    hover_map: Res<HoverMap>,
    mut scrollables: Query<(&mut ScrollPosition, &Node, &ComputedNode)>,
) {
    // In fly mode the wheel is the speed control and the cursor is locked+hidden —
    // never scroll a panel that happens to sit under the lock position.
    if !over_ui.0 || *mode != CameraMode::Cad || scroll.delta.y == 0.0 {
        return;
    }
    let Some(hits) = hover_map.get(&PointerId::Mouse) else {
        return;
    };
    let delta = scroll_offset_pixels(&scroll);
    for entity in hits.keys() {
        let Ok((mut position, node, computed)) = scrollables.get_mut(*entity) else {
            continue;
        };
        if node.overflow.y != OverflowAxis::Scroll {
            continue;
        }
        let inverse_scale = computed.inverse_scale_factor();
        let viewport = computed.size().y * inverse_scale;
        let content = computed.content_size().y * inverse_scale;
        position.y = clamp_scroll_y(position.y, delta, viewport, content);
        return;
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
/// Resting fill of the design drop/load target (dark `#0b0e14` at 0.68).
const DESIGN_LOAD_TARGET_BG: Color = Color::srgba(
    0x0b as f32 / 255.0,
    0x0e as f32 / 255.0,
    0x14 as f32 / 255.0,
    0.68,
);
/// Drop-affordance fill while a file is dragged over the window (accent-tinted).
const DESIGN_LOAD_TARGET_DROP_BG: Color = Color::srgba(
    0x2d as f32 / 255.0,
    0x6c as f32 / 255.0,
    0xff as f32 / 255.0,
    0.22,
);
/// Status colours, delegated to the SSOT [`Severity`] palette (colourblind-safe
/// Okabe-Ito): `OK` = bluish green, `WARN` = orange, `BAD` = vermillion. Severity is
/// also signalled by a glyph beside these (dots/badges), so colour is not the sole
/// channel — see [`severity_glyph`].
const OK: Color = Severity::Ok.color();
const WARN: Color = Severity::Near.color();
const BAD: Color = Severity::Hit.color();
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
    ToggleViolation(ViolationToggle),
    FocusDesignViolation(LoadedDesignId),
    /// Flip the orientation aids (toroidal ring + focus axes) on/off.
    ToggleOrientationAids,
    /// Show/hide the keyboard + mouse controls cheat-sheet overlay.
    ToggleControls,
    /// Collapse/expand the HUD's loaded-design provenance sub-panel.
    ToggleProvenance,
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

/// Tags the orientation-aids checkbox glyph so its visibility tracks
/// [`OrientationAids`] (mirrors [`CheckGlyph`] for the one non-group toggle).
#[derive(Component, Debug, Clone, Copy)]
struct AidsCheckGlyph;

/// Marks the whole cutaway position-slider row so it can be hidden when `Off`.
#[derive(Component, Debug, Clone, Copy)]
struct CutawaySliderRow;

/// The HUD headline `Text` (the contract-gap clearance lines); rewritten by
/// `update_hud` when its inputs change.
#[derive(Component, Debug, Clone, Copy)]
struct HudText;

/// The HUD's TRUE-interference + CAD-overlay `Text`, kept separate from the headline
/// so its colour can track the worst interference severity (the same red/amber/green
/// thresholds as the dots) instead of staying neutral. Rewritten by `update_hud`
/// when its inputs change (per frame only while a report is pending, for the
/// "computing…" animation).
#[derive(Component, Debug, Clone, Copy)]
struct HudInterferenceText;

/// The collapsible loaded-design provenance `Text` (source/kind/sha/lineage),
/// shown/hidden by [`sync_provenance_panel`] from [`ProvenanceVisible`].
#[derive(Component, Debug, Clone, Copy)]
struct HudProvenanceText;

/// The provenance toggle's expand/collapse glyph (`▾`/`▸`).
#[derive(Component, Debug, Clone, Copy)]
struct HudProvenanceToggleGlyph;

/// One HUD status dot, tagged with which clearance figure it reflects.
#[derive(Component, Debug, Clone, Copy)]
enum StatusDot {
    CoilCoil,
    Wall,
    Shell,
}

/// The severity glyph beside a HUD status dot (the colourblind-safe redundant
/// channel). Tagged with its dot so `update_hud` rewrites its glyph + colour together
/// with the dot.
#[derive(Component, Debug, Clone, Copy)]
struct StatusGlyph(StatusDot);

/// The full-window "Building viewer…" overlay (HTML `#load`); hidden once the
/// machine meshes finish loading.
#[derive(Component, Debug, Clone, Copy)]
struct LoadingOverlay;

/// The top-centre warning banner `Text` (HTML `#banner`); shown by `update_warning_banner`.
#[derive(Component, Debug, Clone, Copy)]
struct WarningBanner;

/// The controls cheat-sheet overlay panel; its `display` is driven by
/// [`ControlsOverlayVisible`] in [`sync_controls_overlay`].
#[derive(Component, Debug, Clone, Copy)]
struct ControlsOverlay;

/// Marks the visible design-file drop/load target text in the tools panel.
#[derive(Component, Debug, Clone, Copy)]
struct DesignLoadTargetText;

/// Marks the drop/load target's bordered container, so the drop affordance can
/// highlight its border + fill while a file is dragged over the window.
#[derive(Component, Debug, Clone, Copy)]
struct DesignLoadTarget;

/// Container whose children are rebuilt from [`LoadedJsonDesigns`].
#[derive(Component, Debug, Clone, Copy)]
struct LoadedDesignList;

/// Which [`ViolationFilter`] option a tools-panel checkbox toggles + reflects.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
enum ViolationToggle {
    /// Spotlight the coils + parts in an actual overlap (`isolate_hits`).
    IsolateHits,
    /// Tint + mark near-misses as well as hits (`show_near_misses`).
    NearMisses,
    /// Filter the loaded-design list to designs in violation (`show_violations_only`).
    ViolationsOnly,
}

impl ViolationToggle {
    /// Checkbox label.
    fn label(self) -> &'static str {
        match self {
            ViolationToggle::IsolateHits => "Isolate hits",
            ViolationToggle::NearMisses => "Show near-misses",
            ViolationToggle::ViolationsOnly => "Show violations only",
        }
    }

    /// This toggle's current on/off value in the shared `ViolationFilter`.
    fn is_on(self, filter: &ViolationFilter) -> bool {
        match self {
            ViolationToggle::IsolateHits => filter.isolate_hits,
            ViolationToggle::NearMisses => filter.show_near_misses,
            ViolationToggle::ViolationsOnly => filter.show_violations_only,
        }
    }

    /// Flip this toggle's value in place.
    fn flip(self, filter: &mut ViolationFilter) {
        match self {
            ViolationToggle::IsolateHits => filter.isolate_hits = !filter.isolate_hits,
            ViolationToggle::NearMisses => filter.show_near_misses = !filter.show_near_misses,
            ViolationToggle::ViolationsOnly => {
                filter.show_violations_only = !filter.show_violations_only
            }
        }
    }
}

/// Tags a checkbox glyph `Text` so its visibility tracks its toggle's state.
#[derive(Component, Debug, Clone, Copy)]
struct ViolationToggleGlyph(ViolationToggle);

/// Tags a violation-toggle button row so its fill can show an "active" style while
/// the toggle is on — the visual cue that isolate-hits is overriding group
/// visibility (sub-task 11), and a consistent on-state for the other two toggles.
#[derive(Component, Debug, Clone, Copy)]
struct ViolationToggleButton(ViolationToggle);

// --- Spawn -------------------------------------------------------------------

/// Build the whole UI tree once at startup. Each panel is an absolutely-positioned
/// dark-glass `Node`; interactive leaves are spawned as standalone entities so they
/// can carry their own `Action`/observer, then parented in.
fn spawn_ui(mut commands: Commands, cad_info: Res<CadOverlayInfo>, params: Res<AppParams>) {
    spawn_title(&mut commands);
    spawn_legend(&mut commands);
    spawn_cutaway_panel(&mut commands);
    spawn_hud(&mut commands, &params.0);
    spawn_tools(&mut commands);
    spawn_warning_banner(&mut commands);
    spawn_controls_overlay(&mut commands);
    spawn_fly_badge(&mut commands);
    spawn_loading_overlay(&mut commands, &cad_info);
}

/// The "FLY" mode badge: bottom-centre, shown only while [`CameraMode::Fly`] is
/// active (the cursor is locked then, so this is the one visible cue for how to get
/// out). Toggled by [`sync_fly_badge`].
#[derive(Component, Debug, Clone, Copy)]
struct FlyBadge;

/// Spawn the (hidden) fly-mode badge.
fn spawn_fly_badge(commands: &mut Commands) {
    let badge = commands
        .spawn((
            panel_node(Node {
                bottom: px(16.0),
                left: percent(50.0),
                width: px(280.0),
                margin: UiRect::new(px(-140.0), px(0.0), px(0.0), px(0.0)),
                justify_content: JustifyContent::Center,
                display: Display::None,
                ..default()
            }),
            GlobalZIndex(30),
            FlyBadge,
        ))
        .id();
    commands
        .spawn((
            Text::new("FLY — WASD+QE move · wheel speed · Esc exits"),
            TextFont {
                font_size: BODY_FONT,
                ..default()
            },
            TextColor(TXT),
        ))
        .insert(ChildOf(badge));
}

/// Show/hide the fly badge from the [`CameraMode`] SSOT (write-on-change only).
fn sync_fly_badge(mode: Res<CameraMode>, mut badges: Query<&mut Node, With<FlyBadge>>) {
    if !mode.is_changed() {
        return;
    }
    for mut node in badges.iter_mut() {
        node.display = if *mode == CameraMode::Fly {
            Display::Flex
        } else {
            Display::None
        };
    }
}

/// Each controls cheat-sheet line: a `(input, action)` pair. SSOT for the overlay
/// content — the keyboard handler and the buttons advertise these same bindings.
const CONTROLS_HELP: [(&str, &str); 9] = [
    ("Drag", "Orbit"),
    ("Right-drag / Shift-drag", "Pan"),
    ("Wheel / pinch", "Zoom to cursor"),
    ("F", "Frame selection"),
    ("[ / ]", "Prev / next violation"),
    ("Space", "Toggle auto-spin"),
    ("C", "Fly mode (WASD+QE, wheel speed, Esc exits)"),
    ("R", "Reset view"),
    ("L", "Load design"),
];

/// Centre-screen dismissible controls overlay (the `?` button / `H` key toggle it).
/// Hidden by default; [`sync_controls_overlay`] flips its `display` from
/// [`ControlsOverlayVisible`]. Lists the drag/pan/zoom + `F`/`[`/`]`/Space/C/R/L
/// bindings so the shortcuts are discoverable without reading the source.
fn spawn_controls_overlay(commands: &mut Commands) {
    let panel = commands
        .spawn((
            panel_node(Node {
                top: percent(50.0),
                left: percent(50.0),
                width: px(300.0),
                margin: UiRect::new(px(-150.0), px(0.0), px(-120.0), px(0.0)),
                row_gap: px(4.0),
                display: Display::None,
                ..default()
            }),
            GlobalZIndex(30),
            ControlsOverlay,
        ))
        .id();

    add_section_header(commands, panel, "Controls  (H or ? to close)");
    for (input, action) in CONTROLS_HELP {
        let row = commands
            .spawn(Node {
                flex_direction: FlexDirection::Row,
                justify_content: JustifyContent::SpaceBetween,
                width: percent(100.0),
                ..default()
            })
            .insert(ChildOf(panel))
            .id();
        commands
            .spawn((
                Text::new(input),
                TextFont {
                    font_size: BODY_FONT,
                    ..default()
                },
                TextColor(TXT),
            ))
            .insert(ChildOf(row));
        commands
            .spawn((
                Text::new(action),
                TextFont {
                    font_size: BODY_FONT,
                    ..default()
                },
                TextColor(DIM),
            ))
            .insert(ChildOf(row));
    }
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
        .spawn((
            panel_node(Node {
                top: px(12.0),
                left: px(12.0),
                width: px(PANEL_WIDTH),
                max_height: percent(94.0),
                overflow: Overflow::scroll_y(),
                ..default()
            }),
            // The wheel-driven scroll offset `scroll_panels` writes; an
            // `overflow: scroll_y` node needs this component to actually scroll.
            ScrollPosition::default(),
        ))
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
        Group::LimiterSections,
        Group::QuartzSpoolsGeneric,
        Group::QuartzSpoolsThick,
        Group::Umbilic,
    ] {
        add_checkbox(commands, panel, group);
    }
    add_caption(commands, panel, "Reference");
    for group in [Group::FramePieces, Group::Sample, Group::Banana] {
        add_checkbox(commands, panel, group);
    }
    add_caption(commands, panel, "CAD overlay");
    add_checkbox(commands, panel, Group::CadCoil);

    add_caption(commands, panel, "Orientation");
    add_aids_checkbox(commands, panel);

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
fn spawn_hud(commands: &mut Commands, params: &Params) {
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
            // Each row pairs the colour dot with a severity GLYPH, so the status is
            // legible without colour (colourblind-safe redundant channel). The glyph
            // text + the dot colour are both rewritten by `update_hud`.
            for dot in [StatusDot::CoilCoil, StatusDot::Wall, StatusDot::Shell] {
                p.spawn(Node {
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(3.0),
                    height: px(12.0),
                    ..default()
                })
                .with_children(|row| {
                    row.spawn((
                        Node {
                            width: px(8.0),
                            height: px(8.0),
                            border_radius: BorderRadius::all(percent(50.0)),
                            ..default()
                        },
                        BackgroundColor(DIM),
                        dot,
                    ));
                    row.spawn((
                        Text::new(" "),
                        TextFont {
                            font_size: 10.0,
                            ..default()
                        },
                        TextColor(DIM),
                        StatusGlyph(dot),
                    ));
                });
            }
        });

    // Headline: the four contract-gap lines, aligned with the dot column.
    commands
        .spawn((
            Text::new(hud_placeholder()),
            TextFont {
                font_size: BODY_FONT,
                ..default()
            },
            TextColor(TXT),
            HudText,
        ))
        .insert(ChildOf(body));

    // TRUE-interference / CAD-overlay block, in its own node so its colour can track
    // the worst interference severity (red/amber/green) instead of the neutral
    // headline text.
    commands
        .spawn((
            Text::new(""),
            TextFont {
                font_size: BODY_FONT,
                ..default()
            },
            TextColor(DIM),
            Node {
                margin: UiRect::top(px(4.0)),
                ..default()
            },
            HudInterferenceText,
        ))
        .insert(ChildOf(panel));

    // The limits are read from the live `Params` so the methodology note always agrees
    // with the status dots (which threshold against the same fields). `cc_limit_mm` /
    // `coil_plasma_limit_mm` are not overridden by `apply_meta`, so formatting them once
    // at spawn stays correct across design loads.
    commands
        .spawn((
            Text::new(format!(
                "As-built subtracts the full bracket width = worst case. Wall/shell are \
                 analytic (toroidal); shell is a circular-plasma proxy. Limits: coil-coil \
                 {:.1} mm, coil-plasma {:.0} mm.",
                params.cc_limit_mm, params.coil_plasma_limit_mm,
            )),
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

    spawn_provenance_subpanel(commands, panel);
}

/// The collapsible "Loaded design" provenance sub-panel: a clickable header row
/// (chevron + label) that toggles [`ProvenanceVisible`], over a `Text` node carrying
/// the source/kind/sha/lineage block. Collapsed by default so the HUD stays compact.
fn spawn_provenance_subpanel(commands: &mut Commands, panel: Entity) {
    let header = commands
        .spawn((
            Button,
            Node {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(5.0),
                margin: UiRect::top(px(6.0)),
                padding: UiRect::all(px(2.0)),
                border_radius: BorderRadius::all(px(4.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
        ))
        .insert(ChildOf(panel))
        .observe(on_action_click(Action::ToggleProvenance))
        .id();
    commands
        .spawn((
            Text::new("▸"),
            TextFont {
                font_size: 10.0,
                ..default()
            },
            TextColor(DIM),
            HudProvenanceToggleGlyph,
        ))
        .insert(ChildOf(header));
    commands
        .spawn((
            Text::new("Loaded design"),
            TextFont {
                font_size: 10.0,
                ..default()
            },
            TextColor(DIM),
        ))
        .insert(ChildOf(header));

    commands
        .spawn((
            Text::new(""),
            TextFont {
                font_size: BODY_FONT,
                ..default()
            },
            TextColor(TXT),
            // The provenance block prints the source filename, an unbreakable token
            // that must wrap mid-word inside the panel.
            TextLayout {
                linebreak: LineBreak::AnyCharacter,
                ..default()
            },
            Node {
                // Collapsed by default; `sync_provenance_panel` reveals it.
                display: Display::None,
                max_width: px(226.0),
                ..default()
            },
            HudProvenanceText,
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
    add_violation_toggle(commands, panel, ViolationToggle::IsolateHits);
    add_violation_toggle(commands, panel, ViolationToggle::NearMisses);
    add_violation_toggle(commands, panel, ViolationToggle::ViolationsOnly);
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

    add_tool_button(commands, bar, "Load (L)", Action::LoadDesign);
    add_tool_button(commands, bar, "Spin (Space)", Action::ToggleSpin);
    add_tool_button(commands, bar, "Reset (R)", Action::ResetCamera);
    add_tool_button(commands, bar, "? (H)", Action::ToggleControls);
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
                    Text::new("✓"),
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

/// The orientation-aids checkbox: same widget as [`add_checkbox`] but toggles
/// [`OrientationAids`] (default ON) instead of a group's visibility. Its glyph
/// visibility is kept in sync by [`sync_aids_checkbox`].
fn add_aids_checkbox(commands: &mut Commands, parent: Entity) {
    let checked = OrientationAids::default().0;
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
        .observe(on_action_click(Action::ToggleOrientationAids))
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
                    Text::new("✓"),
                    TextFont {
                        font_size: 10.0,
                        ..default()
                    },
                    TextColor(ACCENT),
                    Node {
                        display: glyph_display(checked),
                        ..default()
                    },
                    AidsCheckGlyph,
                ));
            });
            p.spawn((
                Text::new("Aids (ring + axes)"),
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
            BackgroundColor(DESIGN_LOAD_TARGET_BG),
            BorderColor::all(LINE),
            Pickable::IGNORE,
            DesignLoadTarget,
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

fn add_violation_toggle(commands: &mut Commands, parent: Entity, toggle: ViolationToggle) {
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
            ViolationToggleButton(toggle),
        ))
        .insert(ChildOf(parent))
        .observe(on_action_click(Action::ToggleViolation(toggle)))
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
                    Text::new("✓"),
                    TextFont {
                        font_size: 10.0,
                        ..default()
                    },
                    TextColor(ACCENT),
                    Node {
                        display: Display::None,
                        ..default()
                    },
                    ViolationToggleGlyph(toggle),
                ));
            });
            p.spawn((
                Text::new(toggle.label()),
                TextFont {
                    font_size: BODY_FONT,
                    ..default()
                },
                TextColor(TXT),
            ));
        });
}

/// Max height of the design list before it scrolls — roughly six rows; beyond that
/// the list scrolls rather than pushing the camera buttons off-panel.
const DESIGN_LIST_MAX_HEIGHT: f32 = 180.0;

fn add_loaded_design_list(commands: &mut Commands, parent: Entity) {
    add_caption(commands, parent, "Hardware violations");
    commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: px(3.0),
                margin: UiRect::bottom(px(5.0)),
                max_height: px(DESIGN_LIST_MAX_HEIGHT),
                overflow: Overflow::scroll_y(),
                ..default()
            },
            // Wheel-scrollable once the rows exceed `DESIGN_LIST_MAX_HEIGHT`.
            ScrollPosition::default(),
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
    camera_cmd: MessageWriter<'w, CameraCommand>,
    app_params: ResMut<'w, AppParams>,
    coils: ResMut<'w, Coils>,
    loaded_jsons: ResMut<'w, LoadedJsonDesigns>,
    violation_filter: ResMut<'w, ViolationFilter>,
    orientation_aids: ResMut<'w, OrientationAids>,
    controls_overlay: ResMut<'w, ControlsOverlayVisible>,
    provenance: ResMut<'w, ProvenanceVisible>,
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
        Action::ToggleSpin => {
            ctx.camera_cmd.write(CameraCommand::ToggleSpin);
        }
        // The camera module owns the fitted framing; ask it to reset — the same handler
        // the `R` key drives, so button and key stay in lockstep (SSOT).
        Action::ResetCamera => {
            ctx.camera_cmd.write(CameraCommand::Reset);
        }
        Action::LoadDesign => {
            ctx.design_load.write(OpenDesignDialogRequest);
        }
        Action::ToggleViolation(toggle) => toggle.flip(&mut ctx.violation_filter),
        Action::ToggleOrientationAids => ctx.orientation_aids.0 = !ctx.orientation_aids.0,
        Action::ToggleControls => ctx.controls_overlay.0 = !ctx.controls_overlay.0,
        Action::ToggleProvenance => ctx.provenance.0 = !ctx.provenance.0,
        Action::FocusDesignViolation(id) => {
            if let Some(target) = focus_point_for_design(&ctx.hardware, id) {
                ctx.camera_cmd.write(CameraCommand::Focus(target));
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

/// Highlight the design drop/load target while a file is dragged over the window
/// and show "Drop to load here", restoring the resting style + text on drop/cancel.
/// Native-only behaviour (web has no hover events, so [`DropHover`] stays `false`);
/// change-detected on [`DropHover`] so it only touches the target on a real
/// hover-state edge — it never fights [`update_design_load_target`] in steady state.
fn update_drop_affordance(
    drop_hover: Res<DropHover>,
    loaded_design: Res<LoadedDesignInfo>,
    load_status: Res<DesignLoadStatus>,
    mut target: Query<(&mut BorderColor, &mut BackgroundColor), With<DesignLoadTarget>>,
    mut labels: Query<&mut Text, With<DesignLoadTargetText>>,
) {
    if !drop_hover.is_changed() {
        return;
    }
    let (border, fill) = if drop_hover.0 {
        (ACCENT, DESIGN_LOAD_TARGET_DROP_BG)
    } else {
        (LINE, DESIGN_LOAD_TARGET_BG)
    };
    for (mut border_color, mut background) in target.iter_mut() {
        *border_color = BorderColor::all(border);
        background.0 = fill;
    }
    let text = if drop_hover.0 {
        "Drop to load here".to_string()
    } else {
        // Un-hover: restore the resting label (the same text the steady-state
        // `update_design_load_target` would show).
        design_load_target_text(&loaded_design, &load_status)
    };
    for mut label in labels.iter_mut() {
        label.0 = text.clone();
    }
}

/// Active-toggle fill: a faint accent tint behind a violation toggle that is on, so
/// an override like isolate-hits reads as "active" at a glance (sub-task 11).
const TOGGLE_ACTIVE_BG: Color = Color::srgba(
    0x2d as f32 / 255.0,
    0x6c as f32 / 255.0,
    0xff as f32 / 255.0,
    0.18,
);

fn sync_violation_toggles(
    filter: Res<ViolationFilter>,
    mut glyphs: Query<(&ViolationToggleGlyph, &mut Node)>,
    mut buttons: Query<(&ViolationToggleButton, &mut BackgroundColor)>,
) {
    if !filter.is_changed() {
        return;
    }
    for (glyph, mut node) in glyphs.iter_mut() {
        node.display = glyph_display(glyph.0.is_on(&filter));
    }
    for (button, mut background) in buttons.iter_mut() {
        background.0 = if button.0.is_on(&filter) {
            TOGGLE_ACTIVE_BG
        } else {
            Color::NONE
        };
    }
}

/// Toggle the controls overlay on `H` or `?` (Shift+`/`) and reflect
/// [`ControlsOverlayVisible`] into the panel's `display`. The `?` button writes the same
/// resource via [`Action::ToggleControls`], so key and button share one path (SSOT) —
/// and the advertised `?` key now actually works.
fn sync_controls_overlay(
    keys: Res<ButtonInput<KeyCode>>,
    mut visible: ResMut<ControlsOverlayVisible>,
    mut overlay: Query<&mut Node, With<ControlsOverlay>>,
) {
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    if keys.just_pressed(KeyCode::KeyH) || (shift && keys.just_pressed(KeyCode::Slash)) {
        visible.0 = !visible.0;
    }
    if !visible.is_changed() {
        return;
    }
    let display = if visible.0 {
        Display::Flex
    } else {
        Display::None
    };
    for mut node in overlay.iter_mut() {
        node.display = display;
    }
}

/// Reflect [`ProvenanceVisible`] into the HUD provenance block's `display` and its
/// header chevron (`▾` when expanded, `▸` when collapsed). The `Loaded design` header
/// row writes the resource via [`Action::ToggleProvenance`].
fn sync_provenance_panel(
    visible: Res<ProvenanceVisible>,
    mut body: Query<&mut Node, With<HudProvenanceText>>,
    mut glyphs: Query<&mut Text, With<HudProvenanceToggleGlyph>>,
) {
    if !visible.is_changed() {
        return;
    }
    let display = if visible.0 {
        Display::Flex
    } else {
        Display::None
    };
    for mut node in body.iter_mut() {
        node.display = display;
    }
    for mut glyph in glyphs.iter_mut() {
        glyph.0 = if visible.0 { "▾" } else { "▸" }.to_string();
    }
}

/// Mirror the orientation-aids checkbox glyph to [`OrientationAids`] (shown when on).
fn sync_aids_checkbox(
    aids: Res<OrientationAids>,
    mut glyphs: Query<&mut Node, With<AidsCheckGlyph>>,
) {
    if !aids.is_changed() {
        return;
    }
    for mut node in glyphs.iter_mut() {
        node.display = glyph_display(aids.0);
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
                // Honest empty state: no design is loaded, so the bundled sample
                // dataset is what's on screen.
                Text::new(crate::state::BUNDLED_DEFAULT_SOURCE_NAME),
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
    // Worst-first: a hit design sits above a near design sits above a clear one, so
    // the part needing attention is at the top of the list instead of buried by
    // load order.
    for design in sort_designs_by_severity(&loaded_jsons.designs, &hardware) {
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

/// The loaded designs reordered worst-violation-first for the panel list, keeping
/// load order among equal-severity designs (a stable sort). Pure over the designs +
/// the latest report so the ordering is unit-tested without a `World`. Returns
/// references in the new order — the underlying [`LoadedJsonDesigns`] is untouched.
fn sort_designs_by_severity<'a>(
    designs: &'a [LoadedJsonDesign],
    hardware: &HardwareContacts,
) -> Vec<&'a LoadedJsonDesign> {
    let mut ordered: Vec<&LoadedJsonDesign> = designs.iter().collect();
    // Stable sort by descending severity rank: hits first, then near, clear,
    // checking, hidden last. `sort_by_key` is stable, so equal ranks keep load order.
    ordered.sort_by_key(|design| {
        let summary = design
            .visible
            .then(|| design_violation_summary(hardware, design.id))
            .flatten();
        std::cmp::Reverse(design_sort_rank(design_badge(design.visible, summary)))
    });
    ordered
}

/// Worst-first rank of a design's list badge: `Hit` (4) is worst, `Hidden` (0) is
/// last. Drives [`sort_designs_by_severity`]; the coil counts inside `Hit`/`Near`
/// don't affect the rank (same-severity designs keep load order).
fn design_sort_rank(badge: DesignBadge) -> u8 {
    match badge {
        DesignBadge::Hit { .. } => 4,
        DesignBadge::Near { .. } => 3,
        DesignBadge::Clear => 2,
        DesignBadge::Checking => 1,
        DesignBadge::Hidden => 0,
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
                        Text::new("✓"),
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
    // Severity badges lead with the redundant glyph (`✓`/`△`/`✕`) so the badge is
    // legible without colour; the non-severity states (hidden/checking) carry none.
    let (text, color) = match badge {
        DesignBadge::Hidden => ("hidden".to_string(), DIM),
        DesignBadge::Checking => ("checking".to_string(), DIM),
        DesignBadge::Clear => (format!("{} clear", Severity::Ok.glyph()), OK),
        DesignBadge::Near { coils } => (format!("{} near {coils}", Severity::Near.glyph()), WARN),
        DesignBadge::Hit { coils } => (format!("{} hit {coils}", Severity::Hit.glyph()), BAD),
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

/// Max characters of a filename shown in a design-list row before it is
/// middle-ellipsized; the panel is ~236 px wide and a row also shows the coil count.
const ROW_FILENAME_MAX_CHARS: usize = 26;

fn loaded_design_row_label(design: &LoadedJsonDesign) -> String {
    format!(
        "{}  {} coils",
        middle_ellipsize(&design.info.source_name, ROW_FILENAME_MAX_CHARS),
        design.info.coil_count
    )
}

/// Shorten `text` to at most `max_chars` characters by replacing the middle with `…`,
/// keeping both the head and the (file-extension-bearing) tail visible — so
/// `MR=0.905-TF=0.34-...-Order=2.viewer.json` reads as `MR=0.905-TF=…-Order=2.json`
/// rather than wrapping or truncating the informative tail. Counts Unicode scalar
/// values (not bytes) so a multibyte name is never split mid-codepoint. `max_chars`
/// below 3 falls back to a plain head truncation (no room for the ellipsis split).
fn middle_ellipsize(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    if max_chars < 3 {
        return text.chars().take(max_chars).collect();
    }
    // Reserve one slot for the ellipsis; bias the extra character (on odd budgets)
    // to the tail, which carries the file extension.
    let keep = max_chars - 1;
    let tail = keep.div_ceil(2);
    let head = keep - tail;
    let head_str: String = text.chars().take(head).collect();
    let tail_str: String = if tail == 0 {
        String::new()
    } else {
        text.chars().skip(total - tail).collect()
    };
    format!("{head_str}…{tail_str}")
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

/// How long each progress-dots frame holds, in seconds (≈3 Hz cycle).
const PROGRESS_DOT_PERIOD_SECS: f32 = 0.33;

/// A cycling ellipsis (`""`, `"."`, `".."`, `"..."`, repeating) for the "computing"
/// indicator, advancing one dot per [`PROGRESS_DOT_PERIOD_SECS`]. Pure over elapsed
/// time so the cadence is unit-tested; `update_hud` runs every frame while a report
/// is pending, so the appended dots animate.
fn progress_dots(elapsed_secs: f32) -> &'static str {
    match (elapsed_secs / PROGRESS_DOT_PERIOD_SECS) as i64 % 4 {
        0 => "",
        1 => ".",
        2 => "..",
        _ => "...",
    }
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
    time: Res<'w, Time>,
    hud: Query<'w, 's, &'static mut Text, HeadlineFilter>,
    interference_text:
        Query<'w, 's, (&'static mut Text, &'static mut TextColor), InterferenceFilter>,
    provenance_text: Query<'w, 's, &'static mut Text, ProvenanceFilter>,
    dots: Query<'w, 's, (&'static StatusDot, &'static mut BackgroundColor)>,
    glyphs: Query<
        'w,
        's,
        (
            &'static StatusGlyph,
            &'static mut Text,
            &'static mut TextColor,
        ),
        GlyphFilter,
    >,
}

// The HUD has four `&mut Text` queries; Bevy requires each pair be provably disjoint,
// so every filter excludes the other three markers (the markers are one-per-entity).
type HeadlineFilter = (
    With<HudText>,
    Without<HudInterferenceText>,
    Without<HudProvenanceText>,
    Without<StatusGlyph>,
);
type InterferenceFilter = (
    With<HudInterferenceText>,
    Without<HudText>,
    Without<HudProvenanceText>,
    Without<StatusGlyph>,
);
type ProvenanceFilter = (
    With<HudProvenanceText>,
    Without<HudText>,
    Without<HudInterferenceText>,
    Without<StatusGlyph>,
);
type GlyphFilter = (
    With<StatusGlyph>,
    Without<HudText>,
    Without<HudInterferenceText>,
    Without<HudProvenanceText>,
);

/// Rewrite the HUD from the live reports, split into three blocks: the
/// **headline** contract-gap lines (with the coloured status dots/glyphs beside
/// them), the **TRUE-interference / CAD-overlay** block coloured by the worst
/// interference severity (same red/amber/green thresholds as the dots), and the
/// collapsible **provenance** sub-panel. Mirrors the HTML `updateHUD` figures.
///
/// Runs every frame but only *writes* when an input resource changed — a `Text`
/// write marks `Changed<Text>` even for identical content, which forces Bevy to
/// re-shape and re-extract the node, so quiet frames must leave the HUD
/// untouched. The one animated exception: while a report is pending the
/// interference block runs per frame so its "computing…" ellipsis advances
/// (writes still land only when the dots string ticks over, ≈3 Hz).
fn update_hud(mut hud_params: HudParams) {
    write_provenance(&mut hud_params);

    let headline_changed = hud_params.coils.is_changed()
        || hud_params.clearance.is_changed()
        || hud_params.params.is_changed();

    if hud_params.coils.0.is_empty() {
        if headline_changed {
            set_hud_text(&mut hud_params.hud, "No visible Boozer JSON design");
            set_interference_text(&mut hud_params.interference_text, String::new(), DIM);
            for (_, mut bg) in hud_params.dots.iter_mut() {
                if bg.0 != DIM {
                    bg.0 = DIM;
                }
            }
            for (_, mut text, mut color) in hud_params.glyphs.iter_mut() {
                if text.0 != " " {
                    text.0 = " ".to_string();
                }
                if color.0 != DIM {
                    color.0 = DIM;
                }
            }
        }
        return;
    }

    if headline_changed {
        let headline = headline_text(&hud_params.clearance.0);
        set_hud_text(&mut hud_params.hud, &headline);

        let c = &hud_params.clearance.0;
        // Dot bands, ported verbatim from the HTML thresholds. The contract limits are
        // read from the live `AppParams` (SSOT) — the HTML reads `PARAMS.cc_limit_mm` /
        // `PARAMS.coil_plasma_limit_mm`, so this tracks the active run rather than a
        // freshly-constructed default. Each dot's `Severity` drives BOTH the dot colour
        // and the redundant glyph beside it (colourblind-safe).
        let params = &hud_params.params.0;
        for (dot, mut bg) in hud_params.dots.iter_mut() {
            let color = dot_severity(dot, c, params).color();
            if bg.0 != color {
                bg.0 = color;
            }
        }
        for (glyph, mut text, mut color) in hud_params.glyphs.iter_mut() {
            let severity = dot_severity(&glyph.0, c, params);
            if text.0 != severity.glyph() {
                text.0 = severity.glyph().to_string();
            }
            if color.0 != severity.color() {
                color.0 = severity.color();
            }
        }
    }

    if hud_params.report_status.pending
        || hud_params.report_status.is_changed()
        || hud_params.interference.is_changed()
        || hud_params.cad_deviation.is_changed()
        || headline_changed
    {
        write_interference_block(&mut hud_params);
    }
}

/// The four contract-gap headline lines for a clearance report (pure, so the layout
/// is unit-tested). The wall line flags when the as-built frame can't fit outboard.
fn headline_text(c: &hbt_clearance_core::ClearanceReport) -> String {
    let wall_suffix = if c.outboard_fits {
        ""
    } else {
        "  (frame can't fit outboard)"
    };
    format!(
        "Coil-coil (centerline)   {} mm\n\
           as-built (worst)      {} mm\n\
         Coil-wall                {} mm{}\n\
         Coil-shell ~             {} mm",
        mm(c.cc_min),
        mm(c.cc_asbuilt),
        mm(c.wall_min),
        wall_suffix,
        mm(c.shell_min),
    )
}

/// Set the headline `Text` (a no-op if the node is missing, e.g. in a headless
/// test, or if the body is unchanged — an identical write would still mark
/// `Changed<Text>` and force a pointless re-shape).
fn set_hud_text(hud: &mut Query<&mut Text, HeadlineFilter>, body: &str) {
    if let Ok(mut text) = hud.single_mut() {
        if text.0 != body {
            text.0 = body.to_string();
        }
    }
}

/// Set the TRUE-interference block's text + colour, skipping unchanged writes
/// (this is what holds the pending "computing…" animation to the ≈3 Hz dot
/// cadence instead of re-marking the `Text` every frame).
fn set_interference_text(
    query: &mut Query<(&mut Text, &mut TextColor), InterferenceFilter>,
    body: String,
    color: Color,
) {
    if let Ok((mut text, mut text_color)) = query.single_mut() {
        if text.0 != body {
            text.0 = body;
        }
        if text_color.0 != color {
            text_color.0 = color;
        }
    }
}

/// Build the TRUE-interference + CAD-overlay block and colour it by the worst
/// interference severity. While a report is pending it shows the animated
/// "computing" indicator in the neutral dim colour.
fn write_interference_block(hud_params: &mut HudParams) {
    if hud_params.report_status.pending {
        let body = format!(
            "TRUE interference / CAD overlay\ncomputing{}",
            progress_dots(hud_params.time.elapsed_secs())
        );
        set_interference_text(&mut hud_params.interference_text, body, DIM);
        return;
    }

    let mut body = String::new();
    let mut color = DIM;
    if let Some(itf) = &hud_params.interference.0 {
        color = interference_severity(itf, &hud_params.params.0).color();
        body.push_str(&format!(
            "TRUE interference (swept solid)\n\
             coil-coil   {} mm\n\
             vessel      {} mm\n\
             shell       {} mm",
            mm(itf.cc_min_mm as f64),
            mm(itf.vessel_min_mm as f64),
            mm(itf.shell_min_mm as f64),
        ));
    }
    if let Some(cad) = &hud_params.cad_deviation.0 {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        match cad {
            Ok(cad) => body.push_str(&format!(
                "CAD overlay (STEP {})\n\
                 centerline -> surface\n\
                 mean        {} mm\n\
                 max         {} mm ({})",
                hud_params.cad_info.step_exported_at_utc,
                mm(cad.mean_mm as f64),
                mm(cad.max_mm as f64),
                cad.max_coil,
            )),
            Err(err) => body.push_str(&format!(
                "CAD overlay (STEP {})\n\
                 centerline -> surface unavailable\n\
                 {err}",
                hud_params.cad_info.step_exported_at_utc,
            )),
        }
    }
    set_interference_text(&mut hud_params.interference_text, body, color);
}

/// Build + write the collapsible provenance block from the loaded-design info.
/// Skipped unless the design or its load status changed — the block's content is
/// static between loads, so quiet frames must not rebuild the string or re-mark
/// its `Text`.
fn write_provenance(hud_params: &mut HudParams) {
    if !hud_params.loaded_design.is_changed() && !hud_params.load_status.is_changed() {
        return;
    }
    let mut body = String::new();
    append_loaded_design(
        &mut body,
        &hud_params.loaded_design,
        &hud_params.load_status,
    );
    if let Ok(mut text) = hud_params.provenance_text.single_mut() {
        if text.0 != body {
            text.0 = body;
        }
    }
}

/// The worst [`Severity`] over the swept-solid interference figures, against the same
/// contract thresholds the dots use: a vessel/shell overlap (gap ≤ 0) is a `Hit`, a
/// coil-coil gap under the contract limit is a `Near`, otherwise `Ok`. Colours the
/// TRUE-interference HUD block so it reads at a glance, not just as raw mm.
fn interference_severity(
    itf: &hbt_clearance_core::InterferenceReport,
    params: &hbt_clearance_core::Params,
) -> Severity {
    if itf.vessel_min_mm <= 0.0 || itf.shell_min_mm <= 0.0 || itf.cc_min_mm <= 0.0 {
        Severity::Hit
    } else if (itf.cc_min_mm as f64) < params.cc_limit_mm {
        Severity::Near
    } else {
        Severity::Ok
    }
}

/// The [`Severity`] a HUD status dot reflects, from the HTML threshold bands (ported
/// verbatim): coil-coil under its limit is a near-caution; the wall not fitting is a
/// hit; the shell under its plasma limit is a hit, else it stays a near-caution (the
/// shell is a circular-plasma proxy, never declared fully clear). Pure over the
/// clearance figure + the live contract limits, so the dot colour and its glyph stay
/// in lockstep (both call this).
fn dot_severity(
    dot: &StatusDot,
    c: &hbt_clearance_core::ClearanceReport,
    params: &hbt_clearance_core::Params,
) -> Severity {
    match dot {
        StatusDot::CoilCoil => {
            if c.cc_min < params.cc_limit_mm {
                Severity::Near
            } else {
                Severity::Ok
            }
        }
        StatusDot::Wall => {
            if c.outboard_fits {
                Severity::Ok
            } else {
                Severity::Hit
            }
        }
        StatusDot::Shell => {
            if c.shell_min < params.coil_plasma_limit_mm {
                Severity::Hit
            } else {
                Severity::Near
            }
        }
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
    use hbt_clearance_core::{
        ClearanceReport, CoilSet, Contact, HardwareTargetContact, HardwareViolation,
        InterferenceReport, Params,
    };

    /// A design with a given id whose single coil id maps it to `json{id+1}:` in the
    /// scene-id scheme the violation rollup parses.
    fn design(id: LoadedDesignId, name: &str) -> LoadedJsonDesign {
        LoadedJsonDesign {
            id,
            visible: true,
            info: LoadedDesignInfo::csv(name, 1),
            params: Params::default(),
            coils: CoilSet::default(),
        }
    }

    /// A hardware report flagging `json{design_id+1}:coil` at the given severity.
    fn violation(design_id: LoadedDesignId, severity: HardwareSeverity) -> HardwareViolation {
        let overlapping = severity == HardwareSeverity::Hit;
        HardwareViolation {
            coil: crate::state::scene_coil_id(design_id, "c"),
            targets: match severity {
                HardwareSeverity::Clear => Vec::new(),
                _ => vec![HardwareTargetContact {
                    target_key: "vessel".to_string(),
                    target_label: "Vacuum vessel".to_string(),
                    contact: Contact {
                        gap_mm: if overlapping { 0.0 } else { 3.0 },
                        witness: None,
                        overlapping,
                    },
                    severity,
                    marker: None,
                }],
            },
        }
    }

    #[test]
    fn design_list_sorts_worst_violation_first_keeping_load_order_in_ties() {
        // Load order: clear, hit, near, hit. After a report, the list must surface
        // the two hits first (in their load order), then the near, then the clear.
        let designs = vec![
            design(0, "clear"),
            design(1, "hit-a"),
            design(2, "near"),
            design(3, "hit-b"),
        ];
        let hardware = HardwareContacts(Some(vec![
            violation(0, HardwareSeverity::Clear),
            violation(1, HardwareSeverity::Hit),
            violation(2, HardwareSeverity::Near),
            violation(3, HardwareSeverity::Hit),
        ]));

        let order: Vec<&str> = sort_designs_by_severity(&designs, &hardware)
            .iter()
            .map(|d| d.info.source_name.as_str())
            .collect();
        // Hits first (stable: hit-a before hit-b), then near, then clear.
        assert_eq!(order, vec!["hit-a", "hit-b", "near", "clear"]);
    }

    #[test]
    fn design_sort_rank_orders_hit_above_near_above_clear() {
        assert!(
            design_sort_rank(DesignBadge::Hit { coils: 1 })
                > design_sort_rank(DesignBadge::Near { coils: 1 })
        );
        assert!(
            design_sort_rank(DesignBadge::Near { coils: 1 }) > design_sort_rank(DesignBadge::Clear)
        );
        assert!(design_sort_rank(DesignBadge::Clear) > design_sort_rank(DesignBadge::Checking));
        assert!(design_sort_rank(DesignBadge::Checking) > design_sort_rank(DesignBadge::Hidden));
    }

    #[test]
    fn middle_ellipsize_keeps_head_and_extension_tail() {
        // A long viewer-sidecar filename is shortened in the middle, keeping the
        // informative head and the `.json` tail; never longer than the budget.
        let name = "MR=0.905-TF=0.34-LW=0.0005-Order=2.viewer.json";
        let short = middle_ellipsize(name, 26);
        assert!(short.chars().count() <= 26, "got {short:?}");
        assert!(short.contains('…'));
        assert!(short.starts_with("MR=0.905"), "head preserved: {short:?}");
        assert!(
            short.ends_with(".json"),
            "extension tail preserved: {short:?}"
        );
    }

    #[test]
    fn middle_ellipsize_leaves_short_names_untouched_and_never_splits_codepoints() {
        // Within budget: returned verbatim.
        assert_eq!(middle_ellipsize("coils.csv", 26), "coils.csv");
        // A multibyte name is counted by scalar values, so it is never split mid-char
        // and the result is valid UTF-8 of the expected length.
        let multibyte = "αβγδεζηθικλμνξοπρστυφχψω";
        let short = middle_ellipsize(multibyte, 7);
        assert_eq!(short.chars().count(), 7);
        assert!(short.contains('…'));
    }

    #[test]
    fn empty_design_list_names_the_bundled_default() {
        // The honest empty state: no JSON design loaded means the bundled sample is
        // what's on screen, so the list says so rather than claiming emptiness.
        assert_eq!(
            crate::state::BUNDLED_DEFAULT_SOURCE_NAME,
            "Bundled sample_coils.csv (default)"
        );
    }

    // The scroll-vs-zoom mutual exclusion is enforced by two real systems: the camera
    // half (`gate_camera_over_ui`) is exercised by a live-`App` test in `camera.rs`;
    // the scroll-math half is covered by `clamp_scroll_y`/`scroll_offset_*` below.

    #[test]
    fn clamp_scroll_y_pins_to_the_scrollable_range() {
        // Content taller than the viewport scrolls within [0, content - viewport];
        // a delta past either end clamps, never overshooting.
        let viewport = 100.0;
        let content = 250.0; // max offset 150
        assert_eq!(clamp_scroll_y(0.0, 40.0, viewport, content), 40.0);
        assert_eq!(clamp_scroll_y(140.0, 40.0, viewport, content), 150.0); // clamps high
        assert_eq!(clamp_scroll_y(10.0, -40.0, viewport, content), 0.0); // clamps low
                                                                         // Content shorter than the viewport never scrolls (max offset is 0).
        assert_eq!(clamp_scroll_y(0.0, 40.0, 100.0, 60.0), 0.0);
    }

    #[test]
    fn scroll_offset_is_unit_aware_and_inverts_wheel_direction() {
        // Wheel up (positive y) scrolls content toward the top (negative offset);
        // line deltas scale by the row height, pixel (trackpad) deltas pass through.
        let line_up = AccumulatedMouseScroll {
            unit: MouseScrollUnit::Line,
            delta: Vec2::new(0.0, 1.0),
        };
        assert_eq!(scroll_offset_pixels(&line_up), -SCROLL_LINE_HEIGHT);
        let pixel_down = AccumulatedMouseScroll {
            unit: MouseScrollUnit::Pixel,
            delta: Vec2::new(0.0, -12.0),
        };
        assert_eq!(scroll_offset_pixels(&pixel_down), 12.0);
    }

    #[test]
    fn progress_dots_cycle_through_four_frames() {
        // The "computing" indicator cycles "" → "." → ".." → "..." with time.
        assert_eq!(progress_dots(0.0), "");
        assert_eq!(progress_dots(PROGRESS_DOT_PERIOD_SECS * 1.5), ".");
        assert_eq!(progress_dots(PROGRESS_DOT_PERIOD_SECS * 2.5), "..");
        assert_eq!(progress_dots(PROGRESS_DOT_PERIOD_SECS * 3.5), "...");
        // Wraps back to empty on the fourth boundary.
        assert_eq!(progress_dots(PROGRESS_DOT_PERIOD_SECS * 4.5), "");
    }

    #[test]
    fn hud_leaves_text_unmarked_on_frames_where_no_input_changed() {
        // A `Text` write marks `Changed<Text>` even for identical content, which makes
        // Bevy re-shape + re-extract the node every frame. Drive the real `update_hud`
        // over three frames: frame 1 populates (everything just spawned), frame 2 must
        // not re-mark ANY HUD node (no input changed), and frame 3 must write again
        // after a coil-set change (the gate is a gate, not an off-switch).
        #[derive(Resource, Default)]
        struct ChangedPerFrame(Vec<usize>);

        type HudNodeChanged = Or<(Changed<Text>, Changed<TextColor>, Changed<BackgroundColor>)>;

        fn probe(changed: Query<Entity, HudNodeChanged>, mut log: ResMut<ChangedPerFrame>) {
            log.0.push(changed.iter().count());
        }

        let mut app = App::new();
        let params = AppParams(Params::default());
        let coils = Coils(hbt_clearance_core::CoilSet::default());
        let clearance_report = Clearance(hbt_clearance_core::compute(&coils.0, &params.0));
        app.insert_resource(params)
            .insert_resource(coils)
            .insert_resource(clearance_report)
            .insert_resource(CadOverlayInfo {
                step_exported_at_utc: String::new(),
                mesh_nodes_total: 0,
                mesh_triangles_total: 0,
                max_reference_bbox_delta_mm: 0.0,
            })
            .insert_resource(LoadedDesignInfo::none())
            .init_resource::<Interference>()
            .init_resource::<CadDeviation>()
            .init_resource::<DesignLoadStatus>()
            .init_resource::<ReportComputeStatus>()
            .init_resource::<Time>()
            .init_resource::<ChangedPerFrame>();
        app.world_mut().spawn((Text::default(), HudText));
        app.world_mut()
            .spawn((Text::default(), TextColor::default(), HudInterferenceText));
        app.world_mut().spawn((Text::default(), HudProvenanceText));
        app.world_mut()
            .spawn((StatusDot::CoilCoil, BackgroundColor::default()));
        app.world_mut().spawn((
            StatusGlyph(StatusDot::CoilCoil),
            Text::default(),
            TextColor::default(),
        ));
        app.add_systems(Update, (update_hud, probe).chain());

        app.update();
        app.update();
        app.world_mut().resource_mut::<Coils>().0 =
            hbt_clearance_core::CoilSet::from_coils(vec![hbt_clearance_core::Coil {
                id: "PF1".to_string(),
                points: vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            }]);
        app.update();

        let log = &app.world().resource::<ChangedPerFrame>().0;
        assert!(
            log[0] > 0,
            "first frame must populate the HUD (got {log:?})"
        );
        assert_eq!(
            log[1], 0,
            "no input changed, so no HUD node may be re-marked (got {log:?})"
        );
        assert!(
            log[2] > 0,
            "a coil-set change must rewrite the HUD (got {log:?})"
        );
    }

    #[test]
    fn interference_severity_uses_the_same_thresholds_as_the_dots() {
        let params = Params::default();
        let mut itf = InterferenceReport {
            coil_coil: Vec::new(),
            coil_vessel: Vec::new(),
            coil_shell: Vec::new(),
            cc_min_mm: 100.0,
            cc_min_pair: [String::new(), String::new()],
            vessel_min_mm: 100.0,
            shell_min_mm: 100.0,
        };
        assert_eq!(interference_severity(&itf, &params), Severity::Ok);
        // Coil-coil under the contract limit is a caution.
        itf.cc_min_mm = (params.cc_limit_mm as f32) - 1.0;
        assert_eq!(interference_severity(&itf, &params), Severity::Near);
        // Any real overlap (gap ≤ 0) is a hit.
        itf.vessel_min_mm = 0.0;
        assert_eq!(interference_severity(&itf, &params), Severity::Hit);
    }

    /// A clearance report with explicit figures, for the headline-text test.
    fn clearance(cc_min: f64, outboard_fits: bool) -> ClearanceReport {
        ClearanceReport {
            per: Vec::new(),
            cc_min,
            cc_pair: [String::new(), String::new()],
            cc_loc: None,
            cc_asbuilt: cc_min - 5.0,
            wall_min: 30.0,
            outboard_fits,
            shell_min: 20.0,
            shell_asbuilt: 15.0,
        }
    }

    #[test]
    fn headline_text_flags_outboard_misfit() {
        let fits = headline_text(&clearance(50.0, true));
        assert!(fits.contains("Coil-coil (centerline)   50 mm"));
        assert!(!fits.contains("can't fit outboard"));
        let misfit = headline_text(&clearance(50.0, false));
        assert!(misfit.contains("can't fit outboard"));
    }

    #[test]
    fn violation_toggle_maps_each_control_to_its_own_field() {
        for toggle in [
            ViolationToggle::IsolateHits,
            ViolationToggle::NearMisses,
            ViolationToggle::ViolationsOnly,
        ] {
            let mut filter = ViolationFilter::default();
            assert!(!toggle.is_on(&filter));
            toggle.flip(&mut filter);
            assert!(toggle.is_on(&filter), "{:?} should read back on", toggle);
            // Flipping one control must not move the other two.
            let others_set = [
                ViolationToggle::IsolateHits,
                ViolationToggle::NearMisses,
                ViolationToggle::ViolationsOnly,
            ]
            .into_iter()
            .filter(|t| *t != toggle)
            .any(|t| t.is_on(&filter));
            assert!(!others_set, "{:?} leaked into another field", toggle);
        }
    }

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
