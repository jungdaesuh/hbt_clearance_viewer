//! Click-to-select + focus + violation stepping (navigation/UX plan, Phase 3).
//!
//! The HTML viewer let you hover a part; this adds the CAD-grade *inspect* loop on
//! top of the existing picking: click a coil / hardware part / violation marker to
//! select it, `F` to frame the selection, double-click to dolly onto a surface
//! point, `[` / `]` to walk the violations by severity, and an in-scene emissive
//! "pop" + pointer cursor so the selection and hover read at a glance.
//!
//! All of this routes camera motion through [`crate::camera::CameraCommand`] (the
//! camera module owns `EditorCam`; this module never touches it) and reads the
//! violation set straight from [`HardwareContacts`] — the same resource
//! `scene::respawn_violation_markers` spawns its [`ViolationMarker`] entities from —
//! so there is one source of truth for what counts as a violation and where it is.

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::window::{CursorIcon, PrimaryWindow, SystemCursorIcon};

use hbt_clearance_core::{HardwareSeverity, HardwareViolation};

use crate::camera::CameraCommand;
use crate::coil_pairs::{FocusedCoilPair, HoveredCoilPair, SelectedCoils};
use crate::scene::{static_target_key, ViolationMarker};
use crate::state::{CoilTag, FluxSurfaceTag, GroupTag, HardwareContacts, LoadedDesignId};
use crate::ui::PointerOverUi;

/// Wires the selection resources, the click/keyboard handlers, and the in-scene
/// emphasis + cursor feedback.
pub struct SelectionPlugin;

impl Plugin for SelectionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Selected>()
            .init_resource::<Hovered>()
            .init_resource::<ViolationCursor>()
            .init_resource::<FocusedViolation>()
            .init_resource::<LastClick>()
            .add_observer(on_click)
            .add_observer(on_hover_enter)
            .add_observer(on_hover_leave)
            .add_systems(
                Update,
                (
                    rebuild_violation_cursor,
                    selection_key_input,
                    clear_selection_on_empty_click,
                    clear_stale_violation_focus,
                ),
            )
            // `PostUpdate`: after the coil recolour (`coils::apply_color`) and the
            // hardware tint (`scene::tint_hardware_on_violations`) have written the
            // base emissive this frame, so the pop is layered on top of their value
            // and re-captured if they overwrote it (no cross-plugin clobber).
            .add_systems(PostUpdate, (apply_emphasis, apply_hover_cursor));
    }
}

// --- Resources --------------------------------------------------------------

/// What the user has currently selected. A violation-marker click resolves to the
/// **coil** (the actionable, movable part — the thing you'd reposition to clear the
/// violation), not the static target; a coil-mesh click selects that coil; a
/// static-hardware click selects that hardware; an empty-space click clears.
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub enum Selected {
    /// Nothing selected.
    #[default]
    None,
    /// A coil, by its scene coil id (`json{N}:…` for loaded designs, or a raw id).
    Coil(String),
    /// A static-hardware group, by its stable [`crate::state::Group::target_key`].
    Hardware(&'static str),
    /// A flux surface shell, by loaded-design id and per-design surface index.
    Surface {
        design_id: LoadedDesignId,
        surface_index: usize,
    },
}

/// The one `(coil id, static target key, region index)` contact the user
/// explicitly focused — by clicking its marker or stepping the walk with `[` /
/// `]`. The region index names which [`hbt_clearance_core::ContactRegion`] of the
/// pair is focused (`0` for near-misses and region-less contacts). A plain coil /
/// hardware / empty-space selection carries no target, so
/// [`clear_stale_violation_focus`] drops a focus that no longer matches the
/// selected coil, and [`rebuild_violation_cursor`] drops one a recompute resolved.
/// `ui`'s selection inspector reads this to call out *which* hardware the focused
/// marker touches (the marker itself is an unlabeled sphere).
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusedViolation(pub Option<(String, &'static str, usize)>);

/// The entity the pointer is currently over (a selectable mesh), tracked so the
/// hover pop and cursor can be restored on `Pointer<Out>`. Independent of
/// [`Selected`] so hover emphasis never disturbs the sticky selection.
#[derive(Resource, Debug, Clone, Copy, Default)]
struct Hovered(Option<Entity>);

/// The last primary-button click's entity + timestamp, so a second click on the
/// same entity within [`DOUBLE_CLICK_SECS`] is recognised as a double-click (the
/// picker exposes no click count). Reset on a non-primary click.
#[derive(Resource, Debug, Clone, Copy, Default)]
struct LastClick(Option<(Entity, f64)>);

/// Max seconds between two same-entity primary clicks to count as a double-click.
const DOUBLE_CLICK_SECS: f64 = 0.35;

/// A severity-sorted walk over the current report's individual contacts, stepped
/// by `[`/`]`. Rebuilt only when [`HardwareContacts`] changes. Each entry is a
/// `(coil id, static target key, region index)` the cursor can both
/// [`Selected`]-select and focus (via the matching spawned [`ViolationMarker`]) —
/// a hit crossing a surface twice contributes two entries, one per region.
#[derive(Resource, Debug, Clone, Default)]
pub struct ViolationCursor {
    /// `(coil id, target key, region)` worst-first: hits before near-misses, then
    /// by ascending gap, then the deepest region first within one contact.
    entries: Vec<(String, &'static str, usize)>,
    /// Index of the last-stepped entry, or `None` before the first step.
    current: Option<usize>,
}

impl ViolationCursor {
    /// Number of violations in the current walk.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Advance the cursor by `+1` / `-1` (wrapping) and return the newly current
    /// entry, or `None` when there are no violations. The first step from the empty
    /// state lands on the worst (first) entry for `next` and the last for `prev`.
    fn step(&mut self, forward: bool) -> Option<(String, &'static str, usize)> {
        if self.entries.is_empty() {
            self.current = None;
            return None;
        }
        let len = self.entries.len();
        let next = match self.current {
            None => {
                if forward {
                    0
                } else {
                    len - 1
                }
            }
            Some(current) if forward => (current + 1) % len,
            Some(current) => (current + len - 1) % len,
        };
        self.current = Some(next);
        Some(self.entries[next].clone())
    }
}

// --- Severity ordering ------------------------------------------------------

/// Hit > Near > Clear, matching `ui::severity_rank`. Higher is worse, so it sorts
/// the cursor's worst violations first.
fn severity_rank(severity: HardwareSeverity) -> u8 {
    match severity {
        HardwareSeverity::Clear => 0,
        HardwareSeverity::Near => 1,
        HardwareSeverity::Hit => 2,
    }
}

/// Flatten the report into a severity-sorted `(coil, target key, region)` walk:
/// every non-clear contact, expanded to one entry per extracted region (a hit
/// crossing a surface twice is two stops; near-misses and region-less contacts
/// contribute their single region `0`). Worst first: hits before near-misses,
/// tightest gap first within a band, then the deepest region first within one
/// contact. Pure over the report so the ordering is unit-tested directly.
/// `show_near_misses` is intentionally *not* applied here — stepping always walks
/// the full violation set so a near-miss is reachable even when the tint/marker
/// overlay hides it.
fn sorted_violations(violations: &[HardwareViolation]) -> Vec<(String, &'static str, usize)> {
    // (coil, key, region, severity, gap_mm, region depth_mm) per walk stop.
    let mut entries: Vec<(String, &'static str, usize, HardwareSeverity, f32, f32)> = violations
        .iter()
        .flat_map(|violation| {
            violation.targets.iter().filter_map(move |target| {
                let key = static_target_key(&target.target_key)?;
                Some((violation.coil.clone(), key, target))
            })
        })
        .flat_map(|(coil, key, target)| {
            let stops: Vec<(usize, f32)> = if target.regions.is_empty() {
                vec![(0, 0.0)]
            } else {
                target
                    .regions
                    .iter()
                    .enumerate()
                    // A suppressed (non-watertight) depth sorts last in the
                    // deepest-first tiebreak; the value is used only for ordering
                    // (dropped below), never displayed.
                    .map(|(region, r)| (region, r.deepest_mm.unwrap_or(f32::NEG_INFINITY)))
                    .collect()
            };
            stops.into_iter().map(move |(region, depth_mm)| {
                (
                    coil.clone(),
                    key,
                    region,
                    target.severity(),
                    target.contact.gap_mm,
                    depth_mm,
                )
            })
        })
        .collect();
    // Worst severity first, then tightest gap first within a band, then deepest
    // region first; ties broken by (coil, key, region) so the order is
    // deterministic across runs.
    entries.sort_by(|a, b| {
        severity_rank(b.3)
            .cmp(&severity_rank(a.3))
            .then_with(|| a.4.total_cmp(&b.4))
            .then_with(|| b.5.total_cmp(&a.5))
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    entries
        .into_iter()
        .map(|(coil, key, region, _, _, _)| (coil, key, region))
        .collect()
}

/// Rebuild the violation walk when (and only when) the report changes. Resets the
/// cursor position so the next `[`/`]` starts from the new worst violation, and
/// drops a [`FocusedViolation`] the new report no longer lists — a recompute that
/// resolves the focused contact must not leave the inspector calling out a
/// violation that no longer exists.
fn rebuild_violation_cursor(
    hardware: Res<HardwareContacts>,
    mut cursor: ResMut<ViolationCursor>,
    mut focused: ResMut<FocusedViolation>,
) {
    if !hardware.is_changed() {
        return;
    }
    cursor.entries = hardware
        .0
        .as_ref()
        .map(|violations| sorted_violations(violations))
        .unwrap_or_default();
    cursor.current = None;
    if let Some(pair) = &focused.0 {
        if !cursor.entries.contains(pair) {
            focused.0 = None;
        }
    }
}

// --- Click → select ---------------------------------------------------------

/// The component lookups the click resolver needs, bundled so the observer stays
/// within clippy's argument budget (the codebase convention, see `ui::ClickCtx`).
#[derive(SystemParam)]
struct ClickTargets<'w, 's> {
    markers: Query<'w, 's, (&'static ViolationMarker, &'static GlobalTransform)>,
    coils: Query<'w, 's, &'static CoilTag>,
    groups: Query<'w, 's, &'static GroupTag>,
    surfaces: Query<'w, 's, &'static FluxSurfaceTag>,
}

/// The resources + camera channel a click writes, bundled for the same reason.
#[derive(SystemParam)]
struct ClickWrites<'w> {
    time: Res<'w, Time>,
    keys: Res<'w, ButtonInput<KeyCode>>,
    last_click: ResMut<'w, LastClick>,
    selected: ResMut<'w, Selected>,
    focused: ResMut<'w, FocusedViolation>,
    selected_coils: ResMut<'w, SelectedCoils>,
    focused_pair: ResMut<'w, FocusedCoilPair>,
    hovered_pair: ResMut<'w, HoveredCoilPair>,
    camera_cmd: MessageWriter<'w, CameraCommand>,
}

/// Global `Pointer<Click>` observer (mirrors `picking::on_over`): resolve the
/// clicked entity to a `ViolationMarker` / `CoilTag` / static `GroupTag` and write
/// [`Selected`] accordingly. A primary-button double-click additionally dollies onto
/// the surface point under the cursor (the `HitData.position` the picker already
/// computed but `picking` discards), focusing the exact spot rather than the part
/// centre. Empty-space clearing is owned by [`clear_selection_on_empty_click`] (the
/// mesh-picking backend has no window backstop, so an empty click never reaches an
/// observer at all).
fn on_click(mut click: On<Pointer<Click>>, targets: ClickTargets, mut writes: ClickWrites) {
    let entity = click.entity;
    let double = register_click(
        &mut writes.last_click,
        entity,
        click.button,
        writes.time.elapsed_secs_f64(),
    );

    // A violation marker selects its coil and frames the marker (the violation is
    // the thing worth looking at; the coil is what you act on).
    if let Ok((marker, transform)) = targets.markers.get(entity) {
        click.propagate(false);
        *writes.selected = Selected::Coil(marker.coil.clone());
        writes.selected_coils.set_single(marker.coil.clone());
        writes.focused.0 = Some((marker.coil.clone(), marker.target_key, marker.region));
        writes.focused_pair.clear();
        writes.hovered_pair.clear();
        writes
            .camera_cmd
            .write(CameraCommand::Focus(transform.translation()));
        return;
    }

    // A coil mesh selects that coil; a double-click dollies onto the clicked point.
    if let Ok(coil) = targets.coils.get(entity) {
        click.propagate(false);
        writes.focused_pair.clear();
        writes.hovered_pair.clear();
        let multi = multi_select_modifier(writes.keys.as_ref());
        apply_coil_click_selection(
            &coil.id,
            multi,
            &mut writes.selected,
            &mut writes.selected_coils,
        );
        if double && !multi {
            focus_hit_point(&click, &mut writes.camera_cmd);
        }
        return;
    }

    if let Ok(surface) = targets.surfaces.get(entity) {
        click.propagate(false);
        writes.selected_coils.clear();
        writes.focused_pair.clear();
        writes.hovered_pair.clear();
        *writes.selected = Selected::Surface {
            design_id: surface.design_id,
            surface_index: surface.surface_index,
        };
        if double {
            focus_hit_point(&click, &mut writes.camera_cmd);
        }
        return;
    }

    // A static-hardware mesh selects that hardware target. A non-selectable hit
    // (legacy banana frame, CAD/generated overlay coil, context-only umbilic)
    // leaves the selection alone.
    if let Ok(group) = targets.groups.get(entity) {
        if group.0.is_static_hardware() {
            click.propagate(false);
            writes.selected_coils.clear();
            writes.focused_pair.clear();
            writes.hovered_pair.clear();
            *writes.selected = Selected::Hardware(group.0.target_key());
            if double {
                focus_hit_point(&click, &mut writes.camera_cmd);
            }
        }
    }
}

fn multi_select_modifier(keys: &ButtonInput<KeyCode>) -> bool {
    keys.pressed(KeyCode::ShiftLeft)
        || keys.pressed(KeyCode::ShiftRight)
        || keys.pressed(KeyCode::ControlLeft)
        || keys.pressed(KeyCode::ControlRight)
}

fn apply_coil_click_selection(
    coil_id: &str,
    multi: bool,
    selected: &mut Selected,
    selected_coils: &mut SelectedCoils,
) {
    if multi {
        let was_selected = selected_coils.contains(coil_id);
        selected_coils.toggle(coil_id.to_string());
        *selected = if was_selected {
            Selected::None
        } else {
            Selected::Coil(coil_id.to_string())
        };
    } else {
        selected_coils.set_single(coil_id.to_string());
        *selected = Selected::Coil(coil_id.to_string());
    }
}

/// Clear the selection when a left-button press lands on empty *scene* space —
/// detected as "no selectable mesh hovered" via the [`Hovered`] tracker the picking
/// observers maintain. Runs on press (not the `Pointer<Click>` release) so a click
/// that begins over the scene background deselects immediately. A press over a
/// selectable mesh leaves the selection for [`on_click`] to set on release. A press
/// over a UI panel must NOT clear: the selection inspector renders the live
/// selection inside the tools panel, so clearing there would (a) wipe the very rows
/// the user is reading and (b) collapse the inspector mid-press, moving the tool
/// buttons out from under the cursor before release and eating their click.
fn clear_selection_on_empty_click(
    mouse: Res<ButtonInput<MouseButton>>,
    hovered: Res<Hovered>,
    over_ui: Res<PointerOverUi>,
    mut selected: ResMut<Selected>,
    mut selected_coils: ResMut<SelectedCoils>,
    mut focused_pair: ResMut<FocusedCoilPair>,
    mut hovered_pair: ResMut<HoveredCoilPair>,
) {
    if mouse.just_pressed(MouseButton::Left)
        && hovered.0.is_none()
        && !over_ui.0
        && *selected != Selected::None
    {
        *selected = Selected::None;
        selected_coils.clear();
        focused_pair.clear();
        hovered_pair.clear();
    }
}

/// Record a primary-button click and report whether it completes a double-click on
/// the same entity (two primary clicks within [`DOUBLE_CLICK_SECS`]). The second
/// click resets the tracker so a third quick click is a fresh single, matching the
/// platform double-click convention. Non-primary clicks reset the tracker.
fn register_click(
    last_click: &mut LastClick,
    entity: Entity,
    button: PointerButton,
    now: f64,
) -> bool {
    if button != PointerButton::Primary {
        last_click.0 = None;
        return false;
    }
    let double = matches!(
        last_click.0,
        Some((prev, when)) if prev == entity && now - when <= DOUBLE_CLICK_SECS
    );
    last_click.0 = if double { None } else { Some((entity, now)) };
    double
}

/// Frame the surface point under the cursor (the picker's `HitData.position`,
/// already in the render frame). A no-op when the hit carries no position.
fn focus_hit_point(click: &Pointer<Click>, camera_cmd: &mut MessageWriter<CameraCommand>) {
    if let Some(position) = click.hit.position {
        camera_cmd.write(CameraCommand::Focus(position));
    }
}

// --- Hover tracking ---------------------------------------------------------

/// "Is this a selectable mesh" query, aliased to satisfy clippy's `type_complexity`
/// lint (the codebase convention for multi-filter queries, see `camera::FitBounds`).
type SelectableHover<'w, 's> = Query<
    'w,
    's,
    (),
    Or<(
        With<CoilTag>,
        With<GroupTag>,
        With<FluxSurfaceTag>,
        With<ViolationMarker>,
    )>,
>;

/// Track the hovered selectable entity so [`apply_emphasis`] can pop it and
/// [`apply_hover_cursor`] can switch the pointer. Only meshes that carry a
/// `CoilTag` / `GroupTag` / `ViolationMarker` count as hover targets.
fn on_hover_enter(
    over: On<Pointer<Over>>,
    selectable: SelectableHover,
    mut hovered: ResMut<Hovered>,
) {
    if selectable.get(over.entity).is_ok() {
        hovered.0 = Some(over.entity);
    }
}

/// Clear the hovered entity on `Pointer<Out>` (only when leaving the entity we are
/// actually tracking, so a stray `Out` from a sibling never drops a live hover).
fn on_hover_leave(out: On<Pointer<Out>>, mut hovered: ResMut<Hovered>) {
    if hovered.0 == Some(out.entity) {
        hovered.0 = None;
    }
}

// --- Keyboard ---------------------------------------------------------------

/// The transform lookups the keyboard handler frames against (coil + hardware mesh
/// centroids for `F`, marker positions for `[`/`]`), bundled so the system stays
/// within clippy's argument budget.
#[derive(SystemParam)]
struct FocusTargets<'w, 's> {
    coils: Query<'w, 's, (&'static CoilTag, &'static GlobalTransform)>,
    groups: Query<'w, 's, (&'static GroupTag, &'static GlobalTransform)>,
    surfaces: Query<'w, 's, (&'static FluxSurfaceTag, &'static GlobalTransform)>,
    markers: Query<'w, 's, (&'static ViolationMarker, &'static GlobalTransform)>,
}

#[derive(SystemParam)]
struct KeyWrites<'w> {
    cursor: ResMut<'w, ViolationCursor>,
    selected: ResMut<'w, Selected>,
    focused: ResMut<'w, FocusedViolation>,
    selected_coils: ResMut<'w, SelectedCoils>,
    focused_pair: ResMut<'w, FocusedCoilPair>,
    hovered_pair: ResMut<'w, HoveredCoilPair>,
    camera_cmd: MessageWriter<'w, CameraCommand>,
}

/// `F` frames the current selection; `[` / `]` step the violation walk prev/next,
/// each focusing the marker and selecting the coil.
fn selection_key_input(
    keys: Res<ButtonInput<KeyCode>>,
    targets: FocusTargets,
    mut writes: KeyWrites,
) {
    if keys.just_pressed(KeyCode::Escape) {
        *writes.selected = Selected::None;
        writes.focused.0 = None;
        writes.selected_coils.clear();
        writes.focused_pair.clear();
        writes.hovered_pair.clear();
        return;
    }

    if keys.just_pressed(KeyCode::KeyF) {
        if let Some(point) = selection_focus_point(&writes.selected, &targets) {
            writes.camera_cmd.write(CameraCommand::Focus(point));
        }
    }

    let forward = keys.just_pressed(KeyCode::BracketRight);
    let backward = keys.just_pressed(KeyCode::BracketLeft);
    if forward ^ backward {
        if let Some((coil, target_key, region)) = writes.cursor.step(forward) {
            *writes.selected = Selected::Coil(coil.clone());
            writes.focused.0 = Some((coil.clone(), target_key, region));
            writes.selected_coils.set_single(coil.clone());
            writes.focused_pair.clear();
            if let Some(point) = marker_point(&targets, &coil, target_key, region) {
                writes.camera_cmd.write(CameraCommand::Focus(point));
            }
        }
    }
}

/// Drop a violation focus that no longer matches the selection — the focus is only
/// meaningful while its coil *is* the selected coil (a marker click and a `[`/`]`
/// step set both together). Reacting to [`Selected`] changes here keeps the two
/// focus writers as the only places that set it, instead of threading a clear
/// through every other selection writer.
fn clear_stale_violation_focus(selected: Res<Selected>, mut focused: ResMut<FocusedViolation>) {
    if selected.is_changed() && violation_focus_is_stale(&selected, &focused) {
        focused.0 = None;
    }
}

/// Whether a focused violation refers to anything other than the selected coil.
fn violation_focus_is_stale(selected: &Selected, focused: &FocusedViolation) -> bool {
    match (&focused.0, selected) {
        (None, _) => false,
        (Some((coil, _, _)), Selected::Coil(id)) => coil != id,
        (Some(_), _) => true,
    }
}

/// World-space point to frame for the current selection: a coil's mesh centroid or
/// a hardware part's mesh centroid (from its `GlobalTransform`). `None` when nothing
/// is selected or the selected part has no spawned mesh yet.
fn selection_focus_point(selected: &Selected, targets: &FocusTargets) -> Option<Vec3> {
    match selected {
        Selected::None => None,
        Selected::Coil(id) => targets
            .coils
            .iter()
            .find(|(tag, _)| tag.id == *id)
            .map(|(_, transform)| transform.translation()),
        Selected::Hardware(key) => targets
            .groups
            .iter()
            .find(|(tag, _)| tag.0.target_key() == *key)
            .map(|(_, transform)| transform.translation()),
        Selected::Surface {
            design_id,
            surface_index,
        } => targets
            .surfaces
            .iter()
            .find(|(tag, _)| tag.design_id == *design_id && tag.surface_index == *surface_index)
            .map(|(_, transform)| transform.translation()),
    }
}

/// The render-frame point of the spawned marker for a `(coil, target key, region)`,
/// read from the marker entity the scene already holds — so the cursor and the
/// click path frame the identical "hit region (approx.)" location (SSOT). `None`
/// when the marker for that contact has not been spawned (e.g. a clear pair, or a
/// near-miss the marker pass placed under a different key).
fn marker_point(
    targets: &FocusTargets,
    coil: &str,
    target_key: &str,
    region: usize,
) -> Option<Vec3> {
    targets
        .markers
        .iter()
        .find(|(marker, _)| {
            marker.coil == coil && marker.target_key == target_key && marker.region == region
        })
        .map(|(_, transform)| transform.translation())
}

// --- In-scene feedback ------------------------------------------------------

/// Emissive boost added on top of an emphasised entity's base emissive (a soft
/// white "pop" so the selected/hovered part lifts off the scene without recolouring
/// it). Layered additively over whatever the owning recolour/tint system set.
const EMPHASIS_POP: LinearRgba = LinearRgba::rgb(0.18, 0.20, 0.26);

/// One emphasised entity's saved base emissive, so the pop can be removed cleanly.
#[derive(Clone, Copy)]
struct Emphasis {
    entity: Entity,
    /// The base emissive captured before the pop was applied.
    base: LinearRgba,
    /// The emissive value this system last wrote (base + pop), so a value written by
    /// another system since is detected and the base re-captured.
    popped: LinearRgba,
}

#[derive(SystemParam)]
struct EmphasisTargets<'w, 's> {
    coils: Query<'w, 's, (Entity, &'static CoilTag)>,
    groups: Query<'w, 's, (Entity, &'static GroupTag)>,
    surfaces: Query<'w, 's, (Entity, &'static FluxSurfaceTag)>,
    handles: Query<'w, 's, &'static MeshMaterial3d<crate::materials::ClipMaterial>>,
}

/// Apply the additive emissive pop to the selected and hovered coil/hardware
/// meshes, restoring the saved base when emphasis moves off an entity. Runs in
/// `PostUpdate` after the recolour/tint writes; if either of those overwrote an
/// emphasised material this frame, the new value is taken as the fresh base and the
/// pop re-applied — so the pop never fights them and never drifts.
fn apply_emphasis(
    selected: Res<Selected>,
    hovered: Res<Hovered>,
    targets: EmphasisTargets,
    mut materials: ResMut<Assets<crate::materials::ClipMaterial>>,
    mut active: Local<Vec<Emphasis>>,
) {
    let mut wanted: Vec<Entity> = Vec::new();
    for entity in selected_entities(
        &selected,
        &targets.coils,
        &targets.groups,
        &targets.surfaces,
    ) {
        wanted.push(entity);
    }
    if let Some(entity) = hovered.0 {
        if !wanted.contains(&entity) {
            wanted.push(entity);
        }
    }

    // Restore any entity that is no longer emphasised (unless something else has
    // since overwritten the material, in which case leave that owner's value).
    active.retain(|emphasis| {
        if wanted.contains(&emphasis.entity) {
            return true;
        }
        if let Ok(handle) = targets.handles.get(emphasis.entity) {
            if let Some(material) = materials.get_mut(&handle.0) {
                if material.base.emissive == emphasis.popped {
                    material.base.emissive = emphasis.base;
                }
            }
        }
        false
    });

    for entity in wanted {
        let Ok(handle) = targets.handles.get(entity) else {
            continue;
        };
        let Some(material) = materials.get_mut(&handle.0) else {
            continue;
        };
        match active.iter_mut().find(|e| e.entity == entity) {
            // Already emphasised: re-capture the base if an owner overwrote our pop,
            // then re-assert it (idempotent — only writes when it actually drifted).
            Some(emphasis) => {
                if material.base.emissive != emphasis.popped {
                    emphasis.base = material.base.emissive;
                }
                let popped = add(emphasis.base, EMPHASIS_POP);
                if material.base.emissive != popped {
                    material.base.emissive = popped;
                }
                emphasis.popped = popped;
            }
            None => {
                let base = material.base.emissive;
                let popped = add(base, EMPHASIS_POP);
                material.base.emissive = popped;
                active.push(Emphasis {
                    entity,
                    base,
                    popped,
                });
            }
        }
    }
}

/// The mesh entities for a selection: every coil mesh sharing the selected coil id
/// (tube + frame), or every static-hardware mesh sharing the selected target key.
fn selected_entities(
    selected: &Selected,
    coils: &Query<(Entity, &CoilTag)>,
    groups: &Query<(Entity, &GroupTag)>,
    surfaces: &Query<(Entity, &FluxSurfaceTag)>,
) -> Vec<Entity> {
    match selected {
        Selected::None => Vec::new(),
        Selected::Coil(id) => coils
            .iter()
            .filter(|(_, tag)| tag.id == *id)
            .map(|(entity, _)| entity)
            .collect(),
        Selected::Hardware(key) => groups
            .iter()
            .filter(|(_, tag)| tag.0.target_key() == *key)
            .map(|(entity, _)| entity)
            .collect(),
        Selected::Surface {
            design_id,
            surface_index,
        } => surfaces
            .iter()
            .filter(|(_, tag)| tag.design_id == *design_id && tag.surface_index == *surface_index)
            .map(|(entity, _)| entity)
            .collect(),
    }
}

/// Per-channel additive blend of two emissive colours, clamped at 1.0 so a pop over
/// an already-bright tint (e.g. a hit-red hardware part) stays in range.
fn add(base: LinearRgba, pop: LinearRgba) -> LinearRgba {
    LinearRgba::rgb(
        (base.red + pop.red).min(1.0),
        (base.green + pop.green).min(1.0),
        (base.blue + pop.blue).min(1.0),
    )
}

/// Switch the window cursor to a pointer while hovering a selectable mesh, and back
/// to the default otherwise — the standard "this is clickable" affordance.
fn apply_hover_cursor(
    hovered: Res<Hovered>,
    mut windows: Query<&mut CursorIcon, With<PrimaryWindow>>,
) {
    if !hovered.is_changed() {
        return;
    }
    let Ok(mut cursor) = windows.single_mut() else {
        return;
    };
    let icon = if hovered.0.is_some() {
        CursorIcon::System(SystemCursorIcon::Pointer)
    } else {
        CursorIcon::System(SystemCursorIcon::Default)
    };
    if *cursor != icon {
        *cursor = icon;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbt_clearance_core::{Contact, HardwareTargetContact, HardwareViolation};

    fn target(key: &str, severity: HardwareSeverity, gap_mm: f32) -> HardwareTargetContact {
        HardwareTargetContact {
            target_key: key.to_string(),
            target_label: key.to_string(),
            contact: Contact {
                gap_mm,
                witness: None,
                overlapping: severity == HardwareSeverity::Hit,
            },
            severity,
            marker: None,
            regions: Vec::new(),
            target_convex: true,
        }
    }

    #[test]
    fn static_target_key_resolves_only_real_hardware() {
        assert_eq!(static_target_key("vessel"), Some("vessel"));
        // Overlay/context groups are never contact targets, so their keys do not
        // resolve — the cursor skips any stray entry naming them.
        assert_eq!(static_target_key("banana-frame"), None);
        assert_eq!(static_target_key("cad-coils"), None);
        assert_eq!(static_target_key("umbilic"), None);
        assert_eq!(static_target_key("not-a-key"), None);
    }

    #[test]
    fn sorted_violations_put_hits_before_near_and_tightest_gap_first() {
        // Two coils: one hits the vessel (gap 0) and is near sensors (gap 4); the
        // other is near the vessel (gap 1). Expected worst-first order:
        //   1. the hit (severity wins),
        //   2. the near-miss with the tightest gap (vessel, 1),
        //   3. the looser near-miss (sensors, 4).
        let violations = vec![
            HardwareViolation {
                coil: "json1:a".to_string(),
                targets: vec![
                    target("vessel", HardwareSeverity::Hit, 0.0),
                    target("sensors", HardwareSeverity::Near, 4.0),
                ],
            },
            HardwareViolation {
                coil: "json1:b".to_string(),
                targets: vec![target("vessel", HardwareSeverity::Near, 1.0)],
            },
        ];
        let order = sorted_violations(&violations);
        assert_eq!(
            order,
            vec![
                ("json1:a".to_string(), "vessel", 0),
                ("json1:b".to_string(), "vessel", 0),
                ("json1:a".to_string(), "sensors", 0),
            ]
        );
    }

    #[test]
    fn sorted_violations_expand_hit_regions_deepest_first() {
        // A hit that crosses the vessel twice is two walk stops — the deeper
        // region first — so `[`/`]` visits every individual contact point.
        let mut hit = target("vessel", HardwareSeverity::Hit, 0.0);
        hit.regions = vec![
            hbt_clearance_core::ContactRegion {
                representative: [1.0, 0.0, 0.0],
                deepest_mm: Some(2.0),
            },
            hbt_clearance_core::ContactRegion {
                representative: [-1.0, 0.0, 0.0],
                deepest_mm: Some(6.5),
            },
        ];
        let violations = vec![HardwareViolation {
            coil: "json1:a".to_string(),
            targets: vec![hit],
        }];
        assert_eq!(
            sorted_violations(&violations),
            vec![
                ("json1:a".to_string(), "vessel", 1),
                ("json1:a".to_string(), "vessel", 0),
            ]
        );
    }

    #[test]
    fn sorted_violations_skips_non_static_target_keys() {
        // A contact naming a non-hardware key (should never happen for a real report)
        // is dropped rather than crashing the cursor on an unresolvable key.
        let violations = vec![HardwareViolation {
            coil: "json1:a".to_string(),
            targets: vec![
                target("cad-coils", HardwareSeverity::Hit, 0.0),
                target("sensors", HardwareSeverity::Hit, 0.0),
            ],
        }];
        let order = sorted_violations(&violations);
        assert_eq!(order, vec![("json1:a".to_string(), "sensors", 0)]);
    }

    #[test]
    fn cursor_step_wraps_and_starts_at_worst() {
        let mut cursor = ViolationCursor {
            entries: vec![
                ("a".to_string(), "vessel", 0),
                ("b".to_string(), "sensors", 0),
            ],
            current: None,
        };
        // First forward step lands on the worst (index 0); then wraps 0→1→0.
        assert_eq!(cursor.step(true), Some(("a".to_string(), "vessel", 0)));
        assert_eq!(cursor.step(true), Some(("b".to_string(), "sensors", 0)));
        assert_eq!(cursor.step(true), Some(("a".to_string(), "vessel", 0)));
        // Backward from index 0 wraps to the last entry.
        assert_eq!(cursor.step(false), Some(("b".to_string(), "sensors", 0)));
    }

    #[test]
    fn cursor_step_on_empty_is_none() {
        let mut cursor = ViolationCursor::default();
        assert_eq!(cursor.step(true), None);
        assert_eq!(cursor.step(false), None);
        assert!(cursor.is_empty());
    }

    #[test]
    fn ui_press_keeps_selection_but_empty_scene_press_clears_it() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        let mut mouse = ButtonInput::<MouseButton>::default();
        mouse.press(MouseButton::Left);
        world.insert_resource(mouse);
        world.insert_resource(Hovered(None));
        world.insert_resource(crate::ui::PointerOverUi(true));
        world.insert_resource(Selected::Coil("json1:a".to_string()));
        world.insert_resource(SelectedCoils::default());
        world.insert_resource(FocusedCoilPair::default());
        world.insert_resource(HoveredCoilPair::default());

        // A press over a UI panel must keep the selection: the inspector renders
        // the selection inside the tools panel, so clearing here would collapse it
        // mid-press and move the tool buttons out from under the cursor.
        world
            .run_system_once(clear_selection_on_empty_click)
            .expect("system runs");
        assert_eq!(
            *world.resource::<Selected>(),
            Selected::Coil("json1:a".to_string())
        );

        // The same press over empty scene space still deselects.
        world.insert_resource(crate::ui::PointerOverUi(false));
        world
            .resource_mut::<HoveredCoilPair>()
            .set("json1:a", "json1:b");
        world
            .run_system_once(clear_selection_on_empty_click)
            .expect("system runs");
        assert_eq!(*world.resource::<Selected>(), Selected::None);
        assert_eq!(world.resource::<HoveredCoilPair>().0, None);
    }

    #[test]
    fn plain_coil_click_resets_selection_set_to_clicked_coil() {
        let mut selected = Selected::Coil("old".to_string());
        let mut selected_coils = SelectedCoils::default();
        selected_coils.set_many(["old".to_string(), "other".to_string()]);

        apply_coil_click_selection("clicked", false, &mut selected, &mut selected_coils);

        assert_eq!(selected, Selected::Coil("clicked".to_string()));
        assert_eq!(selected_coils.ids(), &["clicked".to_string()]);
    }

    #[test]
    fn modifier_coil_click_toggles_membership_and_never_focuses_another_coil() {
        let mut selected = Selected::Coil("first".to_string());
        let mut selected_coils = SelectedCoils::default();
        selected_coils.set_many(["first".to_string(), "second".to_string()]);

        apply_coil_click_selection("third", true, &mut selected, &mut selected_coils);

        assert_eq!(selected, Selected::Coil("third".to_string()));
        assert_eq!(
            selected_coils.ids(),
            &[
                "first".to_string(),
                "second".to_string(),
                "third".to_string()
            ]
        );

        apply_coil_click_selection("third", true, &mut selected, &mut selected_coils);

        assert_eq!(selected, Selected::None);
        assert_eq!(
            selected_coils.ids(),
            &["first".to_string(), "second".to_string()]
        );
    }

    #[test]
    fn report_recompute_drops_a_focus_it_no_longer_lists() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.insert_resource(ViolationCursor::default());
        world.insert_resource(FocusedViolation(Some((
            "json1:a".to_string(),
            "sensors",
            0,
        ))));
        // The new report resolves the focused sensors contact (only a limiter hit
        // remains), so the focus must not survive to highlight a ghost violation.
        world.insert_resource(HardwareContacts(Some(vec![HardwareViolation {
            coil: "json1:a".to_string(),
            targets: vec![target("limiter", HardwareSeverity::Hit, 0.0)],
        }])));
        world
            .run_system_once(rebuild_violation_cursor)
            .expect("system runs");
        assert_eq!(
            *world.resource::<FocusedViolation>(),
            FocusedViolation(None)
        );

        // A recompute that still lists the focused pair keeps it.
        world.insert_resource(FocusedViolation(Some((
            "json1:a".to_string(),
            "limiter",
            0,
        ))));
        world.insert_resource(HardwareContacts(Some(vec![HardwareViolation {
            coil: "json1:a".to_string(),
            targets: vec![target("limiter", HardwareSeverity::Hit, 0.0)],
        }])));
        world
            .run_system_once(rebuild_violation_cursor)
            .expect("system runs");
        assert_eq!(
            *world.resource::<FocusedViolation>(),
            FocusedViolation(Some(("json1:a".to_string(), "limiter", 0)))
        );
    }

    #[test]
    fn violation_focus_survives_only_its_own_coil_selection() {
        let focus = FocusedViolation(Some(("json1:a".to_string(), "limiter", 0)));
        // The focus stays while its coil is the selected coil…
        assert!(!violation_focus_is_stale(
            &Selected::Coil("json1:a".to_string()),
            &focus
        ));
        // …and goes stale for any other selection state.
        assert!(violation_focus_is_stale(
            &Selected::Coil("json1:b".to_string()),
            &focus
        ));
        assert!(violation_focus_is_stale(
            &Selected::Hardware("vessel"),
            &focus
        ));
        assert!(violation_focus_is_stale(&Selected::None, &focus));
        // An empty focus is never stale, whatever is selected.
        assert!(!violation_focus_is_stale(
            &Selected::None,
            &FocusedViolation::default()
        ));
    }

    #[test]
    fn register_click_detects_same_entity_double_click() {
        let a = Entity::from_raw_u32(1).expect("nonzero entity id");
        let b = Entity::from_raw_u32(2).expect("nonzero entity id");
        let mut last = LastClick::default();

        // First click is a single; a fast second click on the same entity is a double.
        assert!(!register_click(&mut last, a, PointerButton::Primary, 0.0));
        assert!(register_click(&mut last, a, PointerButton::Primary, 0.2));
        // The double resets the tracker, so a third quick click is a fresh single.
        assert!(!register_click(&mut last, a, PointerButton::Primary, 0.3));

        // A second click on a *different* entity is a single, not a double.
        assert!(!register_click(&mut last, a, PointerButton::Primary, 1.0));
        assert!(!register_click(&mut last, b, PointerButton::Primary, 1.1));

        // Too slow → single. And a non-primary click never doubles and clears state.
        assert!(!register_click(&mut last, a, PointerButton::Primary, 2.0));
        assert!(!register_click(
            &mut last,
            a,
            PointerButton::Primary,
            2.0 + 1.0
        ));
        assert!(!register_click(&mut last, a, PointerButton::Secondary, 5.0));
        assert!(!register_click(&mut last, a, PointerButton::Primary, 5.05));
    }

    #[test]
    fn emphasis_add_blends_and_clamps() {
        // A pop over black is just the pop; over a bright hit-red it clamps at 1.0
        // per channel rather than overflowing.
        assert_eq!(add(LinearRgba::BLACK, EMPHASIS_POP), EMPHASIS_POP);
        let clamped = add(LinearRgba::rgb(0.9, 0.95, 0.9), EMPHASIS_POP);
        assert_eq!(clamped, LinearRgba::rgb(1.0, 1.0, 1.0));
    }
}
