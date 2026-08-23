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

use std::collections::BTreeSet;

use bevy::ecs::system::SystemParam;
use bevy::input::mouse::{AccumulatedMouseScroll, MouseScrollUnit};
use bevy::picking::hover::HoverMap;
use bevy::picking::pointer::PointerId;
use bevy::picking::PickingSystems;
use bevy::prelude::*;
use bevy::ui::{ComputedNode, OverflowAxis, RelativeCursorPosition, ScrollPosition};

use crate::camera::{CameraCommand, CameraMode};
use crate::coil_drag::MoveCoilMode;
use crate::coil_pairs::{
    clear_if_set, family_glyph, family_label, set_many_if_changed, set_pair_if_changed,
    CoilPairKey, CoilPairRow, CoilPairView, CrossFamilySummary, FocusedCoilPair, HoveredCoilPair,
    SelectedCoils,
};
use crate::contact_status::{
    row_status, status_measure_text, target_row_order, target_status_text,
    target_status_text_with_count, TargetRowStatus,
};
use crate::csv_load::{
    apply_visible_dataset, DropHover, OpenDesignDialogRequest, RemoveDesignRequest,
};
use crate::materials::ClipMaterial;
use crate::orient::OrientationAids;
use crate::palette::Severity;
use crate::scene::{CoincidentDesignPair, CoincidentVisibleDesigns, ViolationMarker};
use crate::selection::{FocusedViolation, Selected};
use crate::state::{
    design_violation_summary, AppParams, CadDeviation, CadOverlayInfo, Clearance, Coils,
    CoilsChanged, ColorMode, CutawayMode, CutawayState, DesignLoadSeverity, DesignLoadStatus,
    DesignViolationSummary, DimNonOverlapping, FluxSurfaceDisplay, Group, GroupTag,
    HardwareContacts, Interference, LoadedDesignId, LoadedDesignInfo, LoadedJsonDesign,
    LoadedJsonDesigns, MachineMeshes, ReportComputeStatus, ShellLayout, ViewMode, ViolationFilter,
};
use hbt_clearance_core::{
    CoilFamily, CoilPairSeverity, HardwareGroup, HardwareSeverity, HardwareTargetContact,
    HardwareViolation, Params, HARDWARE_NEAR_MISS_MM,
};

/// Installs the UI: one startup spawn of the whole tree, plus the per-frame
/// systems that reflect resource state back into the widgets (segmented
/// highlights, group visibility, vessel α, cutaway slider visibility, HUD text).
pub struct UiPlugin;

impl Plugin for UiPlugin {
    fn build(&self, app: &mut App) {
        // Bevy's embedded default font (`FiraMono-subset.ttf`) only covers basic
        // Latin, so every symbol the UI draws — severity ✓/✕/△, disclosure ▸/▾,
        // region ①–⑨, ×, Greek and math — renders as a tofu box. Replace the default
        // font asset in place: `TextPlugin` (already built, since `UiPlugin` is added
        // after `DefaultPlugins`) registered the embedded font at `AssetId::default()`,
        // the id every `TextFont { ..default() }` resolves to, so overwriting that one
        // id re-skins all app text at once — no per-call-site font handles. DejaVu Sans
        // is bundled under the permissive Bitstream Vera / public-domain license
        // (`assets/fonts/LICENSE_DEJAVU`) and covers the full glyph set (verified
        // zero-missing against the codepoints used).
        let dejavu =
            Font::try_from_bytes(include_bytes!("../assets/fonts/DejaVuSans.ttf").to_vec())
                .expect("bundled DejaVu Sans must parse");
        app.world_mut()
            .resource_mut::<Assets<Font>>()
            .insert(bevy::asset::AssetId::<Font>::default(), dejavu)
            .expect("replace the default UI font");

        app.init_resource::<VesselAlpha>()
            .init_resource::<PointerOverUi>()
            .init_resource::<ControlsOverlayVisible>()
            .init_resource::<ProvenanceVisible>()
            .init_resource::<ExpandedViolationTargets>()
            .init_resource::<ExpandedDesigns>()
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
                    sync_dim_overlap_checkbox,
                ),
            )
            .add_systems(
                Update,
                (
                    sync_loaded_design_list,
                    sync_coincident_designs_warning,
                    sync_coil_pair_matrix,
                    sync_coil_pair_hover_text,
                    sync_hud_cross_pair_rows,
                    sync_selection_inspector,
                    sync_controls_overlay,
                    sync_fly_badge,
                    update_drop_affordance,
                    sync_provenance_panel,
                ),
            )
            // Move mode is mutated by `CoilDragPlugin` in `Update`; styling in
            // `PostUpdate` makes keyboard and click toggles visible this frame
            // without coupling UI code to that plugin's private input system.
            .add_systems(PostUpdate, sync_move_coil_button);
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

/// The set of `(design, target)` panel rows the user has expanded to see their
/// per-coil contacts. The open-state lives here, not on the row entities, because
/// [`sync_loaded_design_list`] despawns/respawns every row on each report change —
/// per-entity state would evaporate. Keyed by `(design id, report target key)`.
#[derive(Resource, Debug, Clone, Default)]
struct ExpandedViolationTargets(BTreeSet<(LoadedDesignId, String)>);

impl ExpandedViolationTargets {
    /// Whether this design's row for `target_key` is currently expanded.
    fn is_expanded(&self, design_id: LoadedDesignId, target_key: &str) -> bool {
        // `BTreeSet` has no borrowed-tuple lookup, so the key is rebuilt; the set is
        // single-digits long (only expanded rows live here), so this is cheap.
        self.0.contains(&(design_id, target_key.to_string()))
    }

    /// Flip one design/target row's open-state.
    fn toggle(&mut self, design_id: LoadedDesignId, target_key: String) {
        let key = (design_id, target_key);
        if !self.0.remove(&key) {
            self.0.insert(key);
        }
    }
}

/// Which loaded designs have their whole per-target violation tree expanded in the
/// HARDWARE VIOLATIONS panel. A design absent from the set shows only its header
/// (filename + coil count + summary badge) — "files only"; a present design also
/// spawns its per-target breakdown. Default-empty, so every design starts collapsed
/// (the panel opens as a compact file list and the tree is revealed on demand).
/// Stored in a resource for the same reason as [`ExpandedViolationTargets`]:
/// [`sync_loaded_design_list`] despawns/respawns every row on each report change, so
/// per-entity open-state would evaporate. Keyed by design id.
#[derive(Resource, Debug, Clone, Default)]
struct ExpandedDesigns(BTreeSet<LoadedDesignId>);

impl ExpandedDesigns {
    /// Whether this design's per-target tree is currently expanded.
    fn is_expanded(&self, design_id: LoadedDesignId) -> bool {
        self.0.contains(&design_id)
    }

    /// Flip one design's tree open/closed.
    fn toggle(&mut self, design_id: LoadedDesignId) {
        if !self.0.remove(&design_id) {
            self.0.insert(design_id);
        }
    }
}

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
/// notch scrolls the panel XOR zooms the scene (the SSOT mutual exclusion).
///
/// The hovered hit is almost never the scroll container itself: UI nodes block
/// lower picks by default, so a row / button / text child under the cursor hides
/// the container behind it from the [`HoverMap`]. The canonical `bevy_ui` scroll
/// example reaches the container by letting `Pointer<Scroll>` bubble up the
/// hierarchy; this system does the equivalent walk explicitly
/// ([`scrollable_ancestor`]) so the wheel works over the whole panel area, not just
/// the bare slivers of container background between rows.
fn scroll_panels(
    over_ui: Res<PointerOverUi>,
    mode: Res<CameraMode>,
    scroll: Res<AccumulatedMouseScroll>,
    hover_map: Res<HoverMap>,
    parents: Query<&ChildOf>,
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
        let Some(target) = scrollable_ancestor(*entity, &parents, &scrollables) else {
            continue;
        };
        let Ok((mut position, _, computed)) = scrollables.get_mut(target) else {
            continue;
        };
        let inverse_scale = computed.inverse_scale_factor();
        let viewport = computed.size().y * inverse_scale;
        let content = computed.content_size().y * inverse_scale;
        position.y = clamp_scroll_y(position.y, delta, viewport, content);
        return;
    }
}

/// The nearest `overflow: scroll_y` node at or above `entity` in the UI tree, or
/// `None` when no ancestor scrolls (e.g. a button in a fixed panel). Nested scroll
/// regions resolve to the innermost one — the same precedence event bubbling gives.
fn scrollable_ancestor(
    entity: Entity,
    parents: &Query<&ChildOf>,
    scrollables: &Query<(&mut ScrollPosition, &Node, &ComputedNode)>,
) -> Option<Entity> {
    let mut current = entity;
    loop {
        if scrollables
            .get(current)
            .is_ok_and(|(_, node, _)| node.overflow.y == OverflowAxis::Scroll)
        {
            return Some(current);
        }
        current = parents.get(current).ok()?.parent();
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
/// Interior text width of a [`panel_node`]/[`flex_panel_node`] panel: the panel
/// width minus the shared chrome (`padding` 11 px each side + `border` 1 px each
/// side = 24 px). The single source for wrapping long HUD lines, so the wrap budget
/// tracks `PANEL_WIDTH` instead of a hand-computed literal.
const PANEL_CONTENT_WIDTH: f32 = PANEL_WIDTH - 24.0;
const BODY_FONT: f32 = 12.0;
const SMALL_FONT: f32 = 11.0;
/// Right-column layout. The tools/violations panel and the clearance HUD are the
/// two children of one flex column ([`spawn_right_column`]): the tools panel
/// `flex_grow`s into all spare height with an inner `overflow: scroll_y` region, and
/// the HUD takes only its content height, capped at [`HUD_MAX_HEIGHT_PERCENT`] of the
/// column with its own scroll. This is what makes the column responsive to window
/// size — a short window shrinks the tools scroll region (and the design list scrolls
/// inside it) instead of clipping rows under a fixed split, and the HUD never
/// reserves space it does not use. `min_height: 0` on the flex-grow scroll region is
/// what lets `overflow: scroll_y` resolve a definite height inside the column's
/// definite (absolute top+bottom) height; the two flex children cannot overlap.
const RIGHT_COLUMN_GAP: f32 = 8.0;
const HUD_MAX_HEIGHT_PERCENT: f32 = 46.0;

// --- Action / marker components ---------------------------------------------

/// The control's effect when clicked. One enum keeps every click handler routed
/// through a single observer (SSOT) instead of one observer kind per button. Not
/// `Copy` because two variants carry owned strings (a report target key, a
/// preformatted coordinate line); the handler clones the action per click.
#[derive(Component, Debug, Clone, PartialEq)]
enum Action {
    SetView(ViewMode),
    SetColor(ColorMode),
    SetCutaway(CutawayMode),
    SetShellLayout(ShellLayout),
    ToggleGroup(Group),
    ToggleSpin,
    ResetCamera,
    LoadDesign,
    ToggleLoadedDesign(LoadedDesignId),
    /// Per-row "show only this design" shortcut: makes `id` the sole visible loaded
    /// design, hiding every other one via the same [`apply_visible_dataset`] path as
    /// [`Action::ToggleLoadedDesign`]. A no-op — no visibility write, no
    /// `CoilsChanged` — when `id` is already the only visible design.
    SoloLoadedDesign(LoadedDesignId),
    ToggleFluxSurface {
        design_id: LoadedDesignId,
        surface_index: usize,
    },
    /// Permanently forget one loaded design (the per-record "Remove" button). Writes
    /// a [`RemoveDesignRequest`] so the removal runs in `csv_load`'s one lifecycle
    /// system; the record will not reappear on the next launch.
    RemoveLoadedDesign(LoadedDesignId),
    ToggleViolation(ViolationToggle),
    FocusDesignViolation(LoadedDesignId),
    /// Flip the orientation aids (toroidal ring + focus axes) on/off.
    ToggleOrientationAids,
    /// Flip the automatic cross-family overlap dim ([`DimNonOverlapping`]) on/off.
    ToggleDimNonOverlapping,
    /// Show/hide the keyboard + mouse controls cheat-sheet overlay.
    ToggleControls,
    /// Arm/disarm "move coil" mode (the banana-coil mount-nudge drag). The tools-panel
    /// button and the `M` key both route here, flipping the one [`MoveCoilMode`]
    /// resource, so button and key stay in lockstep (SSOT).
    ToggleMoveCoil,
    /// Collapse/expand the HUD's loaded-design provenance sub-panel.
    ToggleProvenance,
    /// Expand/collapse one design's per-coil contacts for one hardware target,
    /// keyed by the report's `(design id, target key)` in [`ExpandedViolationTargets`].
    ToggleViolationTarget {
        design_id: LoadedDesignId,
        target_key: String,
    },
    /// Collapse/expand one loaded design's whole per-target violation tree, keyed by
    /// design id in [`ExpandedDesigns`]. Collapsed leaves only the design's header
    /// row (filename + coil count + summary badge) on screen.
    ToggleDesignExpanded(LoadedDesignId),
    /// Fly the camera to one contact point (report z-up frame) and log its
    /// preformatted machine-coordinate line so it is selectable from the terminal
    /// (the no-dependency "copy" fallback).
    FocusContactPoint {
        point: [f32; 3],
        line: String,
    },
    SelectCoilFamily(CoilFamily),
    SelectAllCoils,
    ClearSelectedCoils,
    FocusCoilPair {
        a: String,
        b: String,
    },
    /// Leave a focused coil-pair inspection and return to the fitted whole-design view.
    UnfocusCoilPair,
}

/// A draggable slider track; the action says which resource the `[0,1]` value drives.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
enum SliderKind {
    /// Vessel-group `ClipMaterial` base-colour alpha.
    VesselAlpha,
    /// `CutawayState.position`.
    CutawayPosition,
    /// Per-loaded-design flux-surface material alpha.
    FluxSurfaceOpacity {
        design_id: LoadedDesignId,
        surface_index: usize,
    },
}

/// Marks the inner "fill" node of a slider so its width can track the value.
#[derive(Component, Debug, Clone, Copy)]
struct SliderFill(SliderKind);

/// Tags a segmented button so the highlight sync can compare it to live state.
#[derive(Component, Debug, Clone)]
struct SegmentOf(Action);

/// Tags a checkbox's glyph `Text` so its visibility tracks the group's state.
#[derive(Component, Debug, Clone, Copy)]
struct CheckGlyph(Group);

/// Tags the orientation-aids checkbox glyph so its visibility tracks
/// [`OrientationAids`] (mirrors [`CheckGlyph`] for the one non-group toggle).
#[derive(Component, Debug, Clone, Copy)]
struct AidsCheckGlyph;

/// Tags the "Dim non-overlapping coils" checkbox glyph so its visibility tracks
/// [`DimNonOverlapping`] (mirrors [`AidsCheckGlyph`]).
#[derive(Component, Debug, Clone, Copy)]
struct DimOverlapCheckGlyph;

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

/// The warning above the design rows naming designs whose coils draw on top of one
/// another; shown and hidden by [`sync_coincident_designs_warning`]. It sits with
/// the rows rather than in the top-centre `#banner` so the designs it names and the
/// Solo button it recommends are in view together, and so a load warning (which
/// occupies that banner exactly when a second design has just been dropped) can
/// never suppress it.
#[derive(Component, Debug, Clone, Copy)]
struct CoincidentDesignsWarning;

/// Which [`ViolationFilter`] option a tools-panel checkbox toggles + reflects.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
enum ViolationToggle {
    /// Spotlight the coils + parts in an actual overlap (`isolate_hits`).
    IsolateHits,
    /// Tint + mark near-misses as well as hits (`show_near_misses`).
    NearMisses,
    /// Filter the loaded-design list to designs in violation (`show_violations_only`).
    ViolationsOnly,
    /// Order the loaded-design list worst-violation-first instead of by load order
    /// (`worst_violation_first`).
    WorstViolationFirst,
    /// Order the loaded-design list newest-loaded first instead of oldest-loaded
    /// first (`newest_loaded_first`).
    NewestLoadedFirst,
}

impl ViolationToggle {
    /// Checkbox label.
    fn label(self) -> &'static str {
        match self {
            ViolationToggle::IsolateHits => "Isolate hits",
            ViolationToggle::NearMisses => "Show near-misses",
            ViolationToggle::ViolationsOnly => "Show violations only",
            ViolationToggle::WorstViolationFirst => "Worst violation first",
            ViolationToggle::NewestLoadedFirst => "Newest loaded first",
        }
    }

    /// Filter-aware label. Identical to [`label`](Self::label) except that
    /// `NewestLoadedFirst` narrows to "(ties)" while `worst_violation_first` is on:
    /// in that mode it only reorders designs *within* a severity band, so the qualifier
    /// makes the narrowed role visible instead of looking inert on a uniform-severity
    /// list.
    fn contextual_label(self, filter: &ViolationFilter) -> &'static str {
        match self {
            ViolationToggle::NewestLoadedFirst if filter.worst_violation_first => {
                "Newest loaded first (ties)"
            }
            _ => self.label(),
        }
    }

    /// This toggle's current on/off value in the shared `ViolationFilter`.
    fn is_on(self, filter: &ViolationFilter) -> bool {
        match self {
            ViolationToggle::IsolateHits => filter.isolate_hits,
            ViolationToggle::NearMisses => filter.show_near_misses,
            ViolationToggle::ViolationsOnly => filter.show_violations_only,
            ViolationToggle::WorstViolationFirst => filter.worst_violation_first,
            ViolationToggle::NewestLoadedFirst => filter.newest_loaded_first,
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
            ViolationToggle::WorstViolationFirst => {
                filter.worst_violation_first = !filter.worst_violation_first
            }
            ViolationToggle::NewestLoadedFirst => {
                filter.newest_loaded_first = !filter.newest_loaded_first
            }
        }
    }
}

/// Tags a checkbox glyph `Text` so its visibility tracks its toggle's state.
#[derive(Component, Debug, Clone, Copy)]
struct ViolationToggleGlyph(ViolationToggle);

/// Tags a violation-toggle's label `Text` so its wording can track filter state —
/// the `NewestLoadedFirst` label narrows to "(ties)" while worst-first is on (see
/// [`ViolationToggle::contextual_label`]). Most toggles' labels never change, but the
/// reflection is generic so any future contextual label rides the same path.
#[derive(Component, Debug, Clone, Copy)]
struct ViolationToggleLabel(ViolationToggle);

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
    spawn_right_column(&mut commands, &params.0);
    spawn_warning_banner(&mut commands);
    spawn_controls_overlay(&mut commands);
    spawn_fly_badge(&mut commands);
    spawn_loading_overlay(&mut commands, &cad_info);
}

/// The right column: a single flex-column container holding the tools/violations
/// panel over the clearance HUD (see [`RIGHT_COLUMN_GAP`]). Anchoring one container
/// top+bottom and letting flex divide the height — tools grows, HUD takes its
/// content — is what makes the two panels responsive together; two independent
/// absolutely-positioned panels could not, since neither knew the other's size.
/// The container is transparent and carries [`Pickable::IGNORE`] so only the two
/// child panels block 3D picks and the inter-panel gap stays click-through.
fn spawn_right_column(commands: &mut Commands, params: &Params) {
    let column = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                top: px(12.0),
                bottom: px(12.0),
                right: px(12.0),
                width: px(PANEL_WIDTH),
                flex_direction: FlexDirection::Column,
                row_gap: px(RIGHT_COLUMN_GAP),
                ..default()
            },
            Pickable::IGNORE,
        ))
        .id();
    // Tools first so the column lays it above the HUD.
    spawn_tools(commands, column);
    spawn_hud(commands, column, params);
}

/// The "FLY" mode badge: bottom-centre, shown only while [`CameraMode::Fly`] is
/// active (the cursor is locked then, so this is the one visible cue for how to get
/// out). Toggled by [`sync_fly_badge`].
#[derive(Component, Debug, Clone, Copy)]
struct FlyBadge;

/// The action-bar "Move coil (M)" toggle button. Unlike the momentary tool buttons it
/// carries an on/off state: [`sync_move_coil_button`] gives it the accent fill while
/// [`MoveCoilMode`] is armed, so the coil-nudge mode is discoverable (a visible
/// control, not a hidden keypress) and its active state is unmistakable.
#[derive(Component, Debug, Clone, Copy, Default)]
struct MoveCoilToggleButton {
    hovered: bool,
}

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

/// Resolve the move-coil toggle's visual state without splitting ownership between
/// the generic hover handlers and the armed-state sync.
fn move_coil_button_colors(armed: bool, hovered: bool) -> (Color, Color) {
    if armed {
        (ACCENT, ACCENT)
    } else if hovered {
        (CONTROL_HOVER, LINE)
    } else {
        (CONTROL_BG, LINE)
    }
}

/// Highlight the "Move coil" button while move-coil mode is armed and give the
/// inactive button the same hover feedback as its action-bar siblings. Mode and
/// hover both feed this one visual-state policy, so leaving the button cannot erase
/// an armed accent and a keyboard toggle while hovered cannot erase hover feedback.
fn sync_move_coil_button(
    mode: Res<MoveCoilMode>,
    mut q: Query<(
        Ref<MoveCoilToggleButton>,
        &mut BackgroundColor,
        &mut BorderColor,
    )>,
) {
    for (button, mut bg, mut border) in q.iter_mut() {
        if !(mode.is_changed() || button.is_changed()) {
            continue;
        }
        let (fill, line) = move_coil_button_colors(mode.is_armed(), button.hovered);
        bg.0 = fill;
        *border = BorderColor::all(line);
    }
}

/// Each controls cheat-sheet line: a `(input, action)` pair. SSOT for the overlay
/// content — the keyboard handler and the buttons advertise these same bindings.
const CONTROLS_HELP: [(&str, &str); 12] = [
    ("Drag", "Orbit"),
    ("Right-drag / Shift-drag", "Pan"),
    ("Wheel / pinch", "Zoom to cursor"),
    ("F", "Frame selection"),
    ("[ / ]", "Prev / next contact point"),
    ("Space", "Toggle auto-spin"),
    ("C", "Fly mode (WASD+QE, wheel speed, Esc exits)"),
    ("R", "Reset view"),
    ("L", "Load design"),
    ("M", "Move-coil mode (nudge a banana coil)"),
    ("X", "Move-coil nudge axis (R / Z)"),
    ("Backspace", "Reset coil nudges"),
];

/// Dismissible controls overlay (the `?` button / `H` key toggle it). Hidden by
/// default; [`sync_controls_overlay`] flips its `display` from
/// [`ControlsOverlayVisible`]. Docked over the top-left legend column (a higher
/// `GlobalZIndex` lays it over the legend) rather than centre-screen, so reading
/// the key bindings never covers the machine under inspection — the legend's
/// view/group toggles are not needed while the cheat-sheet is open. Lists the
/// drag/pan/zoom + `F`/`[`/`]`/Space/C/R/L and the move-coil `M`/`X`/`Backspace`
/// bindings so the shortcuts are discoverable without reading the source.
fn spawn_controls_overlay(commands: &mut Commands) {
    let panel = commands
        .spawn((
            panel_node(Node {
                top: px(12.0),
                left: px(12.0),
                width: px(300.0),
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
    add_dim_overlap_checkbox(commands, panel);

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
    add_caption(commands, panel, "Conducting-shell layout");
    add_segmented(
        commands,
        panel,
        &[
            (
                ShellLayout::Nominal.label(),
                Action::SetShellLayout(ShellLayout::Nominal),
            ),
            (
                ShellLayout::Outboard5MmAt45Degrees.label(),
                Action::SetShellLayout(ShellLayout::Outboard5MmAt45Degrees),
            ),
            (
                ShellLayout::Outboard10MmAt45Degrees.label(),
                Action::SetShellLayout(ShellLayout::Outboard10MmAt45Degrees),
            ),
        ],
    );
    add_caption(commands, panel, "45 degrees: 5 mm travel increments");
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
fn spawn_hud(commands: &mut Commands, parent: Entity, params: &Params) {
    let panel = commands
        .spawn((
            flex_panel_node(Node {
                width: percent(100.0),
                // Natural content height, but capped so a tall HUD (e.g. expanded
                // provenance) never starves the tools panel; its own scroll then
                // handles the overflow. `flex_shrink: 0` keeps it at content height
                // until the cap bites.
                flex_shrink: 0.0,
                max_height: percent(HUD_MAX_HEIGHT_PERCENT),
                overflow: Overflow::scroll_y(),
                ..default()
            }),
            ScrollPosition::default(),
        ))
        .insert(ChildOf(parent))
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

    add_hud_cross_pair_list(commands, panel);

    // The limits are read from the live `Params` so the methodology note always agrees
    // with the status dots (which threshold against the same fields). `cc_limit_mm` /
    // `cc_surface_limit_mm` / `coil_plasma_limit_mm` are not overridden by `apply_meta`,
    // so formatting them once at spawn stays correct across design loads. The two
    // coil-coil limits measure different things and are labelled as such: centerline
    // distance (~46 mm) vs swept-solid metal-to-metal gap (~2 mm).
    commands
        .spawn((
            Text::new(format!(
                "As-built subtracts the full bracket width = worst case. Wall/shell are \
                 analytic (toroidal); shell is a circular-plasma proxy. Limits: coil-coil \
                 centerline {:.1} mm, coil-coil surface gap {:.1} mm, coil-plasma {:.0} mm.",
                params.cc_limit_mm, params.cc_surface_limit_mm, params.coil_plasma_limit_mm,
            )),
            TextFont {
                font_size: 10.5,
                ..default()
            },
            TextColor(DIM),
            Node {
                margin: UiRect::top(px(6.0)),
                max_width: px(PANEL_CONTENT_WIDTH),
                ..default()
            },
        ))
        .insert(ChildOf(panel));

    spawn_provenance_subpanel(commands, panel);
}

/// The HUD sub-panel holding the ranked banana↔umbilic collision list; hidden by
/// [`sync_hud_cross_pair_rows`] only while no cross-family pair fails AND no coil
/// pair is focused (it stays open, rows-empty, to host the "■ Unfocus" exit when a
/// pair is focused from elsewhere, e.g. the coil-pair matrix).
#[derive(Component)]
struct HudCrossPairSection;

/// The column [`sync_hud_cross_pair_rows`] rebuilds with one clickable row per
/// failing cross-family pair, plus the "■ Unfocus" exit whenever any pair is focused.
#[derive(Component)]
struct HudCrossPairList;

fn add_hud_cross_pair_list(commands: &mut Commands, parent: Entity) {
    let section = commands
        .spawn((
            Node {
                width: percent(100.0),
                display: Display::None,
                margin: UiRect::top(px(4.0)),
                ..default()
            },
            HudCrossPairSection,
        ))
        .insert(ChildOf(parent))
        .id();
    commands
        .spawn((
            // A full-width column: `sync_hud_cross_pair_rows` fills it with one
            // clickable row per failing banana↔umbilic pair, worst first.
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: px(1.0),
                ..default()
            },
            HudCrossPairList,
        ))
        .insert(ChildOf(section));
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
                max_width: px(PANEL_CONTENT_WIDTH),
                ..default()
            },
            HudProvenanceText,
        ))
        .insert(ChildOf(panel));
}

/// Top-right tools: design load/drop target plus camera buttons.
fn spawn_tools(commands: &mut Commands, parent: Entity) {
    // The tools panel is a flex child that grows into the column's spare height. It
    // is itself a column of two parts: a scroll region holding the controls + lists,
    // and a pinned action bar that never scrolls out of reach.
    let panel = commands
        .spawn(flex_panel_node(Node {
            width: percent(100.0),
            flex_grow: 1.0,
            min_height: px(0.0),
            row_gap: px(7.0),
            ..default()
        }))
        .insert(ChildOf(parent))
        .id();

    // Scrollable content region: grows to fill the panel above the pinned bar.
    // `min_height: 0` lets it shrink below its content so `overflow: scroll_y`
    // resolves and clamps; the design list inside it now grows freely, so this is
    // the single scrollbar for every violation row.
    let scroll = commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: px(7.0),
                flex_grow: 1.0,
                min_height: px(0.0),
                overflow: Overflow::scroll_y(),
                ..default()
            },
            ScrollPosition::default(),
        ))
        .insert(ChildOf(panel))
        .id();

    add_design_load_target(commands, scroll);
    add_violation_toggle(commands, scroll, ViolationToggle::IsolateHits);
    add_violation_toggle(commands, scroll, ViolationToggle::NearMisses);
    add_violation_toggle(commands, scroll, ViolationToggle::ViolationsOnly);
    add_violation_toggle(commands, scroll, ViolationToggle::WorstViolationFirst);
    add_violation_toggle(commands, scroll, ViolationToggle::NewestLoadedFirst);
    add_loaded_design_list(commands, scroll);
    add_coil_selection_controls(commands, scroll);
    add_coil_pair_matrix(commands, scroll);
    add_selection_inspector(commands, scroll);

    // Pinned action bar: a flex sibling below the scroll region (`flex_shrink: 0`),
    // so the controls stay visible no matter how long the violations list grows.
    let bar = commands
        .spawn(Node {
            flex_direction: FlexDirection::Row,
            // The five buttons' min-content widths can exceed the panel interior
            // (their labels wrap to two lines already); wrapping the bar keeps the
            // last button inside the border instead of painting past it.
            flex_wrap: FlexWrap::Wrap,
            column_gap: px(6.0),
            row_gap: px(6.0),
            width: percent(100.0),
            flex_shrink: 0.0,
            ..default()
        })
        .insert(ChildOf(panel))
        .id();

    add_tool_button(commands, bar, "Load (L)", Action::LoadDesign);
    add_tool_button(commands, bar, "Spin (Space)", Action::ToggleSpin);
    add_tool_button(commands, bar, "Reset (R)", Action::ResetCamera);
    add_move_coil_button(commands, bar);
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
/// sizing merged into a vertical-flex container. Absolutely positioned — anchored
/// directly to the window (legend, cutaway, overlays).
fn panel_node(layout: Node) -> impl Bundle {
    panel_style(PositionType::Absolute, layout)
}

/// The same dark-glass panel as [`panel_node`] but positioned as a flex child
/// (`Relative`), for panels that live inside a flex container (the right column's
/// tools + HUD) rather than being anchored straight to the window. `position_type`
/// is a parameter, not part of `layout`, because `panel_style` sets it *before*
/// `..layout` — a `position_type` in `layout` would be silently dropped.
fn flex_panel_node(layout: Node) -> impl Bundle {
    panel_style(PositionType::Relative, layout)
}

/// Shared panel chrome (SSOT for the glass look + padding/border), parameterised by
/// positioning so [`panel_node`] and [`flex_panel_node`] do not duplicate it.
fn panel_style(position_type: PositionType, layout: Node) -> impl Bundle {
    (
        Node {
            position_type,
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

    for (label, action) in options {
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
                SegmentOf(action.clone()),
                children![(
                    Text::new(*label),
                    TextFont {
                        font_size: 11.5,
                        ..default()
                    },
                    TextColor(TXT),
                )],
            ))
            .insert(ChildOf(row))
            .observe(on_action_click(action.clone()));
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

/// The "Dim non-overlapping coils" checkbox: same widget as [`add_checkbox`] but
/// toggles [`DimNonOverlapping`] (default ON) instead of a group's visibility. When
/// off, every coil renders at full opacity even while a banana↔umbilic overlap
/// exists. Its glyph visibility is kept in sync by [`sync_dim_overlap_checkbox`].
fn add_dim_overlap_checkbox(commands: &mut Commands, parent: Entity) {
    let checked = DimNonOverlapping::default().0;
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
        .observe(on_action_click(Action::ToggleDimNonOverlapping))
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
                    DimOverlapCheckGlyph,
                ));
            });
            p.spawn((
                Text::new("Dim non-overlapping coils"),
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

/// The stateful "Move coil (M)" action-bar button. Same chrome as [`add_tool_button`]
/// but tagged [`MoveCoilToggleButton`] so [`sync_move_coil_button`] can combine its
/// hover and armed state without competing fill writers. Routes clicks to
/// [`Action::ToggleMoveCoil`], the same resource the `M` key flips.
fn add_move_coil_button(commands: &mut Commands, parent: Entity) {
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
                Text::new("Move coil (M)"),
                TextFont {
                    font_size: BODY_FONT,
                    ..default()
                },
                TextColor(TXT),
            )],
            MoveCoilToggleButton::default(),
        ))
        .insert(ChildOf(parent))
        .observe(on_action_click(Action::ToggleMoveCoil))
        .observe(on_move_coil_hover_enter)
        .observe(on_move_coil_hover_leave);
}

fn on_move_coil_hover_enter(ev: On<Pointer<Over>>, mut buttons: Query<&mut MoveCoilToggleButton>) {
    if let Ok(mut button) = buttons.get_mut(ev.entity) {
        button.hovered = true;
    }
}

fn on_move_coil_hover_leave(ev: On<Pointer<Out>>, mut buttons: Query<&mut MoveCoilToggleButton>) {
    if let Ok(mut button) = buttons.get_mut(ev.entity) {
        button.hovered = false;
    }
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
                ViolationToggleLabel(toggle),
            ));
        });
}

fn add_loaded_design_list(commands: &mut Commands, parent: Entity) {
    add_caption(commands, parent, "Hardware violations");
    add_coincident_designs_warning(commands, parent);
    commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: px(3.0),
                margin: UiRect::bottom(px(5.0)),
                ..default()
            },
            // The full list grows naturally; the tools panel's scroll region (see
            // `spawn_tools`) is the single scrollbar for every violation row, so each
            // loaded design is reachable on any window size instead of clipped under a
            // fixed cap. The camera buttons are pinned outside that scroll region.
            LoadedDesignList,
        ))
        .insert(ChildOf(parent));
}

/// The coincident-designs warning line: hidden at spawn, filled and revealed by
/// [`sync_coincident_designs_warning`]. Amber on the dark-amber `#banner` fill, so
/// it reads as the same class of notice as the top-centre banner without competing
/// with it for that one slot.
fn add_coincident_designs_warning(commands: &mut Commands, parent: Entity) {
    commands
        .spawn((
            Text::new(""),
            TextFont {
                font_size: SMALL_FONT,
                ..default()
            },
            TextColor(WARN),
            // Design names are unbreakable filename tokens; wrap them mid-word
            // rather than overflow the panel.
            TextLayout {
                linebreak: LineBreak::AnyCharacter,
                ..default()
            },
            Node {
                width: percent(100.0),
                max_width: px(PANEL_CONTENT_WIDTH),
                margin: UiRect::bottom(px(4.0)),
                padding: UiRect::axes(px(6.0), px(3.0)),
                border: UiRect::all(px(1.0)),
                border_radius: BorderRadius::all(px(4.0)),
                display: Display::None,
                ..default()
            },
            BackgroundColor(BANNER_BG),
            BorderColor::all(BANNER_BORDER),
            CoincidentDesignsWarning,
        ))
        .insert(ChildOf(parent));
}

// --- Selection inspector ------------------------------------------------------

/// Wrapper around the selection-inspector caption + row list; hidden while nothing
/// is selected so the tools panel stays compact.
#[derive(Component)]
struct SelectionInspectorSection;

/// The node [`sync_selection_inspector`] rebuilds the per-target rows under.
#[derive(Component)]
struct SelectionInspectorList;

fn add_selection_inspector(commands: &mut Commands, parent: Entity) {
    let section = commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                display: Display::None,
                ..default()
            },
            SelectionInspectorSection,
        ))
        .insert(ChildOf(parent))
        .id();
    add_caption(commands, section, "Selection");
    // Unclamped: every row (the full 11-target inventory at most) is visible at
    // once — reading the breakdown must not require scrolling. A window too short
    // for the whole tools panel scrolls at the panel level instead (see
    // `spawn_tools`).
    commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: px(2.0),
                margin: UiRect::bottom(px(5.0)),
                ..default()
            },
            SelectionInspectorList,
        ))
        .insert(ChildOf(section));
}

/// Every static-hardware row for one coil, worst-first (hits, then near misses by
/// ascending gap, then clear targets in inventory order) — so the inspector also
/// answers "what is this coil *clear* of", which the violation rows alone cannot.
/// `None` when the report has no entry for the coil (it is still being computed).
fn coil_target_rows(
    violations: &[HardwareViolation],
    coil_id: &str,
) -> Option<Vec<(HardwareGroup, TargetRowStatus)>> {
    let violation = violations
        .iter()
        .find(|violation| violation.coil == coil_id)?;
    let mut rows: Vec<(HardwareGroup, TargetRowStatus)> = HardwareGroup::STATIC_HARDWARE
        .into_iter()
        .map(|group| {
            let status = violation
                .targets
                .iter()
                .find(|target| target.target_key == group.key())
                .map(row_status)
                .unwrap_or(TargetRowStatus::Clear);
            (group, status)
        })
        .collect();
    rows.sort_by(|a, b| target_row_order(a.1, b.1));
    Some(rows)
}

/// Coils contacting one static-hardware target, worst-first. Clear coils are
/// omitted — for a hardware part the question is "what touches it".
fn hardware_contact_rows(
    violations: &[HardwareViolation],
    target_key: &str,
) -> Vec<(String, TargetRowStatus)> {
    let mut rows: Vec<(String, TargetRowStatus)> = violations
        .iter()
        .filter_map(|violation| {
            violation
                .targets
                .iter()
                .find(|target| target.target_key == target_key)
                .map(row_status)
                .filter(|status| *status != TargetRowStatus::Clear)
                .map(|status| (violation.coil.clone(), status))
        })
        .collect();
    rows.sort_by(|a, b| target_row_order(a.1, b.1));
    rows
}

/// UI label for a static-hardware target key (falls back to the raw key, which
/// cannot happen for keys produced by [`crate::state::Group::target_key`]).
fn hardware_label_for_key(key: &'static str) -> &'static str {
    HardwareGroup::STATIC_HARDWARE
        .into_iter()
        .find(|group| group.key() == key)
        .map(|group| group.label())
        .unwrap_or(key)
}

#[derive(SystemParam)]
struct SelectionInspectorInputs<'w> {
    selected: Res<'w, Selected>,
    focused: Res<'w, FocusedViolation>,
    selected_coils: Res<'w, SelectedCoils>,
    focused_pair: Res<'w, FocusedCoilPair>,
    pair_view: Res<'w, CoilPairView>,
    hardware: Res<'w, HardwareContacts>,
    loaded_jsons: Res<'w, LoadedJsonDesigns>,
    status: Res<'w, ReportComputeStatus>,
}

#[derive(SystemParam)]
struct SelectionInspectorNodes<'w, 's> {
    sections: Query<'w, 's, &'static mut Node, With<SelectionInspectorSection>>,
    lists: Query<'w, 's, Entity, With<SelectionInspectorList>>,
}

/// Rebuild the selection inspector when the selection, the violation focus, or the
/// contact report changes: a selected coil gets its full static-hardware breakdown
/// (including explicit clear targets), a selected hardware part gets the coils
/// contacting it, and the `[`/`]`-or-marker-focused target row is called out with
/// `▶` + accent — so "which hardware does this marker touch" is answered in text.
fn sync_selection_inspector(
    mut commands: Commands,
    inputs: SelectionInspectorInputs,
    mut nodes: SelectionInspectorNodes,
) {
    if !inputs.selected.is_changed()
        && !inputs.focused.is_changed()
        && !inputs.selected_coils.is_changed()
        && !inputs.focused_pair.is_changed()
        && !inputs.pair_view.is_changed()
        && !inputs.hardware.is_changed()
        && !inputs.loaded_jsons.is_changed()
        && !inputs.status.is_changed()
    {
        return;
    }
    let Ok(mut section) = nodes.sections.single_mut() else {
        return;
    };
    let Ok(list) = nodes.lists.single() else {
        return;
    };
    let desired = if *inputs.selected == Selected::None {
        Display::None
    } else {
        Display::Flex
    };
    // Compare before writing: a `Mut<Node>` deref-write marks the node changed and
    // forces a relayout even for the same value, so an idle recompute with nothing
    // selected must not touch it.
    let display_changed = section.display != desired;
    if display_changed {
        section.display = desired;
    }
    if *inputs.selected == Selected::None {
        // Drop the stale rows once on hide; nothing to rebuild while hidden.
        if display_changed {
            commands.entity(list).despawn_related::<Children>();
        }
        return;
    }
    // The report only lacks rows for the selection while a recompute is in flight
    // — except a stale coil selection surviving a design swap, which an honest
    // note distinguishes from "still computing".
    let pending_note = if inputs.status.pending {
        "checking…"
    } else {
        "not in the current report"
    };
    commands.entity(list).despawn_related::<Children>();
    match &*inputs.selected {
        Selected::None => {}
        Selected::Coil(coil_id) => {
            add_inspector_header(&mut commands, list, coil_id);
            let violations = inputs.hardware.0.as_deref();
            match violations.and_then(|violations| coil_target_rows(violations, coil_id)) {
                Some(rows) => {
                    for (group, status) in rows {
                        let focused_region = match &inputs.focused.0 {
                            Some((coil, key, region)) if coil == coil_id && *key == group.key() => {
                                Some(*region)
                            }
                            _ => None,
                        };
                        add_inspector_row(
                            &mut commands,
                            list,
                            group.label(),
                            status,
                            focused_region.is_some(),
                            InspectorRowAction::Hardware(group.key()),
                        );
                        // The focused row unrolls its individual contact points —
                        // one clickable machine-coordinate line per extracted
                        // region (a single witness line for region-less records),
                        // from the report's physical frame (never the
                        // render-frame marker transform).
                        if let (Some(region), Some(record)) = (
                            focused_region,
                            violations.and_then(|violations| {
                                contact_record(violations, coil_id, group.key())
                            }),
                        ) {
                            add_contact_point_lines(&mut commands, list, record, region);
                        }
                    }
                }
                None => add_inspector_note(&mut commands, list, pending_note),
            }
            add_coil_pair_contact_rows(
                &mut commands,
                list,
                coil_id,
                &inputs.pair_view,
                &inputs.focused_pair,
            );
        }
        Selected::Hardware(key) => {
            add_inspector_header(&mut commands, list, hardware_label_for_key(key));
            match inputs.hardware.0.as_deref() {
                Some(violations) => {
                    let rows = hardware_contact_rows(violations, key);
                    if rows.is_empty() {
                        add_inspector_note(
                            &mut commands,
                            list,
                            &format!("no coil contacts (>{HARDWARE_NEAR_MISS_MM:.0} mm)"),
                        );
                    }
                    for (coil, status) in rows {
                        let label = middle_ellipsize(&coil, 22);
                        let is_focused = matches!(
                            &inputs.focused.0,
                            Some((fcoil, fkey, _)) if *fcoil == coil && fkey == key
                        );
                        let region = contact_record(violations, &coil, key)
                            .map(deepest_region_index)
                            .unwrap_or(0);
                        add_inspector_row(
                            &mut commands,
                            list,
                            &label,
                            status,
                            is_focused,
                            InspectorRowAction::Coil {
                                coil: coil.clone(),
                                target_key: key,
                                region,
                            },
                        );
                    }
                }
                None => add_inspector_note(&mut commands, list, pending_note),
            }
        }
        Selected::Surface {
            design_id,
            surface_index,
        } => {
            let Some(surface) = inputs
                .loaded_jsons
                .flux_surface_control(*design_id, *surface_index)
            else {
                add_inspector_header(&mut commands, list, "Flux surface");
                add_inspector_note(&mut commands, list, "not in the current design list");
                return;
            };
            add_inspector_header(
                &mut commands,
                list,
                &format!("Flux surface {}", surface_index + 1),
            );
            add_inspector_note(
                &mut commands,
                list,
                if surface.visible { "visible" } else { "hidden" },
            );
            add_inspector_note(
                &mut commands,
                list,
                &format!("opacity {:.0}%", surface.opacity * 100.0),
            );
            if let Some(label) = surface.volume_label {
                add_inspector_note(&mut commands, list, &format!("volume {label:.6}"));
            }
        }
    }
}

/// The inspector's first line: what is selected, middle-ellipsized to the panel.
fn add_inspector_header(commands: &mut Commands, parent: Entity, title: &str) {
    commands
        .spawn((
            Text::new(middle_ellipsize(title, 30)),
            TextFont {
                font_size: 11.0,
                ..default()
            },
            TextColor(TXT),
        ))
        .insert(ChildOf(parent));
}

fn add_coil_pair_contact_rows(
    commands: &mut Commands,
    parent: Entity,
    coil_id: &str,
    pair_view: &CoilPairView,
    focused_pair: &FocusedCoilPair,
) {
    let rows = pair_view.contacts_of(coil_id);
    if rows.is_empty() {
        return;
    }
    add_inspector_note(commands, parent, "touches other coils");
    for row in rows {
        let Some(other) = row.other(coil_id) else {
            continue;
        };
        let other_family = row.family_of(other).unwrap_or(CoilFamily::Banana);
        let label = coil_pair_inspector_label(row, other, other_family);
        let focused = pair_focused(focused_pair, &row.a, &row.b);
        add_coil_pair_inspector_row(
            commands,
            parent,
            &label,
            row,
            focused,
            InspectorRowAction::CoilPair {
                a: row.a.clone(),
                b: row.b.clone(),
                selected: other.to_string(),
            },
        );
    }
}

fn coil_pair_inspector_label(row: &CoilPairRow, other: &str, other_family: CoilFamily) -> String {
    let bridge = if row.cross_type { "⇄" } else { "-" };
    format!(
        "{bridge} {} {}",
        family_glyph(other_family),
        middle_ellipsize(other, 20)
    )
}

fn add_coil_pair_inspector_row(
    commands: &mut Commands,
    parent: Entity,
    label: &str,
    row_data: &CoilPairRow,
    is_focused: bool,
    action: InspectorRowAction,
) {
    let row = commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Row,
                justify_content: JustifyContent::SpaceBetween,
                align_items: AlignItems::Center,
                column_gap: px(7.0),
                padding: UiRect::axes(px(3.0), px(1.0)),
                border_radius: BorderRadius::all(px(4.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
            action,
        ))
        .insert(ChildOf(parent))
        .observe(on_inspector_row_click)
        .observe(on_inspector_row_hover_enter)
        .observe(on_inspector_row_hover_leave)
        .id();
    let label_text = if is_focused {
        format!("▶ {label}")
    } else {
        label.to_string()
    };
    commands
        .spawn((
            Text::new(label_text),
            TextFont {
                font_size: 10.5,
                ..default()
            },
            TextColor(if is_focused {
                ACCENT
            } else if row_data.cross_type {
                TXT
            } else {
                DIM
            }),
        ))
        .insert(ChildOf(row));
    let (status_text, status_color) = coil_pair_status_text(row_data);
    commands
        .spawn((
            Text::new(status_text),
            TextFont {
                font_size: 10.5,
                ..default()
            },
            TextColor(if row_data.cross_type {
                status_color
            } else {
                DIM
            }),
            Node {
                flex_shrink: 0.0,
                ..default()
            },
        ))
        .insert(ChildOf(row));
}

fn coil_pair_status_text(row: &CoilPairRow) -> (String, Color) {
    let severity = coil_pair_severity(row.severity);
    let prefix = severity.glyph();
    let body = match row.severity {
        CoilPairSeverity::Hit => {
            if row.overlapping {
                status_measure_text(TargetRowStatus::Hit {
                    depth_mm: row.depth_mm,
                    lower_bound: row.lower_bound,
                })
            } else {
                format!("{:.1} mm", row.gap_mm)
            }
        }
        CoilPairSeverity::Near | CoilPairSeverity::Clear => format!("{:.1} mm", row.gap_mm),
    };
    (format!("{prefix} {body}"), severity.color())
}

fn coil_pair_severity(severity: CoilPairSeverity) -> Severity {
    match severity {
        CoilPairSeverity::Hit => Severity::Hit,
        CoilPairSeverity::Near => Severity::Near,
        CoilPairSeverity::Clear => Severity::Ok,
    }
}

fn coil_pair_focus_point(row: &CoilPairRow) -> Option<Vec3> {
    row.witness.map(|witness| {
        zup_to_render([
            (witness.on_a[0] + witness.on_b[0]) * 0.5,
            (witness.on_a[1] + witness.on_b[1]) * 0.5,
            (witness.on_a[2] + witness.on_b[2]) * 0.5,
        ])
    })
}

/// What clicking an inspector row selects — the other side of the displayed
/// contact, so the inspector doubles as drill-around navigation: a coil row
/// selects that coil and focuses its contact with the inspected hardware
/// (mirroring a 3D marker click); a hardware row selects that hardware part.
/// Owned data, because rows are rebuilt from the report on every change.
#[derive(Component, Clone)]
enum InspectorRowAction {
    Coil {
        coil: String,
        target_key: &'static str,
        /// Which contact region the row-level focus lands on — the deepest one
        /// of the record (`0` when it carries no regions), computed at row-build
        /// time so the click handler stays report-free.
        region: usize,
    },
    Hardware(&'static str),
    CoilPair {
        a: String,
        b: String,
        selected: String,
    },
}

#[derive(SystemParam)]
struct InspectorRowClickCtx<'w, 's> {
    rows: Query<'w, 's, &'static InspectorRowAction>,
    markers: Query<'w, 's, (&'static ViolationMarker, &'static GlobalTransform)>,
    pair_view: Res<'w, CoilPairView>,
    selected: ResMut<'w, Selected>,
    focused: ResMut<'w, FocusedViolation>,
    selected_coils: ResMut<'w, SelectedCoils>,
    focused_pair: ResMut<'w, FocusedCoilPair>,
    camera_cmd: MessageWriter<'w, CameraCommand>,
}

/// Apply a clicked row's [`InspectorRowAction`]. A coil row also flies the camera
/// to its contact's spawned marker — the same flight a 3D marker click or a
/// `[`/`]` step performs — so "show me that contact" is one click from the panel.
/// A hardware selection leaves the old violation focus to
/// `selection::clear_stale_violation_focus` (the janitor reacting to the
/// `Selected` change), keeping the focus writers minimal.
fn on_inspector_row_click(mut click: On<Pointer<Click>>, mut ctx: InspectorRowClickCtx) {
    let Ok(action) = ctx.rows.get(click.entity) else {
        return;
    };
    click.propagate(false);
    match action {
        InspectorRowAction::Coil {
            coil,
            target_key,
            region,
        } => {
            *ctx.selected = Selected::Coil(coil.clone());
            ctx.selected_coils.set_single(coil.clone());
            ctx.focused.0 = Some((coil.clone(), target_key, *region));
            clear_if_set(&mut ctx.focused_pair);
            // No marker spawned (e.g. a near-miss while the overlay hides them):
            // select + focus still land, the camera just stays put.
            if let Some((_, transform)) = ctx.markers.iter().find(|(marker, _)| {
                marker.coil == *coil && marker.target_key == *target_key && marker.region == *region
            }) {
                ctx.camera_cmd
                    .write(CameraCommand::Focus(transform.translation()));
            }
        }
        InspectorRowAction::Hardware(key) => {
            *ctx.selected = Selected::Hardware(key);
            clear_if_set(&mut ctx.selected_coils);
            clear_if_set(&mut ctx.focused_pair);
        }
        InspectorRowAction::CoilPair { a, b, selected: id } => {
            *ctx.selected = Selected::Coil(id.clone());
            set_many_if_changed(&mut ctx.selected_coils, [a.clone(), b.clone()]);
            ctx.focused.0 = None;
            set_pair_if_changed(&mut ctx.focused_pair, a.clone(), b.clone());
            if let Some(point) = ctx
                .pair_view
                .pair_between(a, b)
                .and_then(coil_pair_focus_point)
            {
                ctx.camera_cmd.write(CameraCommand::Focus(point));
            }
        }
    }
}

/// Hover affordance for clickable inspector rows — resting fill is transparent
/// (unlike [`HoverFill`] tool buttons, whose resting fill is `CONTROL_BG`).
fn on_inspector_row_hover_enter(
    ev: On<Pointer<Over>>,
    mut rows: Query<&mut BackgroundColor, With<InspectorRowAction>>,
) {
    if let Ok(mut bg) = rows.get_mut(ev.entity) {
        bg.0 = CONTROL_HOVER;
    }
}

fn on_inspector_row_hover_leave(
    ev: On<Pointer<Out>>,
    mut rows: Query<&mut BackgroundColor, With<InspectorRowAction>>,
) {
    if let Ok(mut bg) = rows.get_mut(ev.entity) {
        bg.0 = Color::NONE;
    }
}

/// One clickable `label …… status` inspector line; the focused violation row leads
/// with `▶` and the accent colour so it reads as "this is the marker you clicked /
/// stepped to" without relying on colour alone.
fn add_inspector_row(
    commands: &mut Commands,
    parent: Entity,
    label: &str,
    status: TargetRowStatus,
    is_focused: bool,
    action: InspectorRowAction,
) {
    let row = commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Row,
                justify_content: JustifyContent::SpaceBetween,
                align_items: AlignItems::Center,
                column_gap: px(7.0),
                padding: UiRect::axes(px(3.0), px(1.0)),
                border_radius: BorderRadius::all(px(4.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
            action,
        ))
        .insert(ChildOf(parent))
        .observe(on_inspector_row_click)
        .observe(on_inspector_row_hover_enter)
        .observe(on_inspector_row_hover_leave)
        .id();
    let label_text = if is_focused {
        format!("▶ {label}")
    } else {
        label.to_string()
    };
    commands
        .spawn((
            Text::new(label_text),
            TextFont {
                font_size: 10.5,
                ..default()
            },
            TextColor(if is_focused { ACCENT } else { TXT }),
        ))
        .insert(ChildOf(row));
    let (status_text, status_color) = target_status_text(status);
    commands
        .spawn((
            Text::new(status_text),
            TextFont {
                font_size: 10.5,
                ..default()
            },
            TextColor(status_color),
            // The status never shrinks — a too-long label wraps instead of the
            // gap figure splitting across lines.
            Node {
                flex_shrink: 0.0,
                ..default()
            },
        ))
        .insert(ChildOf(row));
}

/// A dim single-line note in place of rows (report pending, or nothing contacts
/// the selected hardware).
fn add_inspector_note(commands: &mut Commands, parent: Entity, note: &str) {
    commands
        .spawn((
            Text::new(note),
            TextFont {
                font_size: 10.5,
                ..default()
            },
            TextColor(DIM),
        ))
        .insert(ChildOf(parent));
}

/// The focused contact's individual points, indented under its inspector row: one
/// machine-coordinate line per extracted region (`① R … · φ … · Z …`, the focused
/// region in accent), or a single unnumbered witness line for a region-less
/// record. Each line is a small `Button`: clicking flies the camera to that point
/// and logs the line via `info!` (the no-dependency "copy" fallback).
fn add_contact_point_lines(
    commands: &mut Commands,
    parent: Entity,
    record: &HardwareTargetContact,
    focused_region: usize,
) {
    if record.regions.is_empty() {
        let Some(point) = contact_witness_midpoint(record) else {
            return;
        };
        let line = format_machine_coords(machine_coords(point));
        add_contact_point_line(commands, parent, point, line, true);
        return;
    }
    for (index, region) in record.regions.iter().enumerate() {
        let point = region.representative;
        let line = format!(
            "{} {}",
            region_glyph(index),
            format_machine_coords(machine_coords(point))
        );
        add_contact_point_line(commands, parent, point, line, index == focused_region);
    }
}

/// Ordinal glyph for a contact-region line: circled digits `①`–`⑨` for the first
/// nine regions, then a plain `10.`-style ordinal (regions per contact are
/// realistically single digits).
fn region_glyph(index: usize) -> String {
    char::from_u32(0x2460 + index as u32)
        .filter(|_| index < 9)
        .map(String::from)
        .unwrap_or_else(|| format!("{}.", index + 1))
}

/// One clickable contact-point line; the focused region reads in accent so "which
/// spot is the camera on" is answered without colour-matching markers.
fn add_contact_point_line(
    commands: &mut Commands,
    parent: Entity,
    point: [f32; 3],
    line: String,
    is_focused: bool,
) {
    commands
        .spawn((
            Button,
            Node {
                margin: UiRect::left(px(10.0)),
                padding: UiRect::axes(px(2.0), px(1.0)),
                border_radius: BorderRadius::all(px(4.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
            children![(
                Text::new(line.clone()),
                TextFont {
                    font_size: 10.5,
                    ..default()
                },
                TextColor(if is_focused { ACCENT } else { TXT }),
            )],
        ))
        .insert(ChildOf(parent))
        .observe(on_action_click(Action::FocusContactPoint { point, line }));
}

// --- Coil-pair matrix --------------------------------------------------------

#[derive(Component)]
struct CoilPairMatrixSection;

#[derive(Component)]
struct CoilPairMatrixList;

#[derive(Component)]
struct CoilPairMatrixHoverText;

#[derive(Component, Clone)]
struct MatrixPairCell {
    key: CoilPairKey,
}

fn add_coil_selection_controls(commands: &mut Commands, parent: Entity) {
    add_caption(commands, parent, "Coil selection");
    let row = commands
        .spawn(Node {
            width: percent(100.0),
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Wrap,
            column_gap: px(5.0),
            row_gap: px(5.0),
            margin: UiRect::bottom(px(4.0)),
            ..default()
        })
        .insert(ChildOf(parent))
        .id();
    add_compact_action_button(
        commands,
        row,
        "Bananas",
        Action::SelectCoilFamily(CoilFamily::Banana),
    );
    add_compact_action_button(
        commands,
        row,
        "Umbilics",
        Action::SelectCoilFamily(CoilFamily::Umbilic),
    );
    add_compact_action_button(commands, row, "Both", Action::SelectAllCoils);
    add_compact_action_button(commands, row, "Clear", Action::ClearSelectedCoils);
}

fn add_compact_action_button(commands: &mut Commands, parent: Entity, label: &str, action: Action) {
    commands
        .spawn((
            Button,
            Node {
                padding: UiRect::axes(px(6.0), px(4.0)),
                border: UiRect::all(px(1.0)),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                border_radius: BorderRadius::all(px(6.0)),
                ..default()
            },
            BackgroundColor(CONTROL_BG),
            BorderColor::all(LINE),
            children![(
                Text::new(label.to_string()),
                TextFont {
                    font_size: 10.5,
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

fn add_coil_pair_matrix(commands: &mut Commands, parent: Entity) {
    let section = commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                display: Display::None,
                margin: UiRect::bottom(px(5.0)),
                ..default()
            },
            CoilPairMatrixSection,
        ))
        .insert(ChildOf(parent))
        .id();
    add_caption(commands, section, "Coil-pair matrix");
    commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: px(3.0),
                ..default()
            },
            CoilPairMatrixList,
        ))
        .insert(ChildOf(section));
    commands
        .spawn((
            Text::new(""),
            TextFont {
                font_size: 10.5,
                ..default()
            },
            TextColor(DIM),
            Node {
                margin: UiRect::top(px(3.0)),
                ..default()
            },
            CoilPairMatrixHoverText,
        ))
        .insert(ChildOf(section));
}

#[derive(SystemParam)]
struct CoilPairMatrixInputs<'w> {
    selected_coils: Res<'w, SelectedCoils>,
    focused_pair: Res<'w, FocusedCoilPair>,
    hovered_pair: ResMut<'w, HoveredCoilPair>,
    pair_view: Res<'w, CoilPairView>,
    coils: Res<'w, Coils>,
}

#[derive(SystemParam)]
struct CoilPairMatrixNodes<'w, 's> {
    sections: Query<'w, 's, &'static mut Node, With<CoilPairMatrixSection>>,
    lists: Query<'w, 's, Entity, With<CoilPairMatrixList>>,
}

fn sync_coil_pair_matrix(
    mut commands: Commands,
    mut inputs: CoilPairMatrixInputs,
    mut nodes: CoilPairMatrixNodes,
) {
    if !inputs.selected_coils.is_changed()
        && !inputs.focused_pair.is_changed()
        && !inputs.pair_view.is_changed()
        && !inputs.coils.is_changed()
    {
        return;
    }
    let Ok(mut section) = nodes.sections.single_mut() else {
        return;
    };
    let Ok(list) = nodes.lists.single() else {
        return;
    };
    let ids = ordered_selected_coil_ids(&inputs.selected_coils, &inputs.coils);
    let desired = if ids.len() >= 2 {
        Display::Flex
    } else {
        Display::None
    };
    let display_changed = section.display != desired;
    if display_changed {
        section.display = desired;
    }
    if ids.len() < 2 {
        clear_if_set(&mut inputs.hovered_pair);
        if display_changed {
            commands.entity(list).despawn_related::<Children>();
        }
        return;
    }
    if inputs
        .hovered_pair
        .0
        .as_ref()
        .is_some_and(|key| !hover_key_available_for_matrix(key, &ids, &inputs.pair_view))
    {
        clear_if_set(&mut inputs.hovered_pair);
    }

    commands.entity(list).despawn_related::<Children>();
    add_matrix_header_row(&mut commands, list, &ids, &inputs.coils);
    for row_id in &ids {
        add_matrix_body_row(
            &mut commands,
            list,
            row_id,
            &ids,
            &inputs.coils,
            &inputs.pair_view,
            &inputs.focused_pair,
        );
    }
}

fn ordered_selected_coil_ids(selected: &SelectedCoils, coils: &Coils) -> Vec<String> {
    let mut ids: Vec<String> = selected
        .ids()
        .iter()
        .filter(|id| coils.0.get(id).is_some())
        .cloned()
        .collect();
    ids.sort_by(|a, b| {
        coil_family_rank(coil_family(coils, a))
            .cmp(&coil_family_rank(coil_family(coils, b)))
            .then_with(|| selected_order(selected, a).cmp(&selected_order(selected, b)))
            .then_with(|| a.cmp(b))
    });
    ids
}

fn selected_order(selected: &SelectedCoils, id: &str) -> usize {
    selected
        .ids()
        .iter()
        .position(|selected_id| selected_id == id)
        .unwrap_or(usize::MAX)
}

fn hover_key_available_for_matrix(
    key: &CoilPairKey,
    ids: &[String],
    pair_view: &CoilPairView,
) -> bool {
    ids.iter().any(|id| id == &key.a)
        && ids.iter().any(|id| id == &key.b)
        && pair_view.pair_between(&key.a, &key.b).is_some()
}

fn coil_family(coils: &Coils, id: &str) -> Option<CoilFamily> {
    coils.0.get(id).map(|coil| coil.family())
}

fn coil_family_rank(family: Option<CoilFamily>) -> u8 {
    match family {
        Some(CoilFamily::Banana) => 0,
        Some(CoilFamily::Umbilic) => 1,
        None => 2,
    }
}

fn add_matrix_header_row(commands: &mut Commands, parent: Entity, ids: &[String], coils: &Coils) {
    let row = matrix_row(commands, parent);
    matrix_label_cell(commands, row, "");
    for id in ids {
        let family = coil_family(coils, id).unwrap_or(CoilFamily::Banana);
        matrix_label_cell(
            commands,
            row,
            &format!("{} {}", family_glyph(family), middle_ellipsize(id, 4)),
        );
    }
}

fn add_matrix_body_row(
    commands: &mut Commands,
    parent: Entity,
    row_id: &str,
    ids: &[String],
    coils: &Coils,
    pair_view: &CoilPairView,
    focused_pair: &FocusedCoilPair,
) {
    let row = matrix_row(commands, parent);
    let family = coil_family(coils, row_id).unwrap_or(CoilFamily::Banana);
    matrix_label_cell(
        commands,
        row,
        &format!("{} {}", family_glyph(family), middle_ellipsize(row_id, 4)),
    );
    for col_id in ids {
        if col_id == row_id {
            matrix_static_cell(commands, row, "·", DIM);
            continue;
        }
        let Some(pair) = pair_view.pair_between(row_id, col_id) else {
            matrix_static_cell(commands, row, "?", DIM);
            continue;
        };
        let focused = pair_focused(focused_pair, row_id, col_id);
        matrix_pair_cell(commands, row, pair, focused);
    }
}

fn matrix_row(commands: &mut Commands, parent: Entity) -> Entity {
    commands
        .spawn(Node {
            width: percent(100.0),
            flex_direction: FlexDirection::Row,
            column_gap: px(2.0),
            align_items: AlignItems::Center,
            ..default()
        })
        .insert(ChildOf(parent))
        .id()
}

fn matrix_label_cell(commands: &mut Commands, parent: Entity, label: &str) {
    commands
        .spawn((
            Node {
                width: px(35.0),
                height: px(22.0),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                flex_shrink: 0.0,
                ..default()
            },
            children![(
                Text::new(label.to_string()),
                TextFont {
                    font_size: 9.0,
                    ..default()
                },
                TextColor(DIM),
            )],
        ))
        .insert(ChildOf(parent));
}

fn matrix_static_cell(commands: &mut Commands, parent: Entity, label: &str, color: Color) {
    commands
        .spawn((
            Node {
                width: px(22.0),
                height: px(22.0),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                flex_shrink: 0.0,
                ..default()
            },
            children![(
                Text::new(label.to_string()),
                TextFont {
                    font_size: 10.0,
                    ..default()
                },
                TextColor(color),
            )],
        ))
        .insert(ChildOf(parent));
}

fn matrix_pair_cell(commands: &mut Commands, parent: Entity, pair: &CoilPairRow, focused: bool) {
    let severity = coil_pair_severity(pair.severity);
    let status_color = if pair.cross_type {
        severity.color()
    } else {
        DIM
    };
    commands
        .spawn((
            Button,
            Node {
                width: px(22.0),
                height: px(22.0),
                border: UiRect::all(px(1.0)),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                flex_shrink: 0.0,
                border_radius: BorderRadius::all(px(4.0)),
                ..default()
            },
            BackgroundColor(if focused { CONTROL_HOVER } else { CONTROL_BG }),
            BorderColor::all(if focused { ACCENT } else { LINE }),
            children![(
                Text::new(severity.glyph()),
                TextFont {
                    font_size: 10.0,
                    ..default()
                },
                TextColor(status_color),
            )],
            HoverFill,
            MatrixPairCell { key: pair.key() },
        ))
        .insert(ChildOf(parent))
        .observe(on_action_click(Action::FocusCoilPair {
            a: pair.a.clone(),
            b: pair.b.clone(),
        }))
        .observe(on_matrix_pair_hover_enter)
        .observe(on_matrix_pair_hover_leave)
        .observe(on_hover_enter)
        .observe(on_hover_leave);
}

fn pair_focused(focused_pair: &FocusedCoilPair, a: &str, b: &str) -> bool {
    focused_pair.0.as_ref().is_some_and(|key| key.matches(a, b))
}

fn on_matrix_pair_hover_enter(
    ev: On<Pointer<Over>>,
    cells: Query<&MatrixPairCell>,
    mut hovered_pair: ResMut<HoveredCoilPair>,
) {
    if let Ok(cell) = cells.get(ev.entity) {
        hovered_pair.0 = Some(cell.key.clone());
    }
}

fn on_matrix_pair_hover_leave(
    ev: On<Pointer<Out>>,
    cells: Query<&MatrixPairCell>,
    mut hovered_pair: ResMut<HoveredCoilPair>,
) {
    if let Ok(cell) = cells.get(ev.entity) {
        if hovered_pair.0.as_ref() == Some(&cell.key) {
            clear_if_set(&mut hovered_pair);
        }
    }
}

fn sync_coil_pair_hover_text(
    hovered_pair: Res<HoveredCoilPair>,
    pair_view: Res<CoilPairView>,
    mut texts: Query<&mut Text, With<CoilPairMatrixHoverText>>,
) {
    if !hovered_pair.is_changed() && !pair_view.is_changed() {
        return;
    }
    let Ok(mut text) = texts.single_mut() else {
        return;
    };
    let Some(key) = hovered_pair.0.as_ref() else {
        if !text.0.is_empty() {
            text.0.clear();
        }
        return;
    };
    let Some(row) = pair_view.pair_between(&key.a, &key.b) else {
        if !text.0.is_empty() {
            text.0.clear();
        }
        return;
    };
    let (status, _) = coil_pair_status_text(row);
    let label = format!(
        "{} ⇄ {}  {status}",
        middle_ellipsize(&row.a, 10),
        middle_ellipsize(&row.b, 10),
    );
    if text.0 != label {
        text.0 = label;
    }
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

/// The resources + query a click handler may write. Bundled into one `SystemParam`
/// so the observer closure stays within the argument budget and `apply_action`
/// takes a single context. Only machine-group visibility is mutated here; loaded
/// design visibility is derived from the design's `visible` flag by `csv_load`'s
/// `sync_design_entity_visibility`, so the toggle only flips that flag.
#[derive(bevy::ecs::system::SystemParam)]
struct ClickCtx<'w, 's> {
    view: ResMut<'w, ViewMode>,
    color: ResMut<'w, ColorMode>,
    cutaway: ResMut<'w, CutawayState>,
    shell_layout: ResMut<'w, ShellLayout>,
    camera_cmd: MessageWriter<'w, CameraCommand>,
    app_params: ResMut<'w, AppParams>,
    coils: ResMut<'w, Coils>,
    selected: ResMut<'w, Selected>,
    focused_violation: ResMut<'w, FocusedViolation>,
    selected_coils: ResMut<'w, SelectedCoils>,
    focused_pair: ResMut<'w, FocusedCoilPair>,
    hovered_pair: ResMut<'w, HoveredCoilPair>,
    pair_view: Res<'w, CoilPairView>,
    loaded_jsons: ResMut<'w, LoadedJsonDesigns>,
    violation_filter: ResMut<'w, ViolationFilter>,
    orientation_aids: ResMut<'w, OrientationAids>,
    dim_non_overlapping: ResMut<'w, DimNonOverlapping>,
    controls_overlay: ResMut<'w, ControlsOverlayVisible>,
    move_coil_mode: ResMut<'w, MoveCoilMode>,
    provenance: ResMut<'w, ProvenanceVisible>,
    expanded_targets: ResMut<'w, ExpandedViolationTargets>,
    expanded_designs: ResMut<'w, ExpandedDesigns>,
    hardware: Res<'w, HardwareContacts>,
    design_load: MessageWriter<'w, OpenDesignDialogRequest>,
    remove_design: MessageWriter<'w, RemoveDesignRequest>,
    coils_changed: MessageWriter<'w, CoilsChanged>,
    visibility: MachineVisibilityQuery<'w, 's>,
}

/// Build a click observer that applies `action`. A factory keeps every clickable
/// widget routed through the one `apply_action` path (SSOT) while still carrying the
/// per-widget action by value. The action is cloned per click because `Fn` only
/// borrows its captures and `Action` is no longer `Copy` (it carries owned strings).
fn on_action_click(action: Action) -> impl Fn(On<Pointer<Click>>, ClickCtx) {
    move |mut ev, mut ctx| {
        ev.propagate(false);
        apply_action(action.clone(), &mut ctx);
    }
}

/// Apply a control `Action` to the world. Centralises every click effect so the
/// per-button observers stay one-liners and the resource writes live in one place.
fn apply_action(action: Action, ctx: &mut ClickCtx) {
    match action {
        // `set_if_neq`/the explicit equality check below skip the write entirely
        // when the value already matches, so re-clicking an already-active segmented
        // option (view/colour/cutaway-mode/shell-layout) does not mark the resource
        // changed — old unconditional assignment did, which rescheduled the
        // swept-solid audit (scene.rs) on every re-click, not just real changes.
        Action::SetView(v) => {
            ctx.view.set_if_neq(v);
        }
        Action::SetColor(c) => {
            ctx.color.set_if_neq(c);
        }
        Action::SetCutaway(mode) => {
            if ctx.cutaway.mode != mode {
                ctx.cutaway.mode = mode;
            }
        }
        Action::SetShellLayout(layout) => {
            ctx.shell_layout.set_if_neq(layout);
        }
        Action::ToggleGroup(group) => {
            for (tag, mut vis) in ctx.visibility.iter_mut() {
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
        Action::ToggleDimNonOverlapping => ctx.dim_non_overlapping.0 = !ctx.dim_non_overlapping.0,
        Action::ToggleControls => ctx.controls_overlay.0 = !ctx.controls_overlay.0,
        Action::ToggleMoveCoil => ctx.move_coil_mode.toggle(),
        Action::ToggleProvenance => ctx.provenance.0 = !ctx.provenance.0,
        // Flip one design/target row's open-state; `sync_loaded_design_list`
        // rebuilds the rows because it gates on `ExpandedViolationTargets` changing.
        Action::ToggleViolationTarget {
            design_id,
            target_key,
        } => ctx.expanded_targets.toggle(design_id, target_key),
        // Flip one design's whole-tree open-state; `sync_loaded_design_list` rebuilds
        // the list because it gates on `ExpandedDesigns` changing.
        Action::ToggleDesignExpanded(id) => ctx.expanded_designs.toggle(id),
        Action::FocusContactPoint { point, line } => {
            ctx.camera_cmd
                .write(CameraCommand::Focus(zup_to_render(point)));
            bevy::log::info!("{line}");
        }
        Action::SelectCoilFamily(family) => {
            let ids = coil_ids_matching(&ctx.coils, |coil_family| coil_family == family);
            select_coil_ids(ctx, ids);
        }
        Action::SelectAllCoils => {
            let ids = coil_ids_matching(&ctx.coils, |_| true);
            select_coil_ids(ctx, ids);
        }
        Action::ClearSelectedCoils => {
            clear_if_set(&mut ctx.selected_coils);
            clear_if_set(&mut ctx.focused_pair);
            clear_if_set(&mut ctx.hovered_pair);
            ctx.focused_violation.0 = None;
            *ctx.selected = Selected::None;
        }
        Action::FocusCoilPair { a, b } => {
            set_many_if_changed(&mut ctx.selected_coils, [a.clone(), b.clone()]);
            set_pair_if_changed(&mut ctx.focused_pair, a.clone(), b.clone());
            clear_if_set(&mut ctx.hovered_pair);
            ctx.focused_violation.0 = None;
            *ctx.selected = Selected::Coil(a.clone());
            if let Some(point) = ctx
                .pair_view
                .pair_between(&a, &b)
                .and_then(coil_pair_focus_point)
            {
                ctx.camera_cmd.write(CameraCommand::Focus(point));
            }
        }
        Action::UnfocusCoilPair => {
            clear_if_set(&mut ctx.selected_coils);
            clear_if_set(&mut ctx.focused_pair);
            clear_if_set(&mut ctx.hovered_pair);
            ctx.focused_violation.0 = None;
            *ctx.selected = Selected::None;
            ctx.camera_cmd.write(CameraCommand::Reset);
        }
        Action::FocusDesignViolation(id) => {
            if let Some(target) = focus_point_for_design(&ctx.hardware, id) {
                ctx.camera_cmd.write(CameraCommand::Focus(target));
            }
        }
        Action::ToggleLoadedDesign(id) => {
            // Flip only the design's `visible` flag; its overlays' `Visibility` follows
            // via `sync_design_entity_visibility`, and the coil set is rebuilt from the
            // visible designs. An unknown id is a no-op.
            if ctx.loaded_jsons.toggle_visible(id).is_none() {
                return;
            }
            apply_visible_dataset(
                &ctx.loaded_jsons,
                &mut ctx.app_params,
                &mut ctx.coils,
                &mut ctx.coils_changed,
            );
        }
        Action::SoloLoadedDesign(id) => {
            // Collect only the designs whose `visible` flag must actually flip, so an
            // already-solo design never calls `set_visible` at all — a call marks
            // `LoadedJsonDesigns` changed via `ResMut`'s `DerefMut` regardless of
            // whether the write is a logical no-op, which would otherwise rebuild the
            // design list (`sync_loaded_design_list`) on a click that changed nothing.
            let flips: Vec<(LoadedDesignId, bool)> = ctx
                .loaded_jsons
                .designs
                .iter()
                .filter_map(|design| {
                    let visible = design.id == id;
                    (design.visible != visible).then_some((design.id, visible))
                })
                .collect();
            if flips.is_empty() {
                return;
            }
            for (design_id, visible) in flips {
                ctx.loaded_jsons.set_visible(design_id, visible);
            }
            apply_visible_dataset(
                &ctx.loaded_jsons,
                &mut ctx.app_params,
                &mut ctx.coils,
                &mut ctx.coils_changed,
            );
        }
        Action::ToggleFluxSurface {
            design_id,
            surface_index,
        } => {
            let _ = ctx
                .loaded_jsons
                .toggle_flux_surface_visible(design_id, surface_index);
        }
        Action::RemoveLoadedDesign(id) => {
            ctx.remove_design.write(RemoveDesignRequest(id));
        }
    }
}

fn coil_ids_matching(coils: &Coils, keep: impl Fn(CoilFamily) -> bool) -> Vec<String> {
    coils
        .0
        .iter()
        .filter(|coil| keep(coil.family()))
        .map(|coil| coil.id.clone())
        .collect()
}

fn select_coil_ids(ctx: &mut ClickCtx, ids: Vec<String>) {
    set_many_if_changed(&mut ctx.selected_coils, ids);
    clear_if_set(&mut ctx.focused_pair);
    clear_if_set(&mut ctx.hovered_pair);
    ctx.focused_violation.0 = None;
    *ctx.selected = ctx
        .selected_coils
        .ids()
        .first()
        .map(|id| Selected::Coil(id.clone()))
        .unwrap_or_default();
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

/// Cylindrical machine coordinates `(R metres, φ degrees, Z metres)` of a point in
/// the report's physical z-up metre frame: `R = √(x²+y²)`, `φ = atan2(y, x)`,
/// `Z = z`. φ is in `(−180°, 180]` (the `atan2` range) — this sign convention is
/// **pending confirmation against the HBT-EP bench convention** (Open Questions in
/// the implementation plan); only the formatting changes if the group uses `0–360°`.
fn machine_coords(point: [f32; 3]) -> (f32, f32, f32) {
    let r = point[0].hypot(point[1]);
    let phi_deg = point[1].atan2(point[0]).to_degrees();
    (r, phi_deg, point[2])
}

/// The one-line machine-coordinate readout, e.g. `R 0.920 m · φ 134.2° · Z +0.180 m`
/// — R/Z to mm precision, φ to a tenth of a degree, Z signed so an above/below-mid
/// contact reads at a glance. Pure so the format is unit-tested.
fn format_machine_coords(coords: (f32, f32, f32)) -> String {
    let (r, phi_deg, z) = coords;
    format!("R {r:.3} m · φ {phi_deg:.1}° · Z {z:+.3} m")
}

/// The recorded coil↔target contact for one `(coil, target key)`, or `None` when
/// the report has no such record. The witness source for the focused coordinate
/// readout and the region lookup behind row-level focus.
fn contact_record<'a>(
    violations: &'a [HardwareViolation],
    coil_id: &str,
    target_key: &str,
) -> Option<&'a HardwareTargetContact> {
    violations
        .iter()
        .find(|violation| violation.coil == coil_id)?
        .targets
        .iter()
        .find(|target| target.target_key == target_key)
}

/// Index of a record's deepest contact region, `0` when it carries no regions —
/// the region a row-level focus lands on (the worst spot of that contact).
fn deepest_region_index(record: &HardwareTargetContact) -> usize {
    record
        .regions
        .iter()
        .enumerate()
        .max_by(|a, b| {
            a.1.deepest_mm
                .unwrap_or(f32::NEG_INFINITY)
                .total_cmp(&b.1.deepest_mm.unwrap_or(f32::NEG_INFINITY))
        })
        .map(|(index, _)| index)
        .unwrap_or(0)
}

/// The physical-frame (z-up metre) location of one recorded contact: the midpoint of
/// its witness — the `marker` projection if present, else the closest-points
/// `contact.witness`. `None` when neither witness exists (no point to report). Read
/// straight from the report so the coordinate readout never depends on the
/// render-frame marker transform (which would report rotated coordinates).
fn contact_witness_midpoint(record: &HardwareTargetContact) -> Option<[f32; 3]> {
    let witness = record.marker.or(record.contact.witness)?;
    Some([
        (witness.on_a[0] + witness.on_b[0]) * 0.5,
        (witness.on_a[1] + witness.on_b[1]) * 0.5,
        (witness.on_a[2] + witness.on_b[2]) * 0.5,
    ])
}

/// Slider press: jump the value to the click position (HTML range click-to-set).
/// The slider's `SliderKind` lives on the track entity alongside its cursor data.
fn on_slider_press(
    ev: On<Pointer<Press>>,
    sliders: Query<(&RelativeCursorPosition, &SliderKind)>,
    cutaway: ResMut<CutawayState>,
    alpha: ResMut<VesselAlpha>,
    loaded_jsons: ResMut<LoadedJsonDesigns>,
) {
    if let Ok((rel, kind)) = sliders.get(ev.entity) {
        set_slider(*kind, rel, cutaway, alpha, loaded_jsons);
    }
}

/// Slider drag: continuously track the cursor's normalised X within the track.
fn on_slider_drag(
    ev: On<Pointer<Drag>>,
    sliders: Query<(&RelativeCursorPosition, &SliderKind)>,
    cutaway: ResMut<CutawayState>,
    alpha: ResMut<VesselAlpha>,
    loaded_jsons: ResMut<LoadedJsonDesigns>,
) {
    if let Ok((rel, kind)) = sliders.get(ev.entity) {
        set_slider(*kind, rel, cutaway, alpha, loaded_jsons);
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
    mut loaded_jsons: ResMut<LoadedJsonDesigns>,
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
        SliderKind::FluxSurfaceOpacity {
            design_id,
            surface_index,
        } => {
            // `Pointer<Drag>` fires every held frame, not only on cursor movement, so
            // an unconditional write DerefMuts `LoadedJsonDesigns` (and the
            // `persist_session` write that follows) once per frame even while the
            // slider is parked. What is stored is the CLAMPED value, so the comparison
            // has to clamp too — through `state::clamped_flux_opacity`, the clamp's
            // one owner, never by restating its bounds here. Comparing the raw value
            // instead missed the whole of [0, 0.02) and (0.95, 1], which is exactly
            // where an ordinary drag-past-the-end of the track parks the cursor.
            // `flux_surface_control` takes `&self`, so reading it here derefs
            // immutably and marks nothing changed.
            let clamped = crate::state::clamped_flux_opacity(f64::from(value)) as f32;
            let unchanged = loaded_jsons
                .flux_surface_control(design_id, surface_index)
                .is_some_and(|control| control.opacity == clamped);
            if !unchanged {
                loaded_jsons.set_flux_surface_opacity(design_id, surface_index, value);
            }
        }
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
    shell_layout: Res<ShellLayout>,
    mut q: Query<(&SegmentOf, &mut BackgroundColor, &mut BorderColor)>,
) {
    for (seg, mut bg, mut border) in q.iter_mut() {
        let active = match &seg.0 {
            Action::SetView(v) => *view == *v,
            Action::SetColor(c) => *color == *c,
            Action::SetCutaway(m) => cutaway.mode == *m,
            Action::SetShellLayout(layout) => *shell_layout == *layout,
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
    loaded_jsons: Res<LoadedJsonDesigns>,
    mut fills: Query<(&SliderFill, &mut Node)>,
) {
    for (fill, mut node) in fills.iter_mut() {
        let value = match fill.0 {
            SliderKind::VesselAlpha => alpha.0,
            SliderKind::CutawayPosition => cutaway.position,
            SliderKind::FluxSurfaceOpacity {
                design_id,
                surface_index,
            } => loaded_jsons
                .flux_surface_control(design_id, surface_index)
                .map(|surface| surface.opacity)
                .unwrap_or(0.0),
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
/// two original `#banner` conditions): load errors/warnings first, then TF over
/// the 80 kA hardware limit, then a stale-run notice, else hidden.
fn update_warning_banner(
    params: Res<AppParams>,
    load_status: Res<DesignLoadStatus>,
    mut banner: Query<(&mut Text, &mut Node), With<WarningBanner>>,
) {
    if !params.is_changed() && !load_status.is_changed() {
        return;
    }
    let message = match load_status.severity {
        DesignLoadSeverity::Error | DesignLoadSeverity::Warning => load_status
            .message
            .as_ref()
            .map(|message| format!("! {message}")),
        DesignLoadSeverity::Info => None,
    };
    let message = if message.is_some() {
        message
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
    mut labels: Query<(&ViolationToggleLabel, &mut Text)>,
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
    for (label, mut text) in labels.iter_mut() {
        let wanted = label.0.contextual_label(&filter);
        if text.0 != wanted {
            text.0 = wanted.to_string();
        }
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

/// Mirror the "Dim non-overlapping coils" checkbox glyph to [`DimNonOverlapping`]
/// (shown when on).
fn sync_dim_overlap_checkbox(
    dim: Res<DimNonOverlapping>,
    mut glyphs: Query<&mut Node, With<DimOverlapCheckGlyph>>,
) {
    if !dim.is_changed() {
        return;
    }
    for mut node in glyphs.iter_mut() {
        node.display = glyph_display(dim.0);
    }
}

/// The HARDWARE VIOLATIONS panel's two open-state resources, bundled into one
/// [`SystemParam`] so [`sync_loaded_design_list`] stays within Bevy's system-arg
/// budget (mirrors the [`ClickCtx`] bundling idiom). `targets` keys the per-coil
/// breakdown by `(design, target)`; `designs` keys whole-tree collapse by design.
#[derive(SystemParam)]
struct PanelExpandState<'w> {
    targets: Res<'w, ExpandedViolationTargets>,
    designs: Res<'w, ExpandedDesigns>,
}

/// Show or hide the coincident-designs warning above the design rows. The viewer
/// draws stacked coil packs exactly as it draws any other — no depth bias, no pack
/// suppression — so the only cue that one design is hidden behind another is this
/// line; it is deliberately a notice rather than a silent render fix.
fn sync_coincident_designs_warning(
    coincident: Res<CoincidentVisibleDesigns>,
    loaded_jsons: Res<LoadedJsonDesigns>,
    mut warnings: Query<(&mut Text, &mut Node), With<CoincidentDesignsWarning>>,
) {
    if !coincident.is_changed() && !loaded_jsons.is_changed() {
        return;
    }
    let message = coincident_designs_warning_text(&coincident.0, &loaded_jsons);
    let desired_display = match message {
        Some(_) => Display::Flex,
        None => Display::None,
    };
    for (mut text, mut node) in warnings.iter_mut() {
        if let Some(message) = &message {
            if text.0 != *message {
                text.0 = message.clone();
            }
        }
        if node.display != desired_display {
            node.display = desired_display;
        }
    }
}

/// The coincident-designs warning text, or `None` when no two visible designs share
/// a centerline. One line per design pair, each naming both designs as their rows
/// name them, how many of their coils are stacked, and the way out. Pairs whose
/// designs are no longer loaded are dropped rather than named by a bare id.
fn coincident_designs_warning_text(
    pairs: &[CoincidentDesignPair],
    loaded_jsons: &LoadedJsonDesigns,
) -> Option<String> {
    let name_of = |id: LoadedDesignId| {
        loaded_jsons
            .designs
            .iter()
            .find(|design| design.id == id)
            .map(|design| middle_ellipsize(&design.info.source_name, ROW_FILENAME_MAX_CHARS))
    };
    let lines: Vec<String> = pairs
        .iter()
        .filter_map(|pair| {
            let mut name_a = name_of(pair.design_a)?;
            let mut name_b = name_of(pair.design_b)?;
            if name_a == name_b {
                // Identical display names — the motivating case is a raw file next
                // to its own .viewer.json sidecar, whose label is its declared
                // source. Tag each with the jsonN prefix its coils already carry.
                name_a = format!(
                    "{name_a} ({})",
                    crate::state::scene_design_prefix(pair.design_a)
                );
                name_b = format!(
                    "{name_b} ({})",
                    crate::state::scene_design_prefix(pair.design_b)
                );
            }
            let plural = if pair.coil_count == 1 { "" } else { "s" };
            Some(format!(
                "⚠ {} coincident coil{plural}: {name_a} and {name_b} draw on top of \
                 each other — Solo one to compare.",
                pair.coil_count
            ))
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn sync_loaded_design_list(
    mut commands: Commands,
    loaded_jsons: Res<LoadedJsonDesigns>,
    hardware: Res<HardwareContacts>,
    status: Res<ReportComputeStatus>,
    filter: Res<ViolationFilter>,
    expand: PanelExpandState,
    lists: Query<Entity, With<LoadedDesignList>>,
) {
    // Rebuild on design changes, when the contact report lands/clears (so each
    // row's badge stays live with the async check), and when a design or a target
    // row is expanded/collapsed (both open-states live in resources, not the rows).
    if !loaded_jsons.is_changed()
        && !hardware.is_changed()
        && !status.is_changed()
        && !filter.is_changed()
        && !expand.targets.is_changed()
        && !expand.designs.is_changed()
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
    // Default: rows stay in load order (oldest-first, or newest-first when toggled),
    // independent of severity or visibility — so a row never moves when its checkbox
    // is toggled, when it is selected, or when the async report lands. Opt into
    // `worst_violation_first` to surface the part needing attention at the top.
    for design in order_designs_for_list(
        &loaded_jsons.designs,
        &hardware,
        filter.worst_violation_first,
        filter.newest_loaded_first,
    ) {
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
                .then(|| design_target_rows(&hardware, design.id))
                .flatten()
                .unwrap_or_default(),
            &hardware,
            DesignRowExpansion {
                design_expanded: expand.designs.is_expanded(design.id),
                targets: &expand.targets,
            },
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

/// The loaded designs ordered for the panel list. Two independent controls:
///
/// - `worst_violation_first` off (default): pure load order. The order depends only on
///   load order — never on a design's violation severity or visibility — so a row never
///   moves when its checkbox is toggled, when it is selected, or when the async contact
///   report lands.
/// - `worst_violation_first` on: severity-first (hits above near-misses above clears,
///   `Checking` then `Hidden` last) so the part needing attention surfaces at the top,
///   with load order breaking ties among equal-severity designs.
///
/// `newest_loaded_first` is the load-order direction either way: `false` is
/// oldest-loaded first, `true` newest-loaded first. Design ids increase monotonically
/// with load order ([`LoadedJsonDesigns::add`]), so they ARE the load order. Pure over
/// the designs + the latest report so the ordering is unit-tested without a `World`.
/// Returns references in the new order — the underlying [`LoadedJsonDesigns`] is
/// untouched.
fn order_designs_for_list<'a>(
    designs: &'a [LoadedJsonDesign],
    hardware: &HardwareContacts,
    worst_violation_first: bool,
    newest_loaded_first: bool,
) -> Vec<&'a LoadedJsonDesign> {
    // Both arms ultimately break ties on `id`, which [`LoadedJsonDesigns::add`] assigns
    // from a monotonic, never-reused counter. Ids are therefore unique, so the order is
    // uniquely determined independent of `sort_by` stability. The determinism rests on
    // that invariant living in `add` — if ids ever became reusable, this order would
    // silently turn stability-dependent.
    if !worst_violation_first {
        let mut ordered: Vec<&LoadedJsonDesign> = designs.iter().collect();
        ordered.sort_by(|a, b| load_order(&a.id, &b.id, newest_loaded_first));
        return ordered;
    }
    // Decorate each design with its severity rank once — the summary lookup is the
    // costly part — then order by rank descending with load order breaking ties.
    let mut ranked: Vec<(u8, &LoadedJsonDesign)> = designs
        .iter()
        .map(|design| {
            let summary = design
                .visible
                .then(|| design_violation_summary(hardware, design.id))
                .flatten();
            (
                design_sort_rank(design_badge(design.visible, summary)),
                design,
            )
        })
        .collect();
    ranked.sort_by(|(rank_a, a), (rank_b, b)| {
        rank_b
            .cmp(rank_a)
            .then_with(|| load_order(&a.id, &b.id, newest_loaded_first))
    });
    ranked.into_iter().map(|(_, design)| design).collect()
}

/// Compare two design ids by load order: ascending (oldest-loaded first) unless
/// `newest_loaded_first`, which descends it (newest-loaded first). Shared by both
/// list orderings so the load-order direction can never drift between them.
fn load_order(
    a: &LoadedDesignId,
    b: &LoadedDesignId,
    newest_loaded_first: bool,
) -> std::cmp::Ordering {
    let ascending = a.cmp(b);
    if newest_loaded_first {
        ascending.reverse()
    } else {
        ascending
    }
}

/// Worst-first rank of a design's list badge: `Hit` (4) is worst, `Hidden` (0) is
/// last. Drives the worst-violation-first arm of [`order_designs_for_list`]; the coil
/// counts inside `Hit`/`Near` don't affect the rank (same-severity designs keep load
/// order).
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

/// One aggregated `label …… status` row in a design's panel entry: the worst
/// state any of the design's coils is in against one hardware target, with the
/// number of coils at that state. A target with both hits and near misses shows
/// the hit side only — the per-coil split is reached by expanding the row. The
/// `target_key` is the report key, used to key [`ExpandedViolationTargets`] and to
/// look the per-coil records back up in [`design_coil_rows`].
struct DesignTargetRow {
    target_key: String,
    label: String,
    status: TargetRowStatus,
    coils: usize,
}

/// Every hardware target the design's coils violate, worst-first (hits with the
/// most coils first, then near misses tightest-first) — the panel's answer to
/// "what does this design touch", which a single worst-target line cannot give.
/// `None` while no report has been computed; empty when the design is clear.
fn design_target_rows(
    hardware: &HardwareContacts,
    design_id: LoadedDesignId,
) -> Option<Vec<DesignTargetRow>> {
    let contacts = hardware.0.as_ref()?;
    // Group the design's coil↔target records by target, keeping first-seen target
    // order (the report follows the static-hardware inventory, and the list is
    // single digits long — a map would only buy nondeterminism).
    let mut grouped: Vec<(&str, Vec<&HardwareTargetContact>)> = Vec::new();
    let records = contacts
        .iter()
        .filter(|contact| crate::state::design_id_of_scene_coil(&contact.coil) == Some(design_id))
        .flat_map(|contact| contact.targets.iter());
    for record in records {
        match grouped
            .iter_mut()
            .find(|(key, _)| *key == record.target_key)
        {
            Some((_, group)) => group.push(record),
            None => grouped.push((&record.target_key, vec![record])),
        }
    }
    let mut rows: Vec<DesignTargetRow> = grouped
        .into_iter()
        .filter_map(|(_, group)| design_target_row(&group))
        .collect();
    rows.sort_by(|a, b| target_row_order(a.status, b.status).then(b.coils.cmp(&a.coils)));
    Some(rows)
}

/// Collapse one target's per-coil records into its panel row. Hits dominate: any
/// overlapping coil makes a hit row counting the overlapping coils, carrying the
/// deepest penetration across them; otherwise the near row carries the tightest
/// gap over the near-miss coils. `None` when no record is a hit or a near miss
/// (nothing to report for this target).
fn design_target_row(group: &[&HardwareTargetContact]) -> Option<DesignTargetRow> {
    let first = group.first()?;
    let target_key = first.target_key.clone();
    let label = first.target_label.clone();
    let hit_coils = group
        .iter()
        .filter(|record| record.severity() == HardwareSeverity::Hit)
        .count();
    if hit_coils > 0 {
        let deepest_mm = group
            .iter()
            .filter_map(|record| record.deepest_mm())
            .reduce(f32::max);
        return Some(DesignTargetRow {
            target_key,
            label,
            status: TargetRowStatus::Hit {
                depth_mm: deepest_mm,
                // Convexity is the target's, identical across the group's records, so
                // any record answers it; a depth that exists on a non-convex target
                // is a lower bound.
                lower_bound: deepest_mm.is_some() && !first.target_convex,
            },
            coils: hit_coils,
        });
    }
    let near_gaps: Vec<f32> = group
        .iter()
        .filter(|record| record.severity() == HardwareSeverity::Near)
        .map(|record| record.contact.gap_mm)
        .collect();
    let tightest = near_gaps.iter().copied().reduce(f32::min)?;
    Some(DesignTargetRow {
        target_key,
        label,
        status: TargetRowStatus::Near(tightest),
        coils: near_gaps.len(),
    })
}

/// Max characters of a coil id shown in an expanded child row before it is
/// middle-ellipsized — a touch tighter than the inspector's budget because a child
/// row sits one indent step deeper inside the 236 px panel and still carries a
/// status badge to its right.
const COIL_CHILD_ROW_MAX_CHARS: usize = 20;

/// The per-coil contacts behind one design/target panel row, worst-first (hits,
/// then near misses tightest-first) — the rows spawned when the user expands the
/// target. Returns `(scene coil id, status)` pairs; clears are absent (a clear coil
/// is not a contact) and other designs' coils are excluded by the same scene-id
/// filter [`design_target_rows`] groups on. Pure over the report so the ordering and
/// the design scoping are unit-tested without a `World`.
fn design_coil_rows(
    hardware: &HardwareContacts,
    design_id: LoadedDesignId,
    target_key: &str,
) -> Vec<(String, TargetRowStatus)> {
    let Some(contacts) = hardware.0.as_ref() else {
        return Vec::new();
    };
    let mut rows: Vec<(String, TargetRowStatus)> = contacts
        .iter()
        .filter(|contact| crate::state::design_id_of_scene_coil(&contact.coil) == Some(design_id))
        .filter_map(|contact| {
            contact
                .targets
                .iter()
                .find(|target| target.target_key == target_key)
                .map(row_status)
                .filter(|status| *status != TargetRowStatus::Clear)
                .map(|status| (contact.coil.clone(), status))
        })
        .collect();
    rows.sort_by(|a, b| target_row_order(a.1, b.1));
    rows
}

/// Status text + colour for one design-panel target row: the inspector's status
/// vocabulary ([`target_status_text`]) with a `×N` coil-count multiplier when
/// more than one of the design's coils is at that status.
fn design_target_status_text(status: TargetRowStatus, coils: usize) -> (String, Color) {
    target_status_text_with_count(status, coils)
}

/// Width (px) of the per-design disclosure-triangle slot at the head of each
/// HARDWARE VIOLATIONS row. The `▸`/`▾` glyph and the blank spacer under tree-less
/// designs share this width so every filename starts on the same left edge. Kept
/// narrower than the 13 px visibility checkbox so the triangle reads as a small
/// disclosure indicator, not a second box.
const DESIGN_CHEVRON_W: f32 = 12.0;

/// Gap (px) between the disclosure triangle and the visibility checkbox in a design
/// header — also the extra indent the badge line and per-target tree get past the
/// triangle slot, so the tree reads as one level under its file.
const DESIGN_HEADER_GAP: f32 = 4.0;

/// The open-state a single design row reads while it builds: whether THIS design's
/// tree is expanded at all, and (when it is) the per-`(design, target)` set that
/// drives each target row's own chevron. Bundled into one argument so
/// [`add_loaded_design_row`] stays within the function-arg budget.
struct DesignRowExpansion<'a> {
    design_expanded: bool,
    targets: &'a ExpandedViolationTargets,
}

fn add_loaded_design_row(
    commands: &mut Commands,
    parent: Entity,
    design: &LoadedJsonDesign,
    badge: DesignBadge,
    target_rows: Vec<DesignTargetRow>,
    hardware: &HardwareContacts,
    expansion: DesignRowExpansion,
) {
    let checked = design.visible;
    let label = loaded_design_row_label(design);
    // A design only gets a working disclosure chevron when it has a tree to reveal;
    // clear/checking/hidden designs get a blank slot of the same width for alignment.
    let has_tree = !target_rows.is_empty() || !design.flux_surfaces.is_empty();
    let entry = commands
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
            // Header line: [disclosure chevron] [checkbox] [filename] [Solo] [Remove].
            // Only the checkbox `Button` carries the `ToggleLoadedDesign` observer —
            // the filename is a plain, non-toggling label sitting beside it, since a
            // combined checkbox+filename button previously made clicking the filename
            // (the natural "select this design" gesture) silently hide/show it. All
            // five are siblings, so each click routes only to its own observer.
            p.spawn(Node {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(DESIGN_HEADER_GAP),
                ..default()
            })
            .with_children(|header| {
                add_design_disclosure(header, design.id, has_tree, expansion.design_expanded);
                header
                    .spawn(Node {
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        column_gap: px(7.0),
                        padding: UiRect::all(px(1.0)),
                        ..default()
                    })
                    .with_children(|b| {
                        b.spawn((
                            Button,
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
                        .observe(on_action_click(Action::ToggleLoadedDesign(design.id)))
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
                // Spacer pushes Solo + Remove to the row's right edge, set apart from
                // the visibility checkbox so "remove from the list"/"show only this
                // one" read as distinct from "hide its geometry".
                header.spawn(Node {
                    flex_grow: 1.0,
                    flex_basis: px(8.0),
                    ..default()
                });
                header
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
                            Text::new("Solo"),
                            TextFont {
                                font_size: 10.5,
                                ..default()
                            },
                            TextColor(DIM),
                        )],
                    ))
                    .observe(on_action_click(Action::SoloLoadedDesign(design.id)));
                header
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
                            Text::new("Remove"),
                            TextFont {
                                font_size: 10.5,
                                ..default()
                            },
                            TextColor(DIM),
                        )],
                    ))
                    .observe(on_action_click(Action::RemoveLoadedDesign(design.id)));
            });
            // Summary badge line — stays visible even when the tree is collapsed, so a
            // collapsed file still shows its worst-case verdict. Indented past the
            // chevron slot so it sits under the filename.
            p.spawn(Node {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(7.0),
                margin: UiRect::left(px(DESIGN_CHEVRON_W + DESIGN_HEADER_GAP)),
                ..default()
            })
            .with_children(|status| {
                add_badge_text(status, badge);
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
        })
        .id();
    // Collapsed (the default) or nothing to disclose → header line only. The chevron
    // (when there is a tree) already shows `▸`, inviting expansion.
    if !has_tree || !expansion.design_expanded {
        return;
    }
    // The per-target breakdown is spawned after the entry closure so its expandable
    // rows can reuse `add_design_target_row`/`add_inspector_row` (both `&mut
    // Commands`). No explicit width: the column stretches to the parent minus its
    // own indent margin, so the right-aligned statuses stay in-panel.
    let targets = commands
        .spawn(Node {
            flex_direction: FlexDirection::Column,
            row_gap: px(1.0),
            margin: UiRect::left(px(DESIGN_CHEVRON_W + DESIGN_HEADER_GAP)),
            ..default()
        })
        .insert(ChildOf(entry))
        .id();
    add_flux_surface_rows(commands, targets, design);
    for row in &target_rows {
        let is_expanded = expansion.targets.is_expanded(design.id, &row.target_key);
        add_design_target_row(commands, targets, design.id, row, is_expanded);
        if is_expanded {
            add_design_coil_child_rows(commands, targets, hardware, design.id, &row.target_key);
        }
    }
}

fn add_flux_surface_rows(commands: &mut Commands, parent: Entity, design: &LoadedJsonDesign) {
    if design.flux_surfaces.is_empty() {
        return;
    }
    for (surface_index, surface) in design.flux_surfaces.iter().enumerate() {
        add_flux_surface_row(commands, parent, design.id, surface_index, surface);
    }
}

fn add_flux_surface_row(
    commands: &mut Commands,
    parent: Entity,
    design_id: LoadedDesignId,
    surface_index: usize,
    surface: &FluxSurfaceDisplay,
) {
    let row = commands
        .spawn((
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Column,
                row_gap: px(1.0),
                padding: UiRect::axes(px(0.0), px(3.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
        ))
        .insert(ChildOf(parent))
        .id();

    commands
        .spawn((
            Button,
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(7.0),
                padding: UiRect::axes(px(2.0), px(2.0)),
                border_radius: BorderRadius::all(px(4.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
            ExpandableTargetRow,
        ))
        .insert(ChildOf(row))
        .observe(on_action_click(Action::ToggleFluxSurface {
            design_id,
            surface_index,
        }))
        .observe(on_expandable_row_hover_enter)
        .observe(on_expandable_row_hover_leave)
        .with_children(|line| {
            line.spawn((
                Node {
                    width: px(12.0),
                    height: px(12.0),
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
                        font_size: 9.0,
                        ..default()
                    },
                    TextColor(ACCENT),
                    Node {
                        display: glyph_display(surface.visible),
                        ..default()
                    },
                ));
            });
            line.spawn((
                Text::new(flux_surface_row_label(surface_index, surface)),
                TextFont {
                    font_size: 10.0,
                    ..default()
                },
                TextColor(DIM),
            ));
        });

    add_slider(
        commands,
        row,
        "α",
        SliderKind::FluxSurfaceOpacity {
            design_id,
            surface_index,
        },
        surface.opacity,
        false,
    );
}

fn flux_surface_row_label(surface_index: usize, surface: &FluxSurfaceDisplay) -> String {
    match surface.volume_label {
        Some(label) => format!("Surface {} · volume {label:.6}", surface_index + 1),
        None => format!("Surface {} · {}", surface_index + 1, surface.id),
    }
}

/// Spawn a loaded design's disclosure control at the head of its header line. When
/// the design has a per-target tree, this is a bare `▸`/`▾` triangle (collapsed shows
/// only the file, expanded reveals the tree) routed through
/// [`Action::ToggleDesignExpanded`]. Deliberately *not* a bordered/filled box: the
/// per-target-row hover idiom fills a rounded box with [`CONTROL_HOVER`], which beside
/// the visibility checkbox reads as a second (broken) checkbox — so this control draws
/// no box and signals hover by brightening the glyph instead (see
/// [`on_design_chevron_hover_enter`]). A design with nothing to disclose
/// (clear/checking/hidden) gets a same-width blank slot, so every filename lines up on
/// one left edge. Width is fixed to [`DESIGN_CHEVRON_W`]; the badge line and tree
/// indent past it by that width plus [`DESIGN_HEADER_GAP`].
fn add_design_disclosure(
    parent: &mut ChildSpawnerCommands,
    design_id: LoadedDesignId,
    has_tree: bool,
    is_expanded: bool,
) {
    if !has_tree {
        parent.spawn(Node {
            width: px(DESIGN_CHEVRON_W),
            flex_shrink: 0.0,
            ..default()
        });
        return;
    }
    parent
        .spawn((
            Button,
            // Transparent vertical padding grows the click target without drawing a
            // box; no background or border, ever — the glyph is the whole control.
            Node {
                width: px(DESIGN_CHEVRON_W),
                flex_shrink: 0.0,
                padding: UiRect::axes(px(0.0), px(3.0)),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            BackgroundColor(Color::NONE),
            DesignChevron,
        ))
        .observe(on_action_click(Action::ToggleDesignExpanded(design_id)))
        .observe(on_design_chevron_hover_enter)
        .observe(on_design_chevron_hover_leave)
        .with_children(|c| {
            c.spawn((
                Text::new(if is_expanded { "▾" } else { "▸" }),
                TextFont {
                    font_size: 10.0,
                    ..default()
                },
                TextColor(DIM),
                // The glyph never intercepts picking: hover/click target is the button
                // alone, so `Pointer` events land on (and re-target to) it directly.
                Pickable::IGNORE,
            ));
        });
}

/// Marks a per-design disclosure triangle button so its hover observers can find and
/// recolour the glyph. Kept distinct from [`ExpandableTargetRow`] because the
/// triangle's hover affordance is a glyph brighten, not a background fill (a fill
/// would read as a checkbox beside the visibility box).
#[derive(Component, Debug, Clone, Copy)]
struct DesignChevron;

/// Brighten the disclosure triangle to [`TXT`] on hover. The observer sits on the
/// chevron button; `Pointer<Over>.entity` is the button (the child glyph is
/// `Pickable::IGNORE`, and `Pointer` re-targets to the observed entity anyway — see
/// `tools/bevy_0.18_api_notes.md`), so the button's `Children` resolve the glyph.
fn on_design_chevron_hover_enter(
    ev: On<Pointer<Over>>,
    chevrons: Query<&Children, With<DesignChevron>>,
    text: Query<&mut TextColor>,
) {
    recolor_chevron_glyph(ev.entity, &chevrons, text, TXT);
}

/// Restore the disclosure triangle to its resting [`DIM`] when the pointer leaves.
fn on_design_chevron_hover_leave(
    ev: On<Pointer<Out>>,
    chevrons: Query<&Children, With<DesignChevron>>,
    text: Query<&mut TextColor>,
) {
    recolor_chevron_glyph(ev.entity, &chevrons, text, DIM);
}

/// Set the colour of the glyph child(ren) of `chevron` (a [`DesignChevron`] button).
/// A no-op if the entity is not a chevron or carries no text child.
fn recolor_chevron_glyph(
    chevron: Entity,
    chevrons: &Query<&Children, With<DesignChevron>>,
    mut text: Query<&mut TextColor>,
    color: Color,
) {
    let Ok(children) = chevrons.get(chevron) else {
        return;
    };
    for child in children {
        if let Ok(mut glyph) = text.get_mut(*child) {
            glyph.0 = color;
        }
    }
}

/// Spawn the per-coil child rows under an expanded design/target row, in their own
/// container indented one step deeper than the target rows. Each reuses the
/// inspector row machinery (component + observers), so a child-row click selects the
/// coil and focuses its contact identically to an inspector row or a 3D marker
/// click. The report key is resolved to the `&'static str` the focus path needs via
/// [`crate::scene::static_target_key`]; a key that does not resolve spawns no child
/// rows (cannot happen for a real contact). Ordered hits-first, nears tightest-first
/// by [`design_coil_rows`].
fn add_design_coil_child_rows(
    commands: &mut Commands,
    parent: Entity,
    hardware: &HardwareContacts,
    design_id: LoadedDesignId,
    target_key: &str,
) {
    let Some(static_key) = crate::scene::static_target_key(target_key) else {
        return;
    };
    let children = commands
        .spawn(Node {
            flex_direction: FlexDirection::Column,
            row_gap: px(1.0),
            margin: UiRect::left(px(10.0)),
            ..default()
        })
        .insert(ChildOf(parent))
        .id();
    for (coil, status) in design_coil_rows(hardware, design_id, target_key) {
        let label = middle_ellipsize(&coil, COIL_CHILD_ROW_MAX_CHARS);
        let region = hardware
            .0
            .as_deref()
            .and_then(|violations| contact_record(violations, &coil, target_key))
            .map(deepest_region_index)
            .unwrap_or(0);
        add_inspector_row(
            commands,
            children,
            &label,
            status,
            false,
            InspectorRowAction::Coil {
                coil,
                target_key: static_key,
                region,
            },
        );
    }
}

/// One expandable `▸ label …… status` line in a design's per-target breakdown, the
/// design-list counterpart of [`add_inspector_row`]. The whole row is a `Button`
/// that toggles this design/target's entry in [`ExpandedViolationTargets`]; the
/// leading chevron shows `▾` when expanded, `▸` when collapsed. Vertical padding
/// gives it a ≥20 px hit target (Fitts), and the inspector-row hover idiom (a
/// transparent resting fill brightening to [`CONTROL_HOVER`]) marks it as clickable.
fn add_design_target_row(
    commands: &mut Commands,
    parent: Entity,
    design_id: LoadedDesignId,
    row: &DesignTargetRow,
    is_expanded: bool,
) {
    let (status_text, status_color) = design_target_status_text(row.status, row.coils);
    let chevron = if is_expanded { "▾" } else { "▸" };
    commands
        .spawn((
            Button,
            Node {
                width: percent(100.0),
                flex_direction: FlexDirection::Row,
                justify_content: JustifyContent::SpaceBetween,
                align_items: AlignItems::Center,
                column_gap: px(7.0),
                // ≥20 px hit height: 6 px top+bottom around the 10 px glyph row.
                padding: UiRect::axes(px(2.0), px(6.0)),
                border_radius: BorderRadius::all(px(4.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
            ExpandableTargetRow,
        ))
        .insert(ChildOf(parent))
        .observe(on_action_click(Action::ToggleViolationTarget {
            design_id,
            target_key: row.target_key.clone(),
        }))
        .observe(on_expandable_row_hover_enter)
        .observe(on_expandable_row_hover_leave)
        .with_children(|line| {
            line.spawn((
                Text::new(format!("{chevron} {}", row.label)),
                TextFont {
                    font_size: 10.0,
                    ..default()
                },
                TextColor(DIM),
            ));
            line.spawn((
                Text::new(status_text),
                TextFont {
                    font_size: 10.0,
                    ..default()
                },
                TextColor(status_color),
                // The status never shrinks — a too-long label wraps instead of
                // the gap figure splitting across lines.
                Node {
                    flex_shrink: 0.0,
                    ..default()
                },
            ));
        });
}

/// Marks an expandable design/target row for the hover affordance (mirrors
/// [`InspectorRowAction`]'s hover pair — a transparent resting fill brightening to
/// [`CONTROL_HOVER`] — kept separate because the row's click is an expand toggle,
/// not a select).
#[derive(Component, Debug, Clone, Copy)]
struct ExpandableTargetRow;

fn on_expandable_row_hover_enter(
    ev: On<Pointer<Over>>,
    mut rows: Query<&mut BackgroundColor, With<ExpandableTargetRow>>,
) {
    if let Ok(mut bg) = rows.get_mut(ev.entity) {
        bg.0 = CONTROL_HOVER;
    }
}

fn on_expandable_row_hover_leave(
    ev: On<Pointer<Out>>,
    mut rows: Query<&mut BackgroundColor, With<ExpandableTargetRow>>,
) {
    if let Ok(mut bg) = rows.get_mut(ev.entity) {
        bg.0 = Color::NONE;
    }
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
    let source = middle_ellipsize(&design.info.source_name, ROW_FILENAME_MAX_CHARS);
    if design.flux_surfaces.is_empty() {
        format!("{source}  {} coils", design.info.coil_count)
    } else if design.flux_surfaces.len() == 1 {
        match design.flux_surfaces[0].volume_label {
            Some(volume) => format!(
                "{source}  {} coils · volume {volume:.6}",
                design.info.coil_count
            ),
            None => format!("{source}  {} coils · 1 surface", design.info.coil_count),
        }
    } else {
        format!(
            "{source}  {} coils · {} surfaces",
            design.info.coil_count,
            design.flux_surfaces.len()
        )
    }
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
    if load_status.severity == DesignLoadSeverity::Warning {
        return format!("Loaded with warning: see banner\n{}", design_load_prompt());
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

/// Round an mm value the way the HTML HUD does (`toFixed(0)`), as text — via
/// `i64` to avoid a `-0 mm` artifact on tiny negatives. An infinite value renders
/// as `∞` rather than saturating to `i64::MAX` — the cc sentinel is worded by its
/// own call sites, but wall/shell minima still fold to `+∞` on an empty coil set
/// and reach this directly.
fn mm(value: f64) -> String {
    if value.is_infinite() {
        return if value > 0.0 { "∞" } else { "-∞" }.to_string();
    }
    format!("{}", value.round() as i64)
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
    pair_view: Res<'w, CoilPairView>,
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

    // A loaded design with nothing visible: the geometry itself is empty.
    if hud_params.coils.0.is_empty() {
        if headline_changed {
            set_hud_empty_state(&mut hud_params, "No visible Boozer JSON design");
        }
        return;
    }

    // The bundled boot scene runs no analysis, so there is no clearance report —
    // prompt for a design instead of reporting the reference geometry's gaps. (The
    // hardware-contact, interference, and CAD-overlay panels read their own `None`
    // resources and stay empty on the same condition.)
    if hud_params.clearance.0.is_none() {
        if headline_changed {
            set_hud_empty_state(&mut hud_params, "Load a design to compute clearances");
        }
        return;
    }

    if headline_changed {
        // `clearance` is `Some` here — the `None` case returned above. Read it
        // through `if let` so the field borrow ends before `write_interference_block`
        // below takes `&mut hud_params`.
        if let Some(c) = hud_params.clearance.0.as_ref() {
            let headline = headline_text(c);
            set_hud_text(&mut hud_params.hud, &headline);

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
    }

    if hud_params.report_status.pending
        || hud_params.report_status.is_changed()
        || hud_params.interference.is_changed()
        || hud_params.pair_view.is_changed()
        || hud_params.cad_deviation.is_changed()
        || headline_changed
    {
        write_interference_block(&mut hud_params);
    }
}

/// Drive the HUD into its empty state: a one-line message, an empty interference
/// block, dim status dots, and blank glyphs. Shared by the two no-report cases —
/// no design loaded (the bundled boot scene) and a loaded design with nothing
/// visible — which differ only in the headline message.
fn set_hud_empty_state(hud_params: &mut HudParams, headline: &str) {
    set_hud_text(&mut hud_params.hud, headline);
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

/// The four contract-gap headline lines for a clearance report (pure, so the layout
/// is unit-tested). The wall line flags when the as-built frame can't fit outboard.
fn headline_text(c: &hbt_clearance_core::ClearanceReport) -> String {
    let wall_suffix = if c.outboard_fits {
        ""
    } else {
        "  (frame can't fit outboard)"
    };
    // Infinite cc = no audited pair (e.g. only same-family cross-design coils
    // visible): the sentence, not a green "∞ mm" that reads as huge margin.
    let (cc_text, asbuilt_text) = if c.cc_min.is_infinite() {
        (
            "no audited pairs".to_string(),
            "no audited pairs".to_string(),
        )
    } else {
        (
            format!("{} mm", mm(c.cc_min)),
            format!("{} mm", mm(c.cc_asbuilt)),
        )
    };
    format!(
        "Coil-coil (centerline)   {}\n\
           as-built (worst)      {}\n\
         Coil-wall                {} mm{}\n\
         Coil-shell ~             {} mm",
        cc_text,
        asbuilt_text,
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

/// The swept-solid HUD block, pure so the two honesty-critical lines are
/// unit-testable: an infinite `cc_min_mm` means NO audited pair (e.g. only
/// same-family cross-design coils are visible) and is worded rather than
/// rendered as a green "∞ mm" that reads as excellent clearance, and degraded
/// coils (clamps dropped; gaps exclude them) are counted, not hidden in a log.
fn interference_block_text(itf: &hbt_clearance_core::InterferenceReport) -> String {
    let cc_text = if itf.cc_min_mm.is_infinite() {
        "no audited pairs".to_string()
    } else {
        format!("{} mm", mm(itf.cc_min_mm as f64))
    };
    let mut block = format!(
        "TRUE interference (swept solid)\n\
         coil-coil   {}\n\
         vessel      {} mm\n\
         shell       {} mm",
        cc_text,
        mm(itf.vessel_min_mm as f64),
        mm(itf.shell_min_mm as f64),
    );
    if !itf.degraded.is_empty() {
        block.push_str(&format!(
            "\n{} coil(s) conductor-only (clamps clash; gaps exclude them)",
            itf.degraded.len()
        ));
    }
    block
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
    let mut block_severity: Option<Severity> = None;
    if let Some(itf) = &hud_params.interference.0 {
        let severity = interference_severity(itf, &hud_params.params.0);
        color = severity.color();
        block_severity = Some(severity);
        body.push_str(&interference_block_text(itf));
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
    if let Some(summary) = hud_params.pair_view.cross_summary() {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        let severity = coil_pair_severity(summary.closest.severity);
        if block_severity.is_none_or(|current| severity > current) {
            color = severity.color();
        }
        append_cross_family_summary(&mut body, &summary);
    }
    set_interference_text(&mut hud_params.interference_text, body, color);
}

/// The cross-family header: the families line plus one status line. A failing set
/// reads `failing 4 hit · 2 near` — the per-pair breakdown lives in the ranked
/// collision rows [`sync_hud_cross_pair_rows`] builds right below this text, so the
/// old wrapped `closest …` prose line is gone. A fully clear set keeps a one-line
/// verdict with the closest gap, so the block still answers "how close?" when
/// nothing fails.
fn append_cross_family_summary(body: &mut String, summary: &CrossFamilySummary) {
    body.push_str(&format!(
        "{} {} ⇄ {} {}\n",
        family_glyph(CoilFamily::Banana),
        family_label(CoilFamily::Banana),
        family_glyph(CoilFamily::Umbilic),
        family_label(CoilFamily::Umbilic),
    ));
    if summary.touching == 0 && summary.near == 0 {
        body.push_str(&format!("clear · closest {:.1} mm", summary.closest.gap_mm));
    } else {
        body.push_str(&format!(
            "failing  {} hit · {} near",
            summary.touching, summary.near
        ));
    }
}

/// Most failing cross-family rows the HUD list shows before folding the rest into a
/// dim `+N more` note — enough for every hit plus the tightest near-misses in a
/// typical scene, without letting a pathological report scroll the HUD away.
const HUD_CROSS_ROWS_MAX: usize = 6;

/// Rebuild the HUD's ranked banana↔umbilic collision list: one clickable row per
/// failing cross-family pair (worst first, capped at [`HUD_CROSS_ROWS_MAX`]), each
/// showing both coils and its severity-coloured measure — penetration depth for
/// overlaps, gap for near-misses. A row click focuses that pair (selects both coils
/// and flies the camera to the contact, the same drill-in as an inspector row).
/// Whenever [`FocusedCoilPair`] holds a pair — from a row here, the coil-pair matrix,
/// or any other focus path — an explicit `■ Unfocus` exit shows below the rows, since
/// a focused pair dims every other coil to 18% alpha and parks the camera (coils.rs)
/// with no other visible cue that it is reversible. The section itself is hidden only
/// when both no cross pair fails and no pair is focused; the header text above still
/// carries the clear verdict either way.
fn sync_hud_cross_pair_rows(
    mut commands: Commands,
    pair_view: Res<CoilPairView>,
    focused_pair: Res<FocusedCoilPair>,
    mut sections: Query<&mut Node, With<HudCrossPairSection>>,
    lists: Query<Entity, With<HudCrossPairList>>,
) {
    if !pair_view.is_changed() && !focused_pair.is_changed() {
        return;
    }
    let Ok(mut section) = sections.single_mut() else {
        return;
    };
    let Ok(list) = lists.single() else {
        return;
    };
    let rows = pair_view.failing_cross_rows();
    // The SSOT for "is a pair focused" is `FocusedCoilPair` itself, not membership in
    // `rows`: a pair can be focused from the coil-pair matrix (any family
    // combination, not just a failing cross pair) or a row this cap has folded away,
    // and the escape hatch must still be reachable then.
    let pair_is_focused = focused_pair.0.is_some();
    if rows.is_empty() && !pair_is_focused {
        if section.display != Display::None {
            section.display = Display::None;
        }
        commands.entity(list).despawn_related::<Children>();
        return;
    }
    if section.display != Display::Flex {
        section.display = Display::Flex;
    }
    commands.entity(list).despawn_related::<Children>();

    for row in rows.iter().take(HUD_CROSS_ROWS_MAX) {
        let focused = pair_focused(&focused_pair, &row.a, &row.b);
        add_coil_pair_inspector_row(
            &mut commands,
            list,
            &hud_cross_row_label(row),
            row,
            focused,
            InspectorRowAction::CoilPair {
                a: row.a.clone(),
                b: row.b.clone(),
                selected: hud_cross_row_selected_coil(row).to_string(),
            },
        );
    }
    if rows.len() > HUD_CROSS_ROWS_MAX {
        commands
            .spawn((
                Text::new(format!(
                    "+{} more · select coils for the matrix",
                    rows.len() - HUD_CROSS_ROWS_MAX
                )),
                TextFont {
                    font_size: 10.0,
                    ..default()
                },
                TextColor(DIM),
                Node {
                    margin: UiRect::left(px(3.0)),
                    ..default()
                },
            ))
            .insert(ChildOf(list));
    }
    if pair_is_focused {
        add_compact_action_button(&mut commands, list, "■ Unfocus", Action::UnfocusCoilPair);
    }
}

/// One HUD collision row's pair label: both coils with their family glyphs, each
/// compacted by [`hud_cross_coil_tag`] to 7 chars — the widest label that keeps a
/// one-line row (no wrap) beside the severity measure inside the HUD panel width.
/// Full ids stay a click away (the row focuses the pair, whose full ids the
/// inspector and matrix show).
fn hud_cross_row_label(row: &CoilPairRow) -> String {
    format!(
        "{} {} ⇄ {} {}",
        family_glyph(row.family_a),
        hud_cross_coil_tag(&row.a),
        family_glyph(row.family_b),
        hud_cross_coil_tag(&row.b),
    )
}

/// Compact tag for a HUD collision row's coil: a scene id keeps its design number
/// and the coil id's tail — `json37:banana_009` → `37:…009` — the two parts that
/// actually distinguish rows when several designs contribute same-named coils (a
/// plain middle-ellipsis elides exactly the design number, rendering such rows
/// identical). Non-scene ids fall back to the plain middle-ellipsis. ≤7 chars for
/// any design number up to five digits (far beyond a real session's design count).
fn hud_cross_coil_tag(id: &str) -> String {
    let Some(design_id) = crate::state::design_id_of_scene_coil(id) else {
        return middle_ellipsize(id, 7);
    };
    let coil = id.split_once(':').map(|(_, coil)| coil).unwrap_or(id);
    // The human-1-indexed design number, matching the `json{N}:` scheme.
    let prefix = format!("{}:", design_id + 1);
    let budget = 7usize.saturating_sub(prefix.chars().count());
    if coil.chars().count() <= budget {
        return format!("{prefix}{coil}");
    }
    let tail_len = budget.saturating_sub(1);
    let skip = coil.chars().count() - tail_len;
    let tail: String = coil.chars().skip(skip).collect();
    format!("{prefix}…{tail}")
}

/// The coil a HUD collision row selects on click: the banana side — the movable,
/// actionable part (matching a violation-marker click) — falling back to `a` for a
/// (never-listed) banana-less pair.
fn hud_cross_row_selected_coil(row: &CoilPairRow) -> &str {
    if row.family_b == CoilFamily::Banana && row.family_a != CoilFamily::Banana {
        &row.b
    } else {
        &row.a
    }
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
    } else if (itf.cc_min_mm as f64) < params.cc_surface_limit_mm {
        // The SURFACE-gap spec (~2 mm), not the centerline `cc_limit_mm`
        // (~46 mm). Judging this swept-solid gap by the centerline threshold
        // made every real design read Near and none able to read Ok.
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
    // Precomputed mounting-tolerance confinement retention. "(precomputed)" marks
    // it static so it is never read as a live/clearance-responsive quantity.
    if let Some(retention) = loaded_design.retention_worst {
        body.push_str(&format!(
            "\nretention   {:.1}% (precomputed)",
            100.0 * retention
        ));
    }
    // Force arrows draw ONLY for a mounting-eligible banana-tip design (the overlay
    // skips forces on any other artifact — `mounting_source_is_eligible`). Gate the
    // badge on that SAME eligibility so it never claims arrows for a design whose
    // forces the overlay does not draw (a valid artifact may carry a forces map
    // without the mounting layout). The badge states the arrows' provenance so they
    // are never read as structural reactions or plasma-inclusive loads. Contract:
    // `CoilForce` is vacuum-only by schema (see render_artifact.rs); the
    // "vacuum-only" wording is pinned to that. If `CoilForce` ever gains a scope
    // label, read it here so the badge cannot outlive the guarantee.
    if loaded_design.supports_banana_tip_mounting() {
        if let Some(forces) = &loaded_design.forces {
            body.push_str(&format!(
                "\nforces      {} coils · vacuum-only EM (schematic)",
                forces.len()
            ));
        }
    }
    if let Some(message) = &load_status.message {
        match load_status.severity {
            DesignLoadSeverity::Error => body.push_str(&format!("\n\nLast load error\n{message}")),
            DesignLoadSeverity::Warning => {
                body.push_str(&format!("\n\nLast load warning\n{message}"));
            }
            DesignLoadSeverity::Info => {}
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
    use crate::coil_pairs::build_coil_pair_view;
    use bevy::ecs::observer::ObservedBy;
    use bevy::ecs::system::SystemState;
    use hbt_clearance_core::{
        ClearanceReport, Coil, CoilSet, Contact, ContactRegion, HardwareTargetContact,
        HardwareViolation, InterferenceReport, PairContact, Params, Witness,
    };
    use std::collections::VecDeque;

    // --- `apply_action` harness -------------------------------------------------
    //
    // `apply_action` takes a `ClickCtx` (a `SystemParam` bundling every resource +
    // query a click may touch), so it can only be driven through a real `World`/
    // `App` — not called as a bare function in a test. `PendingActions` is the
    // seam: `apply_pending_action` drains one queued `Action` per `Update` tick, so
    // a test can queue an action, `app.update()`, inspect state via change-tracking
    // reader systems (mirroring `apply_visible_dataset_test_app` in csv_load.rs),
    // queue another, and `app.update()` again to observe the second tick in
    // isolation.

    #[derive(Resource, Default)]
    struct PendingActions(VecDeque<Action>);

    fn apply_pending_action(mut pending: ResMut<PendingActions>, mut ctx: ClickCtx) {
        if let Some(action) = pending.0.pop_front() {
            apply_action(action, &mut ctx);
        }
    }

    #[derive(Resource, Default)]
    struct ShellLayoutChangedCount(usize);

    fn count_shell_layout_changes(
        shell_layout: Res<ShellLayout>,
        mut count: ResMut<ShellLayoutChangedCount>,
    ) {
        if shell_layout.is_changed() {
            count.0 += 1;
        }
    }

    #[derive(Resource, Default)]
    struct CoilsChangedCount(usize);

    fn count_coils_changed(
        mut reader: MessageReader<CoilsChanged>,
        mut count: ResMut<CoilsChangedCount>,
    ) {
        count.0 += reader.read().count();
    }

    /// Counts `LoadedJsonDesigns::is_changed()` ticks — the signal `set_visible`'s
    /// `&mut self` DerefMut trips on *every* call regardless of whether the flag it
    /// writes actually differs. Distinguishes `SoloLoadedDesign`'s real no-op guard
    /// (skip the call entirely) from one that merely relies on
    /// `apply_visible_dataset`'s own downstream `CoilsChanged` guard, which would
    /// still call `set_visible` — and so still mark this changed — every time.
    #[derive(Resource, Default)]
    struct LoadedJsonDesignsChangedCount(usize);

    fn count_loaded_jsons_changed(
        loaded_jsons: Res<LoadedJsonDesigns>,
        mut count: ResMut<LoadedJsonDesignsChangedCount>,
    ) {
        if loaded_jsons.is_changed() {
            count.0 += 1;
        }
    }

    /// Counts how many of `SelectedCoils`/`FocusedCoilPair`/`HoveredCoilPair` tick
    /// `is_changed()` on a tick. `sync_selection_inspector`, `sync_coil_pair_matrix`,
    /// `sync_coil_pair_hover_text`, and `sync_hud_cross_pair_rows` all gate a full
    /// panel rebuild on these three, so an action that touches all three
    /// unconditionally (the old `.clear()`/`.set_many()` call sites) rebuilds four
    /// panels even when nothing about the selection actually changed.
    #[derive(Resource, Default)]
    struct SelectionResourcesChangedCount(usize);

    fn count_selection_resources_changed(
        selected_coils: Res<SelectedCoils>,
        focused_pair: Res<FocusedCoilPair>,
        hovered_pair: Res<HoveredCoilPair>,
        mut count: ResMut<SelectionResourcesChangedCount>,
    ) {
        count.0 += [
            selected_coils.is_changed(),
            focused_pair.is_changed(),
            hovered_pair.is_changed(),
        ]
        .into_iter()
        .filter(|changed| *changed)
        .count();
    }

    /// A bare `App` carrying every resource `ClickCtx` needs, all at their
    /// defaults, plus the harness's pending-action queue and change counters. The
    /// systems are chained so a queued action's effects are observable by the
    /// counters within the same `app.update()` call.
    fn apply_action_test_app() -> App {
        let mut app = App::new();
        app.add_message::<CameraCommand>()
            .add_message::<OpenDesignDialogRequest>()
            .add_message::<RemoveDesignRequest>()
            .add_message::<CoilsChanged>()
            .init_resource::<PendingActions>()
            .init_resource::<ShellLayoutChangedCount>()
            .init_resource::<CoilsChangedCount>()
            .init_resource::<LoadedJsonDesignsChangedCount>()
            .init_resource::<SelectionResourcesChangedCount>()
            .init_resource::<ViewMode>()
            .init_resource::<ColorMode>()
            .init_resource::<CutawayState>()
            .init_resource::<ShellLayout>()
            .insert_resource(AppParams(Params::default()))
            .insert_resource(Coils(CoilSet::default()))
            .init_resource::<Selected>()
            .init_resource::<FocusedViolation>()
            .init_resource::<SelectedCoils>()
            .init_resource::<FocusedCoilPair>()
            .init_resource::<HoveredCoilPair>()
            .init_resource::<CoilPairView>()
            .init_resource::<LoadedJsonDesigns>()
            .init_resource::<ViolationFilter>()
            .init_resource::<OrientationAids>()
            .init_resource::<DimNonOverlapping>()
            .init_resource::<ControlsOverlayVisible>()
            .init_resource::<MoveCoilMode>()
            .init_resource::<ProvenanceVisible>()
            .init_resource::<ExpandedViolationTargets>()
            .init_resource::<ExpandedDesigns>()
            .init_resource::<HardwareContacts>()
            .add_systems(
                Update,
                (
                    apply_pending_action,
                    count_shell_layout_changes,
                    count_coils_changed,
                    count_loaded_jsons_changed,
                    count_selection_resources_changed,
                )
                    .chain(),
            );
        app
    }

    fn queue_action(app: &mut App, action: Action) {
        app.world_mut()
            .resource_mut::<PendingActions>()
            .0
            .push_back(action);
    }

    #[test]
    fn reapplying_the_active_shell_layout_does_not_mark_it_changed() {
        // Old behaviour (`*ctx.shell_layout = layout` unconditionally) marked the
        // resource changed on every click regardless of whether the value actually
        // moved. `ShellLayout` becoming `is_changed()` reschedules the swept-solid
        // audit (scene.rs), so re-clicking an already-active shell-layout segment
        // used to re-trigger that audit for nothing. This fails against the old code
        // because it would count 2 below; the `set_if_neq` fix must hold it at 1.
        let mut app = apply_action_test_app();

        queue_action(
            &mut app,
            Action::SetShellLayout(ShellLayout::Outboard5MmAt45Degrees),
        );
        app.update(); // Nominal -> Outboard5Mm is a real change.
        assert_eq!(
            app.world().resource::<ShellLayoutChangedCount>().0,
            1,
            "the first, value-changing apply must still register once"
        );

        queue_action(
            &mut app,
            Action::SetShellLayout(ShellLayout::Outboard5MmAt45Degrees),
        );
        app.update(); // Same value again -> must stay inert.
        assert_eq!(
            app.world().resource::<ShellLayoutChangedCount>().0,
            1,
            "re-applying the already-active layout must not mark ShellLayout \
             changed again"
        );
    }

    #[test]
    fn clearing_an_already_empty_selection_touches_no_selection_resource() {
        // `ResMut<T>::clear()` DerefMuts `T` regardless of whether it was already at
        // its default, so `ClearSelectedCoils`/`UnfocusCoilPair`/`FocusCoilPair`'s old
        // unconditional `.clear()`/`.set_many()` calls marked `SelectedCoils`,
        // `FocusedCoilPair`, and `HoveredCoilPair` changed on every click — even one
        // that started from and ended at the empty/unfocused state. Four real panels
        // (`sync_selection_inspector`, `sync_coil_pair_matrix`,
        // `sync_coil_pair_hover_text`, `sync_hud_cross_pair_rows`) gate a full rebuild
        // on these three resources' `is_changed()`, so this fails against the old
        // code because it would count 3 (all three DerefMut) instead of 0.
        let mut app = apply_action_test_app();
        // A freshly inserted resource reads as changed on its first tick, so burn
        // that in and start the count from the steady state a real click lands in.
        app.update();
        app.world_mut()
            .resource_mut::<SelectionResourcesChangedCount>()
            .0 = 0;

        // Both no-op-shaped actions: each calls `clear_if_set` on all three.
        for action in [Action::ClearSelectedCoils, Action::UnfocusCoilPair] {
            queue_action(&mut app, action);
            app.update();
        }

        assert_eq!(
            app.world().resource::<SelectionResourcesChangedCount>().0,
            0,
            "clearing an already-empty/unfocused/unhovered selection must not mark \
             any of SelectedCoils/FocusedCoilPair/HoveredCoilPair changed"
        );
    }

    #[test]
    fn a_selection_that_really_changes_still_marks_its_resources() {
        // The guard above must not have bought its quiet by never writing at all:
        // selecting a pair has to mark `SelectedCoils` and `FocusedCoilPair`, and
        // clearing it afterwards has to mark them back down.
        let mut app = apply_action_test_app();
        app.update();
        app.world_mut()
            .resource_mut::<SelectionResourcesChangedCount>()
            .0 = 0;

        queue_action(
            &mut app,
            Action::FocusCoilPair {
                a: "banana_001".to_string(),
                b: "banana_002".to_string(),
            },
        );
        app.update();
        assert_eq!(
            app.world().resource::<SelectionResourcesChangedCount>().0,
            2,
            "focusing a pair must mark SelectedCoils and FocusedCoilPair (not \
             HoveredCoilPair, which was and stays empty)"
        );

        queue_action(&mut app, Action::ClearSelectedCoils);
        app.update();
        assert_eq!(
            app.world().resource::<SelectionResourcesChangedCount>().0,
            4,
            "clearing a real selection must mark those same two resources back down"
        );
    }

    #[test]
    fn refocusing_the_already_focused_pair_touches_no_selection_resource() {
        // `ResMut<FocusedCoilPair>::set(a, b)` DerefMuts the resource whether or not
        // that pair was already the focused one, so re-clicking the same matrix cell
        // (or the same inspector CoilPair row, which calls the same setter) re-ran
        // every `Changed<FocusedCoilPair>` reader: `coils.rs`'s `apply_color` and
        // `apply_solid_color` repaint EVERY coil material, and four panels rebuild.
        // Fails against that old call because the repeat click would count 1 here.
        let mut app = apply_action_test_app();
        app.update();
        app.world_mut()
            .resource_mut::<SelectionResourcesChangedCount>()
            .0 = 0;
        let focus = || Action::FocusCoilPair {
            a: "banana_001".to_string(),
            b: "banana_002".to_string(),
        };

        queue_action(&mut app, focus());
        app.update();
        assert_eq!(
            app.world().resource::<SelectionResourcesChangedCount>().0,
            2,
            "the first focus must still mark SelectedCoils and FocusedCoilPair"
        );

        app.world_mut()
            .resource_mut::<SelectionResourcesChangedCount>()
            .0 = 0;
        queue_action(&mut app, focus());
        app.update();

        assert_eq!(
            app.world().resource::<SelectionResourcesChangedCount>().0,
            0,
            "re-clicking the already-focused pair must mark none of \
             SelectedCoils/FocusedCoilPair/HoveredCoilPair changed"
        );
    }

    /// Where a held `Pointer<Drag>` has parked the cursor, as a `[0, 1]` fraction of
    /// the opacity slider's track.
    #[derive(Resource, Clone, Copy)]
    struct DraggedTrackFraction(f32);

    fn drag_the_opacity_slider(
        fraction: Res<DraggedTrackFraction>,
        cutaway: ResMut<CutawayState>,
        alpha: ResMut<VesselAlpha>,
        loaded_jsons: ResMut<LoadedJsonDesigns>,
    ) {
        // `RelativeCursorPosition::normalized` is centre-relative, so the track's left
        // edge is -0.5 and its right edge +0.5; `set_slider` shifts it back into [0,1].
        let rel = RelativeCursorPosition {
            normalized: Some(Vec2::new(fraction.0 - 0.5, 0.0)),
            ..default()
        };
        set_slider(
            SliderKind::FluxSurfaceOpacity {
                design_id: 0,
                surface_index: 0,
            },
            &rel,
            cutaway,
            alpha,
            loaded_jsons,
        );
    }

    /// One design carrying one flux surface already parked at `stored` opacity, with
    /// a held drag on that surface's slider re-firing every frame at track fraction
    /// `track` — the state a real drag settles into the moment the cursor runs past
    /// the end of the track and stops moving.
    fn held_opacity_drag_app(track: f32, stored: f32) -> App {
        let mut loaded_jsons = LoadedJsonDesigns::default();
        let design_id = loaded_jsons.add(
            LoadedDesignInfo::none(),
            Params::default(),
            CoilSet::default(),
            None,
        );
        assert_eq!(design_id, 0, "the drag system above names design 0");
        loaded_jsons.designs[0].flux_surfaces = vec![FluxSurfaceDisplay {
            id: "eqdsk_lcfs".to_string(),
            volume_label: None,
            visible: true,
            opacity: stored,
        }];

        let mut app = App::new();
        app.insert_resource(DraggedTrackFraction(track))
            .insert_resource(loaded_jsons)
            .init_resource::<CutawayState>()
            .init_resource::<VesselAlpha>()
            .init_resource::<LoadedJsonDesignsChangedCount>()
            .add_systems(
                Update,
                (drag_the_opacity_slider, count_loaded_jsons_changed).chain(),
            );
        // Burn the freshly-inserted resource's own changed tick, then count from the
        // steady state a parked drag actually lives in.
        app.update();
        app.world_mut()
            .resource_mut::<LoadedJsonDesignsChangedCount>()
            .0 = 0;
        app
    }

    /// A drag held past either end of the opacity track must not rewrite
    /// `LoadedJsonDesigns` every frame. Fails against the old guard, which compared
    /// the RAW track value against the STORED clamped one: at track 1.0 it saw
    /// `1.0 != 0.95` and at track 0.0 `0.0 != 0.02`, so it wrote — and DerefMut'd the
    /// resource, and re-ran `persist_session` — on all three frames below instead of
    /// none. The clamp band [0, 0.02) ∪ (0.95, 1] is not an exotic corner: dragging
    /// past the end of the track and holding is the ordinary way to reach it.
    #[test]
    fn a_drag_held_past_either_end_of_the_opacity_track_rewrites_nothing() {
        for (track, stored, end) in [(1.0, 0.95, "upper"), (0.0, 0.02, "lower")] {
            let mut app = held_opacity_drag_app(track, stored);

            for _ in 0..3 {
                app.update();
            }

            assert_eq!(
                app.world().resource::<LoadedJsonDesignsChangedCount>().0,
                0,
                "a drag parked past the {end} end must leave LoadedJsonDesigns untouched"
            );
            assert_eq!(
                app.world()
                    .resource::<LoadedJsonDesigns>()
                    .flux_surface_control(0, 0)
                    .map(|control| control.opacity),
                Some(stored),
                "and must leave the stored opacity at the {end} clamp"
            );
        }
    }

    /// The guard must not have bought its quiet by never writing: a drag that lands
    /// somewhere new still moves the opacity, once.
    #[test]
    fn a_drag_to_a_new_opacity_still_writes_it_once() {
        // Parked mid-track on the value it already holds, so the settle frame in the
        // helper writes nothing and the counter starts from a genuine steady state.
        let mut app = held_opacity_drag_app(0.5, 0.5);

        app.world_mut().resource_mut::<DraggedTrackFraction>().0 = 0.8;
        app.update();
        app.update();

        assert_eq!(
            app.world().resource::<LoadedJsonDesignsChangedCount>().0,
            1,
            "the frame the value actually moves must mark LoadedJsonDesigns changed, \
             and the frame after it, still held there, must not"
        );
        assert_eq!(
            app.world()
                .resource::<LoadedJsonDesigns>()
                .flux_surface_control(0, 0)
                .map(|control| control.opacity),
            Some(0.8)
        );
    }

    #[test]
    fn solo_loaded_design_hides_every_other_design_and_is_a_noop_when_already_solo() {
        // Old behaviour had no per-row "show only this one" action at all —
        // `ToggleLoadedDesign` flips one design at a time, so isolating one design
        // among N took N-1 extra clicks. This proves `SoloLoadedDesign` collapses
        // that to one click AND, once solo, stays inert. `apply_visible_dataset`
        // already no-ops its own `CoilsChanged` write on an unchanged visible set, so
        // that alone would pass even a naive "call `set_visible` on every design,
        // every time" implementation; the `LoadedJsonDesignsChangedCount` assertion
        // below is what actually catches that naive version, since its unconditional
        // `set_visible` calls would still DerefMut `LoadedJsonDesigns` (and so re-run
        // `sync_loaded_design_list`) on the repeat, which the real fix's `flips`
        // early-return avoids entirely.
        let mut loaded_jsons = LoadedJsonDesigns::default();
        let coils_a = CoilSet::from_coils(vec![Coil::new("a1".to_string(), vec![[0.0; 3]])]);
        let coils_b = CoilSet::from_coils(vec![Coil::new("b1".to_string(), vec![[1.0, 0.0, 0.0]])]);
        let a = loaded_jsons.add(LoadedDesignInfo::none(), Params::default(), coils_a, None);
        let b = loaded_jsons.add(LoadedDesignInfo::none(), Params::default(), coils_b, None);

        let mut app = apply_action_test_app();
        *app.world_mut().resource_mut::<LoadedJsonDesigns>() = loaded_jsons;

        queue_action(&mut app, Action::SoloLoadedDesign(a));
        app.update();
        {
            let designs = &app.world().resource::<LoadedJsonDesigns>().designs;
            assert!(
                designs.iter().find(|d| d.id == a).unwrap().visible,
                "the solo'd design stays visible"
            );
            assert!(
                !designs.iter().find(|d| d.id == b).unwrap().visible,
                "every other design is hidden"
            );
        }
        assert_eq!(
            app.world().resource::<CoilsChangedCount>().0,
            1,
            "soloing while another design is visible must fire CoilsChanged once"
        );
        let changed_after_first_solo = app.world().resource::<LoadedJsonDesignsChangedCount>().0;

        queue_action(&mut app, Action::SoloLoadedDesign(a));
        app.update();
        assert_eq!(
            app.world().resource::<CoilsChangedCount>().0,
            1,
            "re-soloing an already-solo design must not emit a second CoilsChanged"
        );
        assert_eq!(
            app.world().resource::<LoadedJsonDesignsChangedCount>().0,
            changed_after_first_solo,
            "re-soloing an already-solo design must not touch LoadedJsonDesigns at \
             all (no `set_visible` call), not merely rely on apply_visible_dataset's \
             own downstream guard"
        );
    }

    /// Old behaviour wrapped the checkbox and the filename in one `Button` sharing a
    /// single `ToggleLoadedDesign` observer, so clicking the filename — the natural
    /// "select this design" gesture — silently hid/showed it (full re-mesh +
    /// re-audit). This fails against that structure: there, the observer sits on
    /// their shared *parent*, so neither the checkbox box nor the filename text
    /// entity individually carries an `ObservedBy` — this assertion could not
    /// distinguish them. The fix moves the observer onto the checkbox box itself.
    #[test]
    fn design_row_checkbox_alone_carries_the_toggle_observer() {
        let fixture = design(0, "example.viewer.json");
        let expected_label = loaded_design_row_label(&fixture);
        let mut app = App::new();
        app.add_systems(Startup, move |mut commands: Commands| {
            let parent = commands.spawn(Node::default()).id();
            add_loaded_design_row(
                &mut commands,
                parent,
                &fixture,
                DesignBadge::Clear,
                Vec::new(),
                &HardwareContacts(None),
                DesignRowExpansion {
                    design_expanded: false,
                    targets: &ExpandedViolationTargets::default(),
                },
            );
        });
        app.update();

        let world = app.world_mut();
        let checkbox = world
            .query::<(Entity, &Node)>()
            .iter(world)
            .find(|(_, node)| node.width == px(13.0) && node.height == px(13.0))
            .map(|(entity, _)| entity)
            .expect("the design row's visibility checkbox must exist");
        let label = world
            .query::<(Entity, &Text)>()
            .iter(world)
            .find(|(_, text)| text.0 == expected_label)
            .map(|(entity, _)| entity)
            .expect("the design row's filename label must exist");

        assert!(
            world.get::<ObservedBy>(checkbox).is_some(),
            "the checkbox must own the ToggleLoadedDesign click observer"
        );
        assert!(
            world.get::<ObservedBy>(label).is_none(),
            "the filename label must not be independently clickable"
        );
    }

    #[test]
    fn move_coil_button_visuals_preserve_hover_and_armed_precedence() {
        assert_eq!(move_coil_button_colors(false, false), (CONTROL_BG, LINE));
        assert_eq!(move_coil_button_colors(false, true), (CONTROL_HOVER, LINE));
        assert_eq!(move_coil_button_colors(true, false), (ACCENT, ACCENT));
        assert_eq!(move_coil_button_colors(true, true), (ACCENT, ACCENT));
    }

    /// The single classified row for one coil↔coil `Contact`, built through the real
    /// view so `coil_pair_status_text` reads the same `depth_mm` / `lower_bound` the
    /// panel does. Coil family is irrelevant to the status formatter, so both coils
    /// are frame-less bananas.
    fn coil_pair_row(gap_mm: f32, overlapping: bool, regions: Vec<ContactRegion>) -> CoilPairRow {
        let coils = CoilSet::from_coils(vec![
            Coil::new("a".to_string(), Vec::new()),
            Coil::new("b".to_string(), Vec::new()),
        ]);
        let view = build_coil_pair_view(
            &coils,
            vec![PairContact {
                a: "a".to_string(),
                b: "b".to_string(),
                contact: Contact {
                    gap_mm,
                    witness: None,
                    overlapping,
                },
                regions,
            }],
        );
        view.rows()
            .first()
            .expect("one classified pair row")
            .clone()
    }

    /// Fails against the old formatter: a pre-depth overlapping row carried no
    /// penetration, so every overlap rendered the flat "✕ ≤0.0 mm"; it now surfaces
    /// the region depth as a signed lower bound.
    #[test]
    fn coil_pair_status_text_shows_pair_penetration_depth() {
        let deep = coil_pair_row(
            0.0,
            true,
            vec![ContactRegion {
                representative: [0.0, 0.0, 0.0],
                deepest_mm: Some(4.2),
            }],
        );
        assert_eq!(coil_pair_status_text(&deep).0, "✕ ≤-4.2 mm");

        let regionless = coil_pair_row(0.0, true, Vec::new());
        assert_eq!(coil_pair_status_text(&regionless).0, "✕ ≤0.0 mm");

        let near = coil_pair_row(0.5, false, Vec::new());
        assert_eq!(coil_pair_status_text(&near).0, "△ 0.5 mm");
    }

    /// A literal cross-family (banana↔umbilic) pair row for the HUD-list helpers.
    fn cross_pair_row(a: &str, b: &str, severity: CoilPairSeverity, gap_mm: f32) -> CoilPairRow {
        CoilPairRow {
            a: a.to_string(),
            b: b.to_string(),
            family_a: CoilFamily::Umbilic,
            family_b: CoilFamily::Banana,
            pair_family: hbt_clearance_core::CoilPairFamily::CrossType,
            cross_type: true,
            severity,
            gap_mm,
            overlapping: severity == CoilPairSeverity::Hit,
            witness: None,
            depth_mm: None,
            lower_bound: false,
        }
    }

    #[test]
    fn loaded_design_badge_shows_precomputed_retention_only_when_present() {
        // The retention badge renders as a percentage flagged "(precomputed)" so it
        // can never be read as a live/clearance-responsive value; a design carrying
        // no retention adds no line at all.
        let with_retention =
            LoadedDesignInfo::csv("champion.viewer.json", 10).with_retention(Some(0.9976));
        let mut body = String::new();
        append_loaded_design(&mut body, &with_retention, &DesignLoadStatus::default());
        assert!(
            body.contains("retention   99.8% (precomputed)"),
            "retention badge missing or mislabeled: {body}"
        );

        let no_retention = LoadedDesignInfo::csv("plain.viewer.json", 10);
        let mut body = String::new();
        append_loaded_design(&mut body, &no_retention, &DesignLoadStatus::default());
        assert!(
            !body.contains("retention"),
            "no retention line when the design carries no retention: {body}"
        );
    }

    #[test]
    fn loaded_design_badge_states_vacuum_force_provenance_only_when_present() {
        // When force arrows are drawn, the badge names their coil count and marks
        // them vacuum-only/schematic so they are never read as structural or
        // plasma-inclusive loads; a design carrying no forces adds no line.
        let forces: Vec<hbt_clearance_core::CoilForce> = (0..10)
            .map(|coil| hbt_clearance_core::CoilForce {
                coil,
                net_force_n: [0.0, 0.0, 0.0],
            })
            .collect();
        let eligible_with_forces = LoadedDesignInfo::csv("champion.viewer.json", 10)
            .with_mounting_layout(Some(
                hbt_clearance_core::BANANA_TIP_MOUNTING_LAYOUT.to_string(),
            ))
            .with_forces(Some(forces.clone()));
        let mut body = String::new();
        append_loaded_design(
            &mut body,
            &eligible_with_forces,
            &DesignLoadStatus::default(),
        );
        assert!(
            body.contains("forces      10 coils · vacuum-only EM (schematic)"),
            "force provenance line missing or mislabeled: {body}"
        );

        // A forces map WITHOUT the mounting layout: the overlay draws no arrows for
        // it, so the badge must not claim arrows are drawn (else it lies).
        let forces_but_ineligible =
            LoadedDesignInfo::csv("plain.viewer.json", 10).with_forces(Some(forces));
        let mut body = String::new();
        append_loaded_design(
            &mut body,
            &forces_but_ineligible,
            &DesignLoadStatus::default(),
        );
        assert!(
            !body.contains("forces"),
            "no forces badge when the design is not mounting-eligible (arrows are skipped): {body}"
        );

        let no_forces = LoadedDesignInfo::csv("plain.viewer.json", 10);
        let mut body = String::new();
        append_loaded_design(&mut body, &no_forces, &DesignLoadStatus::default());
        assert!(
            !body.contains("forces"),
            "no forces line when the design carries no force map: {body}"
        );
    }

    #[test]
    fn hud_cross_row_label_keeps_design_numbers_that_distinguish_pairs() {
        let row = cross_pair_row(
            "json44:coil2",
            "json37:banana_009",
            CoilPairSeverity::Hit,
            0.0,
        );
        // Umbilic (□) side first because it is family_a. Each tag keeps the design
        // number + coil tail, so two same-named coils from different designs (e.g.
        // json44:coil2 vs json47:coil2) never render identical rows — a plain
        // middle-ellipsis would elide exactly the design number.
        assert_eq!(hud_cross_row_label(&row), "□ 44:…il2 ⇄ ■ 37:…009");
    }

    #[test]
    fn hud_cross_coil_tag_compacts_scene_ids_and_falls_back_for_raw_ids() {
        assert_eq!(hud_cross_coil_tag("json37:banana_009"), "37:…009");
        assert_eq!(hud_cross_coil_tag("json47:coil2"), "47:…il2");
        // A short coil id fits whole within the 7-char budget.
        assert_eq!(hud_cross_coil_tag("json5:c1"), "5:c1");
        // Raw (non-scene) ids keep the plain middle-ellipsis.
        assert_eq!(hud_cross_coil_tag("banana_long_name"), "ban…ame");
        assert_eq!(hud_cross_coil_tag("b1"), "b1");
    }

    #[test]
    fn hud_cross_row_click_selects_the_banana_side() {
        // The banana coil is the movable, actionable part — a row click selects it
        // regardless of which side of the pair it sits on.
        let banana_b = cross_pair_row(
            "json44:coil2",
            "json37:banana_009",
            CoilPairSeverity::Hit,
            0.0,
        );
        assert_eq!(hud_cross_row_selected_coil(&banana_b), "json37:banana_009");

        let mut banana_a = banana_b.clone();
        std::mem::swap(&mut banana_a.a, &mut banana_a.b);
        std::mem::swap(&mut banana_a.family_a, &mut banana_a.family_b);
        assert_eq!(hud_cross_row_selected_coil(&banana_a), "json37:banana_009");
    }

    #[test]
    fn cross_family_summary_text_swaps_prose_for_counts_and_keeps_a_clear_verdict() {
        let clear = CrossFamilySummary {
            closest: cross_pair_row("u", "b", CoilPairSeverity::Clear, 12.34),
            touching: 0,
            near: 0,
            total: 4,
        };
        let mut body = String::new();
        append_cross_family_summary(&mut body, &clear);
        assert_eq!(body, "■ banana ⇄ □ umbilic\nclear · closest 12.3 mm");

        let failing = CrossFamilySummary {
            closest: cross_pair_row("u", "b", CoilPairSeverity::Hit, 0.0),
            touching: 4,
            near: 2,
            total: 30,
        };
        let mut body = String::new();
        append_cross_family_summary(&mut body, &failing);
        assert_eq!(body, "■ banana ⇄ □ umbilic\nfailing  4 hit · 2 near");
    }

    /// A design with a given id whose single coil id maps it to `json{id+1}:` in the
    /// scene-id scheme the violation rollup parses.
    fn design(id: LoadedDesignId, name: &str) -> LoadedJsonDesign {
        LoadedJsonDesign {
            id,
            visible: true,
            info: LoadedDesignInfo::csv(name, 1),
            params: Params::default(),
            coils: CoilSet::default(),
            flux_surfaces: Vec::new(),
            source_path: None,
            source_paths: Vec::new(),
        }
    }

    /// A hardware report flagging `json{design_id+1}:coil` at the given severity, for
    /// the worst-violation-first ordering tests.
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
                    regions: Vec::new(),
                    target_convex: true,
                }],
            },
        }
    }

    /// The four-design fixture shared by the ordering tests, in load order:
    /// clear, hit, near, hit.
    fn ordering_fixture() -> Vec<LoadedJsonDesign> {
        vec![
            design(0, "clear"),
            design(1, "hit-a"),
            design(2, "near"),
            design(3, "hit-b"),
        ]
    }

    fn ordered_names<'a>(designs: &'a [&'a LoadedJsonDesign]) -> Vec<&'a str> {
        designs
            .iter()
            .map(|d| d.info.source_name.as_str())
            .collect()
    }

    #[test]
    fn matrix_hover_key_must_belong_to_visible_selection_and_view() {
        let coils = CoilSet::from_coils(vec![
            Coil::new("a".to_string(), Vec::new()),
            Coil::new("b".to_string(), Vec::new()),
            Coil::new("c".to_string(), Vec::new()),
        ]);
        let view = build_coil_pair_view(
            &coils,
            vec![PairContact {
                a: "a".to_string(),
                b: "b".to_string(),
                contact: Contact {
                    gap_mm: 1.0,
                    witness: None,
                    overlapping: false,
                },
                regions: Vec::new(),
            }],
        );
        let selected = vec!["a".to_string(), "b".to_string()];

        assert!(hover_key_available_for_matrix(
            &CoilPairKey::new("a", "b"),
            &selected,
            &view
        ));
        assert!(!hover_key_available_for_matrix(
            &CoilPairKey::new("a", "c"),
            &selected,
            &view
        ));
        assert!(!hover_key_available_for_matrix(
            &CoilPairKey::new("a", "b"),
            &["a".to_string()],
            &view
        ));
    }

    #[test]
    fn design_list_orders_by_load_order_ignoring_violation_severity() {
        // worst_violation_first OFF: the list must stay in load order regardless of
        // severity — a hit never jumps above an earlier-loaded clear — so a row cannot
        // move when its checkbox is toggled or a report lands. Severity reports are
        // present to prove they do not perturb the order.
        let designs = ordering_fixture();
        let hardware = HardwareContacts(Some(vec![
            violation(0, HardwareSeverity::Clear),
            violation(1, HardwareSeverity::Hit),
            violation(2, HardwareSeverity::Near),
            violation(3, HardwareSeverity::Hit),
        ]));

        let order = order_designs_for_list(&designs, &hardware, false, false);
        assert_eq!(
            ordered_names(&order),
            vec!["clear", "hit-a", "near", "hit-b"]
        );
    }

    #[test]
    fn design_list_newest_loaded_first_reverses_the_load_order() {
        // worst_violation_first OFF, newest-loaded first: the whole list reverses by
        // load order (newest id first), still independent of severity.
        let designs = ordering_fixture();

        let order = order_designs_for_list(&designs, &HardwareContacts(None), false, true);
        assert_eq!(
            ordered_names(&order),
            vec!["hit-b", "near", "hit-a", "clear"]
        );
    }

    #[test]
    fn design_list_worst_violation_first_surfaces_hits_keeping_load_order_in_ties() {
        // worst_violation_first ON: the two hits surface first (in load order: hit-a
        // before hit-b), then the near, then the clear.
        let designs = ordering_fixture();
        let hardware = HardwareContacts(Some(vec![
            violation(0, HardwareSeverity::Clear),
            violation(1, HardwareSeverity::Hit),
            violation(2, HardwareSeverity::Near),
            violation(3, HardwareSeverity::Hit),
        ]));

        let order = order_designs_for_list(&designs, &hardware, true, false);
        assert_eq!(
            ordered_names(&order),
            vec!["hit-a", "hit-b", "near", "clear"]
        );
    }

    #[test]
    fn design_list_worst_violation_first_breaks_ties_by_newest_loaded() {
        // worst_violation_first ON with newest-loaded first: severity still leads, but
        // the two same-severity hits now surface newest-loaded first (hit-b before
        // hit-a); the near and clear keep their ranked positions.
        let designs = ordering_fixture();
        let hardware = HardwareContacts(Some(vec![
            violation(0, HardwareSeverity::Clear),
            violation(1, HardwareSeverity::Hit),
            violation(2, HardwareSeverity::Near),
            violation(3, HardwareSeverity::Hit),
        ]));

        let order = order_designs_for_list(&designs, &hardware, true, true);
        assert_eq!(
            ordered_names(&order),
            vec!["hit-b", "hit-a", "near", "clear"]
        );
    }

    #[test]
    fn design_list_worst_violation_first_sinks_hidden_designs_below_visible_ones() {
        // Visibility gates the severity lookup, so a hidden design is rank `Hidden`
        // and sinks to the bottom under worst-first — even when its own (ignored)
        // report is a hit. Proves a hidden hit never jumps above a visible clear.
        let mut hidden_hit = design(0, "hidden");
        hidden_hit.visible = false;
        let designs = vec![hidden_hit, design(1, "clear"), design(2, "hit")];
        let hardware = HardwareContacts(Some(vec![
            violation(0, HardwareSeverity::Hit),
            violation(1, HardwareSeverity::Clear),
            violation(2, HardwareSeverity::Hit),
        ]));

        let order = order_designs_for_list(&designs, &hardware, true, false);
        assert_eq!(ordered_names(&order), vec!["hit", "clear", "hidden"]);
    }

    #[test]
    fn design_list_worst_violation_first_before_report_keeps_load_order_above_hidden() {
        // Before any report lands (`HardwareContacts::None`) every visible design is
        // `Checking` (equal rank), so worst-first falls back to load order among them,
        // with a hidden design (rank `Hidden`) still last.
        let mut hidden = design(1, "hidden");
        hidden.visible = false;
        let designs = vec![design(0, "a"), hidden, design(2, "b")];

        let order = order_designs_for_list(&designs, &HardwareContacts(None), true, false);
        assert_eq!(ordered_names(&order), vec!["a", "b", "hidden"]);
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

    /// The responsive contract of [`spawn_right_column`]: one absolutely-positioned
    /// container holds a `flex_grow` tools scroll region (with `min_height: 0` so the
    /// scroll resolves) above a non-growing, height-capped HUD scroll panel. If the
    /// refactor ever dropped the grow, the `min_height: 0`, or the HUD cap, the design
    /// list would clip on short windows again — this catches that structurally.
    #[test]
    fn right_column_grows_tools_over_a_capped_hud() {
        let mut app = App::new();
        app.add_systems(Startup, |mut commands: Commands| {
            spawn_right_column(&mut commands, &Params::default());
        });
        app.update();

        let world = app.world_mut();
        let nodes: Vec<Node> = world.query::<&Node>().iter(world).cloned().collect();

        assert!(
            nodes
                .iter()
                .any(|n| n.position_type == PositionType::Absolute
                    && n.flex_direction == FlexDirection::Column
                    && n.row_gap == px(RIGHT_COLUMN_GAP)
                    && matches!(n.top, Val::Px(_))
                    && matches!(n.bottom, Val::Px(_))),
            "the absolute flex-column container must be anchored top+bottom so it has a \
             definite height — that is what lets the tools panel's flex-grow scroll \
             region resolve instead of clipping"
        );
        assert!(
            nodes.iter().any(|n| n.flex_grow > 0.0
                && n.min_height == px(0.0)
                && n.overflow.y == OverflowAxis::Scroll),
            "a flex-grow scroll region with min_height 0 must exist so the tools list \
             scrolls instead of clipping"
        );
        assert!(
            nodes.iter().any(|n| n.flex_shrink == 0.0
                && matches!(n.max_height, Val::Percent(_))
                && n.overflow.y == OverflowAxis::Scroll),
            "the HUD must be a non-shrinking, height-capped scroll panel"
        );
        assert!(
            nodes
                .iter()
                .any(|n| n.flex_wrap == FlexWrap::Wrap && n.flex_shrink == 0.0),
            "the action button bar must be pinned (flex_shrink 0), not in the scroll region"
        );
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
    fn loaded_design_row_label_exposes_single_surface_volume() {
        let mut design = design(0, "HBT_105995_06 (1).viewer.json");
        design.info.coil_count = 0;
        design.flux_surfaces.push(FluxSurfaceDisplay {
            id: "eqdsk_lcfs".to_string(),
            volume_label: Some(0.4254335960268311),
            visible: true,
            opacity: 0.34,
        });

        let label = loaded_design_row_label(&design);

        assert!(
            label.contains("0 coils · volume 0.425434"),
            "single-surface row should show the volume without expanding: {label}"
        );
    }

    /// A `LoadedJsonDesigns` holding `names[i]` under design id `i`, matching the
    /// ids `CoincidentVisibleDesigns` reports.
    fn loaded_designs(names: &[&str]) -> LoadedJsonDesigns {
        let mut loaded = LoadedJsonDesigns::default();
        for (index, name) in names.iter().enumerate() {
            loaded.designs.push(design(index as LoadedDesignId, name));
        }
        loaded
    }

    #[test]
    fn the_coincidence_warning_names_both_designs_their_stacked_coils_and_the_way_out() {
        let text = coincident_designs_warning_text(
            &[CoincidentDesignPair {
                design_a: 0,
                design_b: 1,
                coil_count: 10,
            }],
            &loaded_designs(&["run_a.viewer.json", "run_b.viewer.json"]),
        );

        assert_eq!(
            text.as_deref(),
            Some(
                "⚠ 10 coincident coils: run_a.viewer.json and run_b.viewer.json draw \
                 on top of each other — Solo one to compare."
            ),
            "the warning must name the count, both designs, and the Solo remedy"
        );
    }

    #[test]
    fn identically_named_designs_are_told_apart_by_their_scene_prefix() {
        let text = coincident_designs_warning_text(
            &[CoincidentDesignPair {
                design_a: 0,
                design_b: 1,
                coil_count: 10,
            }],
            &loaded_designs(&["boozer_surface.json", "boozer_surface.json"]),
        );

        assert_eq!(
            text.as_deref(),
            Some(
                "⚠ 10 coincident coils: boozer_surface.json (json1) and \
                 boozer_surface.json (json2) draw on top of each other — Solo one \
                 to compare."
            ),
            "a raw file and its sidecar share a display name; the jsonN prefix \
             is the only handle that says which is which"
        );
    }

    #[test]
    fn the_coincidence_warning_is_absent_when_nothing_coincides() {
        assert_eq!(
            coincident_designs_warning_text(&[], &loaded_designs(&["run_a.json", "run_b.json"])),
            None,
            "no coincident pair means no warning at all, not an empty banner"
        );
    }

    #[test]
    fn a_lone_stacked_coil_reads_singular_and_several_pairs_get_a_line_each() {
        let text = coincident_designs_warning_text(
            &[
                CoincidentDesignPair {
                    design_a: 0,
                    design_b: 1,
                    coil_count: 1,
                },
                CoincidentDesignPair {
                    design_a: 0,
                    design_b: 2,
                    coil_count: 4,
                },
            ],
            &loaded_designs(&["a.json", "b.json", "c.json"]),
        )
        .expect("two coincident pairs warn");

        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one line per design pair: {text}");
        assert!(
            lines[0].starts_with("⚠ 1 coincident coil:"),
            "a single stacked coil must not read as \"1 coils\": {}",
            lines[0]
        );
        assert!(
            lines[1].starts_with("⚠ 4 coincident coils:"),
            "four stacked coils stay plural: {}",
            lines[1]
        );
    }

    #[test]
    fn the_coincidence_warning_shortens_long_design_names_as_the_rows_do() {
        // A design row middle-ellipsizes its filename to fit the ~236 px panel; the
        // warning names the same designs and must not be the one line that overflows.
        let long = "MR=0.905-TF=0.34-LW=0.0005-CCW=100-Order=2.viewer.json";
        let text = coincident_designs_warning_text(
            &[CoincidentDesignPair {
                design_a: 0,
                design_b: 1,
                coil_count: 2,
            }],
            &loaded_designs(&[long, "short.json"]),
        )
        .expect("a coincident pair warns");

        assert!(
            !text.contains(long),
            "the raw {}-char filename must not reach the warning: {text}",
            long.chars().count()
        );
        assert!(
            text.contains(&middle_ellipsize(long, ROW_FILENAME_MAX_CHARS)),
            "the warning must name the design exactly as its row does: {text}"
        );
    }

    #[test]
    fn the_coincidence_warning_appears_and_clears_with_the_reported_pairs() {
        // Drives the real system over three frames: hidden while nothing coincides,
        // shown with the pair's text once one is reported, hidden again once the
        // report empties (a design was hidden or removed).
        let mut app = App::new();
        app.init_resource::<CoincidentVisibleDesigns>()
            .insert_resource(loaded_designs(&["run_a.json", "run_b.json"]))
            .add_systems(Update, sync_coincident_designs_warning);
        let warning = app
            .world_mut()
            .spawn((
                Text::default(),
                Node {
                    display: Display::None,
                    ..default()
                },
                CoincidentDesignsWarning,
            ))
            .id();

        let displayed = |app: &App| {
            let entity = app.world().entity(warning);
            (
                entity.get::<Node>().unwrap().display,
                entity.get::<Text>().unwrap().0.clone(),
            )
        };

        app.update();
        assert_eq!(
            displayed(&app).0,
            Display::None,
            "no coincident pair: the warning stays hidden"
        );

        app.world_mut().resource_mut::<CoincidentVisibleDesigns>().0 = vec![CoincidentDesignPair {
            design_a: 0,
            design_b: 1,
            coil_count: 10,
        }];
        app.update();
        let (display, text) = displayed(&app);
        assert_eq!(display, Display::Flex, "a coincident pair reveals the line");
        assert_eq!(
            text,
            "⚠ 10 coincident coils: run_a.json and run_b.json draw on top of each \
             other — Solo one to compare."
        );

        app.world_mut().resource_mut::<CoincidentVisibleDesigns>().0 = Vec::new();
        app.update();
        assert_eq!(
            displayed(&app).0,
            Display::None,
            "the warning must clear with the pairs, not latch on screen"
        );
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
    fn scrollable_ancestor_resolves_child_hits_to_their_scroll_container() {
        // The regression behind "the panels don't scroll": UI picking blocks lower
        // nodes, so the hovered hit is a row/text child — never the container
        // painted behind it. The wheel must resolve hits upward to the nearest
        // `overflow: scroll_y` ancestor.
        let mut world = World::new();
        let container = world
            .spawn((
                Node {
                    overflow: Overflow::scroll_y(),
                    ..default()
                },
                ScrollPosition::default(),
                ComputedNode::default(),
            ))
            .id();
        let row = world.spawn((Node::default(), ChildOf(container))).id();
        let text = world.spawn((Node::default(), ChildOf(row))).id();
        let orphan = world.spawn(Node::default()).id();

        // Aliased to satisfy clippy's `type_complexity` (the codebase convention).
        type ScrollQueries = (
            Query<'static, 'static, &'static ChildOf>,
            Query<
                'static,
                'static,
                (
                    &'static mut ScrollPosition,
                    &'static Node,
                    &'static ComputedNode,
                ),
            >,
        );
        let mut state: SystemState<ScrollQueries> = SystemState::new(&mut world);
        let (parents, scrollables) = state.get_mut(&mut world);

        // A deep child resolves to the container; the container to itself.
        assert_eq!(
            scrollable_ancestor(text, &parents, &scrollables),
            Some(container)
        );
        assert_eq!(
            scrollable_ancestor(container, &parents, &scrollables),
            Some(container)
        );
        // Outside any scroll region there is nothing to scroll.
        assert_eq!(scrollable_ancestor(orphan, &parents, &scrollables), None);
    }

    /// A coil↔target record with the given key, overlap flag, and gap.
    fn target_contact(key: &str, overlapping: bool, gap_mm: f32) -> HardwareTargetContact {
        HardwareTargetContact {
            target_key: key.to_string(),
            target_label: key.to_string(),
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
            marker: None,
            regions: Vec::new(),
            target_convex: true,
        }
    }

    #[test]
    fn coil_target_rows_cover_the_full_inventory_worst_first_with_explicit_clears() {
        // banana_002's situation from a real report: limiter hit, sensors and
        // vessel near. The inspector must list every static target — the contacted
        // ones worst-first, then the clears in inventory order — so "are we clear
        // of REMC?" is answerable from the UI.
        let violations = vec![HardwareViolation {
            coil: "json1:banana_002".to_string(),
            targets: vec![
                target_contact("sensors", false, 0.5),
                target_contact("limiter", true, 0.0),
                target_contact("vessel", false, 1.0),
            ],
        }];
        let rows = coil_target_rows(&violations, "json1:banana_002").expect("coil in report");

        assert_eq!(rows.len(), HardwareGroup::STATIC_HARDWARE.len());
        assert_eq!(
            (rows[0].0.key(), rows[0].1),
            (
                "limiter",
                TargetRowStatus::Hit {
                    depth_mm: None,
                    lower_bound: false
                }
            )
        );
        assert_eq!(
            (rows[1].0.key(), rows[1].1),
            ("sensors", TargetRowStatus::Near(0.5))
        );
        assert_eq!(
            (rows[2].0.key(), rows[2].1),
            ("vessel", TargetRowStatus::Near(1.0))
        );
        // REMC is an explicit clear row, not an absence.
        assert!(rows
            .iter()
            .any(|(group, status)| group.key() == "remc" && *status == TargetRowStatus::Clear));
        // Clear rows keep the inventory order after the contacted ones.
        let clear_keys: Vec<&str> = rows[3..].iter().map(|(group, _)| group.key()).collect();
        let expected: Vec<&str> = HardwareGroup::STATIC_HARDWARE
            .iter()
            .map(|group| group.key())
            .filter(|key| !["limiter", "sensors", "vessel"].contains(key))
            .collect();
        assert_eq!(clear_keys, expected);

        // A coil the report does not know yet has no rows (still computing).
        assert_eq!(coil_target_rows(&violations, "json1:banana_999"), None);
    }

    #[test]
    fn hardware_contact_rows_list_contacting_coils_worst_first_and_skip_clear_coils() {
        let violations = vec![
            HardwareViolation {
                coil: "json1:a".to_string(),
                targets: vec![target_contact("sensors", false, 2.2)],
            },
            HardwareViolation {
                coil: "json1:b".to_string(),
                targets: vec![target_contact("sensors", true, 0.0)],
            },
            HardwareViolation {
                coil: "json1:c".to_string(),
                targets: Vec::new(),
            },
            HardwareViolation {
                coil: "json1:d".to_string(),
                targets: vec![target_contact("sensors", false, 0.4)],
            },
        ];
        let rows = hardware_contact_rows(&violations, "sensors");
        let order: Vec<&str> = rows.iter().map(|(coil, _)| coil.as_str()).collect();
        // The hit first, then near misses tightest-first; the clear coil is absent.
        assert_eq!(order, vec!["json1:b", "json1:d", "json1:a"]);
    }

    #[test]
    fn design_target_rows_list_every_violated_target_worst_first_with_coil_counts() {
        // The regression behind "only Quartz spools shows in HARDWARE VIOLATIONS":
        // a design whose coils touch several targets must list each one, not an
        // arbitrary single worst record. Spools: 2 hits. Vessel: 1 hit + 2 nears
        // (the hit side wins the row). Sensors: 1 near.
        let hardware = HardwareContacts(Some(vec![
            HardwareViolation {
                coil: "json1:banana_001".to_string(),
                targets: vec![
                    target_contact("vessel", false, 0.5),
                    target_contact("spools", true, 0.0),
                ],
            },
            HardwareViolation {
                coil: "json1:banana_002".to_string(),
                targets: vec![
                    target_contact("sensors", false, 0.4),
                    target_contact("vessel", false, 1.0),
                ],
            },
            HardwareViolation {
                coil: "json1:banana_004".to_string(),
                targets: vec![
                    target_contact("vessel", true, 0.0),
                    target_contact("spools", true, 0.0),
                ],
            },
            // Another design's coil must not leak into design 0's rollup.
            HardwareViolation {
                coil: "json2:banana_001".to_string(),
                targets: vec![target_contact("remc", true, 0.0)],
            },
        ]));

        let rows = design_target_rows(&hardware, 0).expect("report computed");
        let summary: Vec<(&str, TargetRowStatus, usize)> = rows
            .iter()
            .map(|row| (row.label.as_str(), row.status, row.coils))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    "spools",
                    TargetRowStatus::Hit {
                        depth_mm: None,
                        lower_bound: false
                    },
                    2
                ),
                (
                    "vessel",
                    TargetRowStatus::Hit {
                        depth_mm: None,
                        lower_bound: false
                    },
                    1
                ),
                ("sensors", TargetRowStatus::Near(0.4), 1),
            ]
        );

        // No report yet → no rows (the row shows only the "checking" badge).
        assert!(design_target_rows(&HardwareContacts(None), 0).is_none());
    }

    #[test]
    fn design_target_status_text_appends_coil_count_only_when_plural() {
        assert_eq!(
            design_target_status_text(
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
            design_target_status_text(TargetRowStatus::Near(0.4), 2).0,
            "△ 0.4 mm ×2"
        );
        assert_eq!(
            design_target_status_text(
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
    fn design_coil_rows_order_hits_then_nears_and_exclude_other_designs() {
        // Design 0's coils against "vessel": one hit, two near misses (and a clear
        // record, which is no contact). Another design's coil on the same target
        // must not leak in. The expanded child rows list the contacting coils
        // hits-first, then near misses tightest-first.
        let hardware = HardwareContacts(Some(vec![
            HardwareViolation {
                coil: "json1:a".to_string(),
                targets: vec![target_contact("vessel", false, 2.2)],
            },
            HardwareViolation {
                coil: "json1:b".to_string(),
                targets: vec![target_contact("vessel", true, 0.0)],
            },
            HardwareViolation {
                coil: "json1:d".to_string(),
                targets: vec![target_contact("vessel", false, 0.4)],
            },
            // Another design's coil on the same target — excluded by the scene-id
            // filter.
            HardwareViolation {
                coil: "json2:a".to_string(),
                targets: vec![target_contact("vessel", true, 0.0)],
            },
        ]));

        let rows = design_coil_rows(&hardware, 0, "vessel");
        let order: Vec<(&str, TargetRowStatus)> = rows
            .iter()
            .map(|(coil, status)| (coil.as_str(), *status))
            .collect();
        assert_eq!(
            order,
            vec![
                (
                    "json1:b",
                    TargetRowStatus::Hit {
                        depth_mm: None,
                        lower_bound: false
                    }
                ),
                ("json1:d", TargetRowStatus::Near(0.4)),
                ("json1:a", TargetRowStatus::Near(2.2)),
            ]
        );

        // No report yet → no child rows (the row shows only the collapsed chevron).
        assert!(design_coil_rows(&HardwareContacts(None), 0, "vessel").is_empty());
    }

    #[test]
    fn expanded_violation_targets_open_state_survives_rebuild() {
        // The open-state lives in the resource, not on the despawned/respawned rows,
        // so a `(design, target)` key set by a click is still readable after a
        // rebuild reads it back. `toggle` flips; the key is per `(design, target)`.
        let mut expanded = ExpandedViolationTargets::default();
        assert!(!expanded.is_expanded(0, "vessel"));

        expanded.toggle(0, "vessel".to_string());
        assert!(expanded.is_expanded(0, "vessel"));
        // A different design or target is unaffected — the key is the pair.
        assert!(!expanded.is_expanded(1, "vessel"));
        assert!(!expanded.is_expanded(0, "spools"));

        // Toggling again collapses it.
        expanded.toggle(0, "vessel".to_string());
        assert!(!expanded.is_expanded(0, "vessel"));
    }

    #[test]
    fn expanded_designs_default_collapsed_and_toggle_per_design() {
        // Default-empty means every design opens collapsed ("files only"), matching
        // the panel's compact default; the open-state survives row despawn/respawn
        // because it lives in the resource, keyed per design.
        let mut expanded = ExpandedDesigns::default();
        assert!(!expanded.is_expanded(0));

        expanded.toggle(0);
        assert!(expanded.is_expanded(0));
        // A different design is unaffected — the key is the design id alone.
        assert!(!expanded.is_expanded(1));

        // Toggling again collapses it back to files-only.
        expanded.toggle(0);
        assert!(!expanded.is_expanded(0));
    }

    #[test]
    fn ui_plugin_overwrites_the_default_font_id_with_bundled_dejavu() {
        // `TextFont { ..default() }` resolves to `AssetId::<Font>::default()`, where
        // Bevy's `TextPlugin` registers its symbol-poor embedded font. The override in
        // `UiPlugin::build` cures the tofu only by *displacing* whatever font occupies
        // that id with the bundled DejaVu Sans — appending at a different id would not.
        // So pre-seed the default id with a non-DejaVu sentinel (standing in for Bevy's
        // embedded font), run `UiPlugin::build` over it (no `AssetPlugin`/IO needed —
        // build touches no other resource), and assert the default-id asset is now
        // DejaVu, by byte length (the embedded `FiraMono-subset.ttf` is a different,
        // smaller file). Guards a wrong-id regression (the sentinel would survive),
        // swapped/corrupt-asset (`build` runs `try_from_bytes(..).expect(..)`), and that
        // the insert overwrites rather than appends. The orthogonal risk — a `build_app`
        // plugin-order change letting `TextPlugin` re-register *after* `UiPlugin` — is
        // covered by the `HBT_SMOKE` boot harness, which runs the real plugin list.
        // (Glyph coverage of the codepoints drawn is verified out-of-band, fonttools.)
        use bevy::asset::{AssetId, Assets};
        use std::sync::Arc;
        let mut fonts = Assets::<Font>::default();
        fonts
            .insert(
                AssetId::<Font>::default(),
                Font {
                    data: Arc::new(vec![0u8]),
                },
            )
            .expect("seed the default-id sentinel font");
        let mut app = App::new();
        app.insert_resource(fonts);
        app.add_plugins(UiPlugin);
        let installed = app
            .world()
            .resource::<Assets<Font>>()
            .get(AssetId::<Font>::default())
            .expect("UiPlugin must keep a font at the default id");
        assert_eq!(
            installed.data.len(),
            include_bytes!("../assets/fonts/DejaVuSans.ttf").len(),
            "UiPlugin must overwrite the default-id font with bundled DejaVu Sans"
        );
    }

    #[test]
    fn machine_coords_match_hand_computed_cylindrical_values() {
        // R = √(1² + 1²) = √2, φ = atan2(1, 1) = 45°, Z passes through.
        let (r, phi, z) = machine_coords([1.0, 1.0, 0.5]);
        assert!((r - std::f32::consts::SQRT_2).abs() < 1e-5, "R = {r}");
        assert!((phi - 45.0).abs() < 1e-4, "φ = {phi}");
        assert!((z - 0.5).abs() < 1e-6, "Z = {z}");

        // A negative-y point on the +x side pins the sign convention: φ ∈ (−180, 180]
        // is negative below the x-axis (here −45°), not 315°.
        let (_, phi_neg, _) = machine_coords([1.0, -1.0, 0.0]);
        assert!((phi_neg - -45.0).abs() < 1e-4, "φ = {phi_neg}");
        // The −x axis with a tiny +y reads near +180°, the upper end of the range.
        let (_, phi_pos_pi, _) = machine_coords([-1.0, f32::EPSILON, 0.0]);
        assert!(phi_pos_pi > 179.9, "φ = {phi_pos_pi}");
    }

    #[test]
    fn format_machine_coords_renders_the_signed_readout() {
        assert_eq!(
            format_machine_coords((0.92, 134.2, 0.18)),
            "R 0.920 m · φ 134.2° · Z +0.180 m"
        );
        // Z below mid carries its sign so above/below reads at a glance.
        assert_eq!(
            format_machine_coords((0.5, -45.0, -0.2)),
            "R 0.500 m · φ -45.0° · Z -0.200 m"
        );
    }

    #[test]
    fn contact_witness_midpoint_prefers_marker_then_witness_then_none() {
        let witness = Witness {
            on_a: [1.0, 1.0, 0.0],
            on_b: [3.0, 3.0, 1.0],
        };
        let marker = Witness {
            on_a: [0.0, 0.0, 0.0],
            on_b: [2.0, 4.0, 0.6],
        };

        // Marker present → marker midpoint (the projection near the hit region).
        let with_marker = HardwareTargetContact {
            marker: Some(marker),
            contact: Contact {
                gap_mm: 0.0,
                witness: Some(witness),
                overlapping: true,
            },
            ..target_contact("vessel", true, 0.0)
        };
        assert_eq!(
            contact_witness_midpoint(&with_marker),
            Some([1.0, 2.0, 0.3])
        );

        // No marker → fall back to the closest-points witness midpoint.
        let witness_only = HardwareTargetContact {
            marker: None,
            contact: Contact {
                gap_mm: 3.0,
                witness: Some(witness),
                overlapping: false,
            },
            ..target_contact("vessel", false, 3.0)
        };
        assert_eq!(
            contact_witness_midpoint(&witness_only),
            Some([2.0, 2.0, 0.5])
        );

        // Neither → no coordinate line.
        assert_eq!(
            contact_witness_midpoint(&target_contact("vessel", true, 0.0)),
            None
        );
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
        // The clear row states the gap bound from the SSOT threshold, compact
        // enough that the longest target label keeps the row on one line.
        assert_eq!(target_status_text(TargetRowStatus::Clear).0, "✓ >5 mm");
    }

    /// A hit record whose extracted regions carry the given penetration depths.
    fn target_contact_with_regions(key: &str, depths: &[f32]) -> HardwareTargetContact {
        let mut record = target_contact(key, true, 0.0);
        record.regions = depths
            .iter()
            .map(|&deepest_mm| hbt_clearance_core::ContactRegion {
                representative: [1.0, 0.0, 0.0],
                deepest_mm: Some(deepest_mm),
            })
            .collect();
        record
    }

    #[test]
    fn hit_rows_carry_the_deepest_penetration_across_coils_and_sort_deepest_first() {
        // Two coils hit the vessel 2.0 mm and 6.5 mm deep; the design row reports
        // the worst (6.5) over both coils, and per-row ordering puts deeper hits
        // above shallower and region-less ones.
        let hardware = HardwareContacts(Some(vec![
            HardwareViolation {
                coil: "json1:banana_001".to_string(),
                targets: vec![target_contact_with_regions("vessel", &[2.0])],
            },
            HardwareViolation {
                coil: "json1:banana_004".to_string(),
                targets: vec![target_contact_with_regions("vessel", &[6.5, 1.0])],
            },
        ]));
        let rows = design_target_rows(&hardware, 0).expect("report computed");
        assert_eq!(
            (rows[0].label.as_str(), rows[0].status, rows[0].coils),
            (
                "vessel",
                TargetRowStatus::Hit {
                    depth_mm: Some(6.5),
                    lower_bound: false
                },
                2
            )
        );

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
            std::cmp::Ordering::Less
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
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn design_row_carries_the_lower_bound_qualifier_through_the_per_coil_rollup() {
        // The lower-bound flag must survive the design-panel aggregation, not only
        // the single-row path: two coils hit a NON-convex target (2.0 and 6.5 mm);
        // the rolled-up row must report the worst depth flagged as a lower bound and
        // render `✕ ≤-6.5 mm ×2`. Guards the `!first.target_convex` term in
        // `design_target_row` — drop or invert it and this is the only test that fails.
        let mut a = target_contact_with_regions("vessel", &[2.0]);
        let mut b = target_contact_with_regions("vessel", &[6.5, 1.0]);
        a.target_convex = false;
        b.target_convex = false;
        let hardware = HardwareContacts(Some(vec![
            HardwareViolation {
                coil: "json1:banana_001".to_string(),
                targets: vec![a],
            },
            HardwareViolation {
                coil: "json1:banana_004".to_string(),
                targets: vec![b],
            },
        ]));
        let rows = design_target_rows(&hardware, 0).expect("report computed");
        assert_eq!(
            rows[0].status,
            TargetRowStatus::Hit {
                depth_mm: Some(6.5),
                lower_bound: true
            }
        );
        assert_eq!(
            design_target_status_text(rows[0].status, rows[0].coils).0,
            "✕ ≤-6.5 mm ×2"
        );
    }

    #[test]
    fn depth_bearing_hit_status_reads_as_a_negative_gap() {
        assert_eq!(
            target_status_text(TargetRowStatus::Hit {
                depth_mm: Some(4.2),
                lower_bound: false
            })
            .0,
            "✕ -4.2 mm"
        );
        assert_eq!(
            design_target_status_text(
                TargetRowStatus::Hit {
                    depth_mm: Some(4.2),
                    lower_bound: false
                },
                8
            )
            .0,
            "✕ -4.2 mm ×8"
        );
    }

    #[test]
    fn lower_bound_hit_status_prefixes_the_depth_with_at_most_negative() {
        // A non-convex target's depth is only a lower bound: the true gap is at most
        // this (at least this deep), rendered `≤-`. The coil-count suffix still rides
        // along on the design-panel variant.
        assert_eq!(
            target_status_text(TargetRowStatus::Hit {
                depth_mm: Some(4.2),
                lower_bound: true
            })
            .0,
            "✕ ≤-4.2 mm"
        );
        assert_eq!(
            design_target_status_text(
                TargetRowStatus::Hit {
                    depth_mm: Some(4.2),
                    lower_bound: true
                },
                8
            )
            .0,
            "✕ ≤-4.2 mm ×8"
        );
    }

    #[test]
    fn deepest_region_index_picks_the_worst_region_and_defaults_to_zero() {
        let record = target_contact_with_regions("vessel", &[2.0, 6.5, 1.0]);
        assert_eq!(deepest_region_index(&record), 1);
        assert_eq!(
            deepest_region_index(&target_contact("vessel", true, 0.0)),
            0
        );
    }

    #[test]
    fn region_glyph_uses_circled_digits_then_plain_ordinals() {
        assert_eq!(region_glyph(0), "①");
        assert_eq!(region_glyph(8), "⑨");
        assert_eq!(region_glyph(9), "10.");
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
        let clearance_report = Clearance(Some(hbt_clearance_core::compute(&coils.0, &params.0)));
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
            .init_resource::<CoilPairView>()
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
                frames: None,
                section: None,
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
            degraded: Vec::new(),
            coil_coil: Vec::new(),
            coil_vessel: Vec::new(),
            coil_shell: Vec::new(),
            cc_min_mm: 100.0,
            cc_min_pair: [String::new(), String::new()],
            vessel_min_mm: 100.0,
            shell_min_mm: 100.0,
        };
        assert_eq!(interference_severity(&itf, &params), Severity::Ok);
        // Coil-coil under the SURFACE-gap spec is a caution.
        itf.cc_min_mm = (params.cc_surface_limit_mm as f32) - 0.5;
        assert_eq!(interference_severity(&itf, &params), Severity::Near);
        // Any real overlap (gap ≤ 0) is a hit.
        itf.vessel_min_mm = 0.0;
        assert_eq!(interference_severity(&itf, &params), Severity::Hit);
    }

    /// The swept-solid gate is the ~2 mm metal-to-metal spec, NOT the ~46 mm
    /// centerline `cc_limit_mm`. Judging the surface gap by the centerline
    /// threshold made a compliant design (gap above spec, far below 46 mm)
    /// read Near, so no real design could ever read Ok.
    #[test]
    fn the_swept_solid_gate_is_the_surface_spec_not_the_centerline_limit() {
        let params = Params::default();
        assert_eq!(params.cc_surface_limit_mm, 2.0);
        assert!(
            params.cc_limit_mm > 40.0,
            "the centerline limit is bracket-width scale; the two must not be confused"
        );
        let itf = |cc: f32| InterferenceReport {
            degraded: Vec::new(),
            coil_coil: Vec::new(),
            coil_vessel: Vec::new(),
            coil_shell: Vec::new(),
            cc_min_mm: cc,
            cc_min_pair: [String::new(), String::new()],
            vessel_min_mm: 100.0,
            shell_min_mm: 100.0,
        };
        // 2.11 mm — the CLOCK_C rectangle figure — clears the 2 mm spec.
        assert_eq!(interference_severity(&itf(2.1125), &params), Severity::Ok);
        // 1.74 mm — the same design at the measured shape — is under spec.
        assert_eq!(interference_severity(&itf(1.7394), &params), Severity::Near);
        // Exactly at spec is compliant; a hair under is not.
        assert_eq!(interference_severity(&itf(2.0), &params), Severity::Ok);
        assert_eq!(interference_severity(&itf(1.999), &params), Severity::Near);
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

    /// The swept-solid HUD block must carry the same honesty as the headline:
    /// an infinite `cc_min_mm` is worded, and degraded coils are counted —
    /// asserted against the real text builder, not a re-implementation.
    #[test]
    fn interference_block_names_no_pairs_and_degraded_coils() {
        let mut itf = InterferenceReport {
            degraded: vec![(
                "json1:banana_001".to_string(),
                vec![("inlet".to_string(), 12)],
            )],
            coil_coil: Vec::new(),
            coil_vessel: Vec::new(),
            coil_shell: Vec::new(),
            cc_min_mm: f32::INFINITY,
            cc_min_pair: [String::new(), String::new()],
            vessel_min_mm: 4.0,
            shell_min_mm: 6.0,
        };
        let text = interference_block_text(&itf);
        assert!(text.contains("coil-coil   no audited pairs"));
        assert!(text.contains("1 coil(s) conductor-only"));
        assert!(!text.contains("∞"));

        itf.cc_min_mm = 7.5;
        itf.degraded.clear();
        let text = interference_block_text(&itf);
        assert!(text.contains("coil-coil   8 mm"));
        assert!(!text.contains("conductor-only"));
    }

    /// An infinite `cc` is "no audited pairs", not a green "∞ mm" — the state a
    /// multi-design scene reaches when only same-family cross-design coils are
    /// visible.
    #[test]
    fn headline_text_names_the_no_audited_pairs_state() {
        let report = clearance(f64::INFINITY, true);
        let text = headline_text(&report);
        assert!(text.contains("Coil-coil (centerline)   no audited pairs"));
        assert!(text.contains("as-built (worst)      no audited pairs"));
        assert!(
            !text.contains("∞"),
            "the sentinel must not leak as a number"
        );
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
        let all = [
            ViolationToggle::IsolateHits,
            ViolationToggle::NearMisses,
            ViolationToggle::ViolationsOnly,
            ViolationToggle::WorstViolationFirst,
            ViolationToggle::NewestLoadedFirst,
        ];
        for toggle in all {
            let mut filter = ViolationFilter::default();
            assert!(!toggle.is_on(&filter));
            toggle.flip(&mut filter);
            assert!(toggle.is_on(&filter), "{:?} should read back on", toggle);
            // Flipping one control must not move any of the others.
            let others_set = all
                .into_iter()
                .filter(|t| *t != toggle)
                .any(|t| t.is_on(&filter));
            assert!(!others_set, "{:?} leaked into another field", toggle);
        }
    }

    #[test]
    fn newest_loaded_first_label_narrows_to_ties_only_under_worst_first() {
        let mut filter = ViolationFilter::default();
        // Off (default): the plain label, since it orders the whole list.
        assert_eq!(
            ViolationToggle::NewestLoadedFirst.contextual_label(&filter),
            "Newest loaded first"
        );
        // Worst-first on: it only breaks ties, so the label says so.
        filter.worst_violation_first = true;
        assert_eq!(
            ViolationToggle::NewestLoadedFirst.contextual_label(&filter),
            "Newest loaded first (ties)"
        );
        // Every other toggle's label is unaffected by worst_violation_first.
        for toggle in [
            ViolationToggle::IsolateHits,
            ViolationToggle::NearMisses,
            ViolationToggle::ViolationsOnly,
            ViolationToggle::WorstViolationFirst,
        ] {
            assert_eq!(toggle.contextual_label(&filter), toggle.label());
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
