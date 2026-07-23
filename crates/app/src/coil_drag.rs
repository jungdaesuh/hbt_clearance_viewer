//! Interactive coil-drag → live geometric clearance recheck (navigation/UX plan,
//! Phase 3).
//!
//! The viewer is a clearance/fit tool, so this lets the user grab one banana coil
//! and nudge it by a small, quantised ±0.25 / ±0.5 mm mount offset and watch the
//! **geometric** clearance report (`scene::recompute_reports`) recheck for the
//! perturbed position. It is a keepout/interference probe — NOT a confinement
//! change (confinement retention rides only on the static Phase-2 badge).
//!
//! State model ([`CoilPerturbation`]): the perturbation is an offset LAYER keyed by
//! coil id, applied to a `pristine` snapshot of the unperturbed coils. Every apply
//! rebuilds `Coils` from `pristine` (never by incremental arithmetic on the live
//! coils), so a reset is `pristine.clone()` — bit-exact even for non-axis-aligned
//! coils — and the loaded artifact is never mutated. `applied` records the CoilSet
//! our own apply last wrote to `Coils`; an exact `Coils.0 != applied` geometry
//! compare each frame detects when an external writer (design load / removal /
//! visibility toggle / session restore) has replaced the dataset, and re-snapshots
//! `pristine` + drops the now-stale layer — no change-tick heuristics.
//!
//! Interaction is gated behind an explicit "move coil" mode (`M`) so normal LMB
//! stays orbit + select; while a coil drag is live the camera's orbit/pan/zoom is
//! suspended (the camera reads [`CoilDrag::is_active`], mirroring its existing
//! `PointerOverUi` gate). A gesture commits only if the pointer actually moved
//! (`moved`), so a stray click can never delete an offset; a lost window focus mid
//! drag cancels the gesture (never commits a phantom nudge). The step is axis-locked
//! to a single machine axis (`R` cylindrical-radial or `Z` vertical, toggled by
//! `X`), so the offset is exactly ±step along that axis with no off-axis drift.

use bevy::picking::hover::HoverMap;
use bevy::picking::pointer::PointerId;
use bevy::prelude::*;
use bevy::window::{CursorIcon, PrimaryWindow, SystemCursorIcon, WindowFocused};
use std::collections::HashMap;

use hbt_clearance_core::{Coil, CoilFamily, CoilSet};

use crate::scene::ViolationMarker;
use crate::state::{
    coil_id_for_solid, CoilSolidTag, CoilTag, Coils, CoilsChanged, FluxSurfaceTag, GroupTag,
};

/// Wires the perturbation state, the coil-drag observers, the frame external-change
/// sync, the keyboard mode/axis/reset controls, the focus-loss cancel, the grab-cursor
/// affordance, and the HUD.
pub struct CoilDragPlugin;

impl Plugin for CoilDragPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MoveCoilMode>()
            .init_resource::<PerturbAxis>()
            .init_resource::<CoilPerturbation>()
            .init_resource::<CoilDrag>()
            // Registered by `DefaultPlugins` through picking in the real app;
            // initialized here so the feature plugin remains valid on a bare App.
            .init_resource::<HoverMap>()
            // Registered by `WindowPlugin` in the real app (re-adding is a no-op);
            // added here so the plugin is self-contained on a bare `App`.
            .add_message::<WindowFocused>()
            .add_observer(on_coil_press)
            .add_observer(on_coil_drag)
            .add_systems(Startup, spawn_perturbation_hud)
            // Chained and ordered: the external-change sync runs first (drops a stale
            // layer before anything reads it), the focus-loss cancel next (so a lost
            // focus never reaches `end_drag`), then the keyboard reset and the commit,
            // and the HUD last so it reflects the final state.
            .add_systems(
                Update,
                (
                    sync_pristine_on_external_change,
                    cancel_drag_on_focus_loss,
                    move_coil_key_input,
                    end_drag,
                    sync_generated_solid_offsets,
                    sync_perturbation_hud,
                )
                    .chain(),
            )
            // Queue cursor arbitration alongside selection's direct `PostUpdate`
            // writer. Deferred commands flush after both systems, so this combined
            // policy wins deterministically before winit reads the icon in `Last`.
            .add_systems(PostUpdate, sync_move_coil_cursor);
    }
}

// --- Tolerance grid ---------------------------------------------------------

/// One quantisation step of the mount-tolerance grid, millimetres (the
/// `array_dR`/`dZ` scale of the mount-tolerance study).
const STEP_MM: f64 = 0.25;

/// Largest offset the grid allows, in steps: ±2 × 0.25 mm = ±0.5 mm. A coil's total
/// offset is clamped to this band so the perturbation stays a small mount nudge.
const MAX_STEPS: i32 = 2;

/// Vertical drag pixels per grid step. A full ±0.5 mm therefore needs a ±100 px
/// drag — coarse enough that the offset snaps cleanly instead of drifting.
const PIXELS_PER_STEP: f32 = 50.0;

// --- Perturbation axis ------------------------------------------------------

/// The machine axis a coil is nudged along. Doubles as the "current axis" resource
/// (toggled by `X`) and the per-coil offset's stored axis.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PerturbAxis {
    /// Cylindrical-radial, outward positive — in the machine's z-up XY plane at the
    /// coil's mean azimuth.
    #[default]
    R,
    /// Machine vertical (z-up +Z), up positive.
    Z,
}

impl PerturbAxis {
    fn label(self) -> &'static str {
        match self {
            PerturbAxis::R => "R",
            PerturbAxis::Z => "Z",
        }
    }

    fn toggled(self) -> Self {
        match self {
            PerturbAxis::R => PerturbAxis::Z,
            PerturbAxis::Z => PerturbAxis::R,
        }
    }

    /// The z-up unit direction of this axis for `coil`. `Z` is the machine vertical;
    /// `R` is the cylindrical-radial (outward) direction at the coil's mean azimuth.
    /// The offset is always built from the `pristine` coil, so the azimuth is the
    /// unperturbed one. A coil sitting on the axis (or empty) has no defined azimuth,
    /// so `R` falls back to +X.
    fn zup_unit(self, coil: &Coil) -> [f64; 3] {
        match self {
            PerturbAxis::Z => [0.0, 0.0, 1.0],
            PerturbAxis::R => {
                let [cx, cy, _] = centroid(coil);
                let r = cx.hypot(cy);
                if r == 0.0 {
                    [1.0, 0.0, 0.0]
                } else {
                    [cx / r, cy / r, 0.0]
                }
            }
        }
    }
}

/// The mean of a coil's centerline points ([0, 0, 0] for an empty coil).
fn centroid(coil: &Coil) -> [f64; 3] {
    let n = coil.points.len();
    if n == 0 {
        return [0.0; 3];
    }
    let sum = coil.points.iter().fold([0.0; 3], |acc, p| {
        [acc[0] + p[0], acc[1] + p[1], acc[2] + p[2]]
    });
    [sum[0] / n as f64, sum[1] / n as f64, sum[2] / n as f64]
}

// --- Perturbation state -----------------------------------------------------

/// A committed per-coil mount offset: a signed number of quarter-millimetre steps
/// along one machine axis, clamped to the tolerance grid (±[`MAX_STEPS`]). Zero is
/// never stored — an unperturbed coil is simply absent from the layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CoilOffset {
    axis: PerturbAxis,
    steps: i32,
}

impl CoilOffset {
    fn millimetres(self) -> f64 {
        self.steps as f64 * STEP_MM
    }

    /// The z-up metre offset vector this represents for `coil` (the pristine coil).
    fn zup_vector(self, coil: &Coil) -> [f64; 3] {
        let magnitude = self.millimetres() * 1e-3;
        let unit = self.axis.zup_unit(coil);
        [
            unit[0] * magnitude,
            unit[1] * magnitude,
            unit[2] * magnitude,
        ]
    }
}

/// The live geometric mount perturbation. The offset layer is applied to `pristine`
/// (the unperturbed coils) to produce `Coils`; `applied` mirrors the last CoilSet our
/// apply wrote there. A clearance/fit probe, NOT a confinement change.
#[derive(Resource, Debug, Clone, Default)]
struct CoilPerturbation {
    /// The unperturbed coils the layer applies to. The reset/rebuild basis, and the
    /// exact restore target. Re-snapshotted whenever an external writer replaces
    /// `Coils`.
    pristine: CoilSet,
    /// The CoilSet our own apply last wrote to `Coils`. `Coils.0 != applied` means an
    /// external writer replaced the dataset under us (exact geometry compare).
    applied: CoilSet,
    /// Committed per-coil offsets, keyed by coil id.
    offsets: HashMap<String, CoilOffset>,
}

impl CoilPerturbation {
    /// One-line HUD summary of the committed layer, or `None` when unperturbed. A
    /// single coil names its id + signed offset; several summarise the count.
    fn summary(&self) -> Option<String> {
        let (id, offset) = self.offsets.iter().next()?;
        if self.offsets.len() == 1 {
            Some(format!(
                "coil {id}  {:+.2} mm {}",
                offset.millimetres(),
                offset.axis.label()
            ))
        } else {
            Some(format!("{} coils perturbed", self.offsets.len()))
        }
    }
}

/// The coils `pristine` produces under `offsets`: each coil translated by its offset
/// vector (an unperturbed coil is cloned unchanged). Built from `pristine` so the
/// result is always exact regardless of the previous applied state.
fn apply_offsets(pristine: &CoilSet, offsets: &HashMap<String, CoilOffset>) -> CoilSet {
    CoilSet::from_coils(
        pristine
            .iter()
            .map(|coil| match offsets.get(&coil.id) {
                Some(offset) => translate_coil(coil, offset.zup_vector(coil)),
                None => coil.clone(),
            })
            .collect(),
    )
}

/// A copy of `coil` with `delta` (z-up metres) added to every centerline point. The
/// per-point cross-section frames are orientations, invariant under translation, so
/// they carry over unchanged.
fn translate_coil(coil: &Coil, delta: [f64; 3]) -> Coil {
    let mut moved = coil.clone();
    for point in &mut moved.points {
        point[0] += delta[0];
        point[1] += delta[1];
        point[2] += delta[2];
    }
    moved
}

/// Rebuild `Coils` from `pristine` + the current `offsets`, record it as `applied`,
/// and signal the recompute. The single writer of the perturbed dataset.
fn rebuild(
    perturbation: &mut CoilPerturbation,
    coils: &mut Coils,
    coils_changed: &mut MessageWriter<CoilsChanged>,
) {
    coils.0 = apply_offsets(&perturbation.pristine, &perturbation.offsets);
    perturbation.applied = coils.0.clone();
    coils_changed.write(CoilsChanged);
}

/// If an external writer replaced `Coils` since our last apply (`Coils.0 != applied`,
/// an exact geometry compare), re-snapshot `pristine` to the fresh dataset and drop
/// the now-stale offset layer. Returns whether a replacement was detected, so a
/// caller about to commit can abandon an edit whose basis just vanished. Leaves
/// `Coils` untouched (the external writer already installed the correct dataset).
fn resync_pristine(perturbation: &mut CoilPerturbation, coils: &Coils) -> bool {
    if coils.0 == perturbation.applied {
        return false;
    }
    perturbation.pristine = coils.0.clone();
    perturbation.applied = coils.0.clone();
    perturbation.offsets.clear();
    true
}

/// Frame external-change sync: drop the perturbation the moment the coil dataset is
/// replaced by anything other than our own apply. Runs first each frame so no later
/// system reads a stale layer. Only writes when a replacement is actually detected.
fn sync_pristine_on_external_change(mut perturbation: ResMut<CoilPerturbation>, coils: Res<Coils>) {
    if coils.0 != perturbation.applied {
        perturbation.pristine = coils.0.clone();
        perturbation.applied = coils.0.clone();
        perturbation.offsets.clear();
    }
}

/// Whether "move coil" mode is on (toggled by the `M` key or the tools-panel
/// "Move coil" button — both flip this one resource, SSOT). Off by default so normal
/// LMB is orbit + select; on, an LMB drag that starts on a coil translates it along
/// the current [`PerturbAxis`] instead of orbiting.
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct MoveCoilMode(bool);

impl MoveCoilMode {
    /// Whether a coil-move gesture may currently start.
    pub fn is_armed(&self) -> bool {
        self.0
    }

    /// Flip the shared keyboard/button mode state.
    pub fn toggle(&mut self) {
        self.0 = !self.0;
    }
}

/// An in-progress coil-drag gesture, live between `Press` and button-release on a
/// coil. It records the target coil, the axis chosen at press, the coil's committed
/// step count at press (so the drag refines the existing offset), the step count the
/// drag has snapped to (previewed in the HUD, committed on release), and whether the
/// pointer actually moved — a gesture that never dragged commits nothing.
#[derive(Debug, Clone)]
struct ActiveDrag {
    coil_id: String,
    axis: PerturbAxis,
    start_steps: i32,
    pending_steps: i32,
    moved: bool,
}

/// The active coil-drag gesture, if any. Read by the camera to suspend orbit while a
/// coil is being dragged (via [`CoilDrag::is_active`]).
#[derive(Resource, Debug, Clone, Default)]
pub struct CoilDrag {
    active: Option<ActiveDrag>,
}

impl CoilDrag {
    /// Whether a coil drag is currently in progress. The camera reads this to
    /// suspend orbit/pan/zoom for the duration of the drag.
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// An active gesture for tests that need `is_active()` true without the picking
    /// stack (e.g. the camera-gate test).
    #[cfg(test)]
    pub(crate) fn active_for_test() -> Self {
        Self {
            active: Some(ActiveDrag {
                coil_id: String::new(),
                axis: PerturbAxis::R,
                start_steps: 0,
                pending_steps: 0,
                moved: false,
            }),
        }
    }
}

// --- Drag input on coils ----------------------------------------------------

/// Snap a drag to the tolerance grid: start from the coil's committed step count and
/// add the drag's vertical travel (screen-up = positive), one step per
/// [`PIXELS_PER_STEP`], clamped to ±[`MAX_STEPS`]. Screen y grows downward, so an
/// upward drag (negative `distance_y`) increases the offset. Pure so the grid snap
/// is unit-tested directly.
fn snap_steps(start_steps: i32, distance_y: f32) -> i32 {
    let dragged = (-distance_y / PIXELS_PER_STEP).round() as i32;
    (start_steps + dragged).clamp(-MAX_STEPS, MAX_STEPS)
}

/// Whether the scene coil id resolves to the one family this mount-nudge tool
/// supports. Shared by the press gate and cursor affordance so they cannot diverge.
fn is_movable_coil(coils: &Coils, id: &str) -> bool {
    coils
        .0
        .get(id)
        .is_some_and(|coil| coil.family() == CoilFamily::Banana)
}

/// Global `Pointer<Press>` observer (mirrors `selection::on_click`): in move mode, a
/// primary-button press on a coil begins a gesture from the coil's committed offset
/// on the current axis. A press that misses a coil, or is not in move mode, leaves
/// the normal orbit + select path untouched. Setting the gesture here (before the
/// camera's `PreUpdate` gate runs) is what suspends orbit for the press.
fn on_coil_press(
    press: On<Pointer<Press>>,
    mode: Res<MoveCoilMode>,
    axis: Res<PerturbAxis>,
    perturbation: Res<CoilPerturbation>,
    coils: Res<Coils>,
    coils_q: Query<&CoilTag>,
    mut drag: ResMut<CoilDrag>,
) {
    if !mode.is_armed() || press.button != PointerButton::Primary {
        return;
    }
    let Ok(tag) = coils_q.get(press.entity) else {
        return;
    };
    if !is_movable_coil(&coils, &tag.id) {
        return;
    }
    // Refine an existing offset only when it is on the same axis; switching axis
    // starts fresh at zero (a coil carries one axis at a time).
    let start_steps = perturbation
        .offsets
        .get(&tag.id)
        .filter(|offset| offset.axis == *axis)
        .map(|offset| offset.steps)
        .unwrap_or(0);
    drag.active = Some(ActiveDrag {
        coil_id: tag.id.clone(),
        axis: *axis,
        start_steps,
        pending_steps: start_steps,
        moved: false,
    });
}

/// Global `Pointer<Drag>` observer: mark the gesture moved and snap its pending step
/// to the grid from the drag's total vertical travel. Bevy routes drag events to the
/// pressed (drag-target) coil, so the gesture is the one this observer updates.
fn on_coil_drag(drag_ev: On<Pointer<Drag>>, mut drag: ResMut<CoilDrag>) {
    if drag_ev.button != PointerButton::Primary || drag.active.is_none() {
        return;
    }
    let Some(active) = drag.active.as_mut() else {
        return;
    };
    active.moved = true;
    active.pending_steps = snap_steps(active.start_steps, drag_ev.distance.y);
}

/// Commit a gesture when the primary button is no longer held. Driven off
/// `ButtonInput` rather than a `Release`/`DragEnd` observer so it fires whether the
/// drag ends on the coil or off it. A gesture that never dragged (`moved == false`)
/// commits nothing — a stray click can never delete an offset. A same-frame external
/// replacement (caught by [`resync_pristine`]) abandons the commit.
fn end_drag(
    mouse: Res<ButtonInput<MouseButton>>,
    mut drag: ResMut<CoilDrag>,
    mut perturbation: ResMut<CoilPerturbation>,
    mut coils: ResMut<Coils>,
    mut coils_changed: MessageWriter<CoilsChanged>,
) {
    if drag.active.is_none() || mouse.pressed(MouseButton::Left) {
        return;
    }
    let Some(active) = drag.active.take() else {
        return;
    };
    if !active.moved {
        return;
    }
    // The dataset was replaced under us this frame → this gesture's basis is gone.
    if resync_pristine(&mut perturbation, &coils) {
        return;
    }
    let old_offset = perturbation.offsets.get(&active.coil_id).copied();
    let new_offset = (active.pending_steps != 0).then_some(CoilOffset {
        axis: active.axis,
        steps: active.pending_steps,
    });
    if new_offset == old_offset {
        return;
    }
    match new_offset {
        Some(offset) => {
            perturbation.offsets.insert(active.coil_id.clone(), offset);
        }
        None => {
            perturbation.offsets.remove(&active.coil_id);
        }
    }
    rebuild(&mut perturbation, &mut coils, &mut coils_changed);
}

/// Keep each loaded design's generated solid on the exact translation applied to
/// its swept clearance geometry. Dynamic generated meshes are spawned at identity
/// under `MachineRoot`, with their vertices already in the machine Z-up frame, so
/// their local translation is the same Z-up offset used by [`translate_coil`].
/// Built-in GLB solids have `design_id == None` and may carry authored node
/// transforms; they are deliberately left untouched.
fn sync_generated_solid_offsets(
    perturbation: Res<CoilPerturbation>,
    mut solids: Query<(&CoilSolidTag, &mut Transform)>,
) {
    if !perturbation.is_changed() {
        return;
    }
    for (solid, mut transform) in &mut solids {
        if solid.design_id.is_none() {
            continue;
        }
        let translation = coil_id_for_solid(&perturbation.pristine, solid)
            .and_then(|coil_id| {
                perturbation
                    .offsets
                    .get(coil_id)
                    .zip(perturbation.pristine.get(coil_id))
            })
            .map(|(offset, coil)| {
                let [x, y, z] = offset.zup_vector(coil);
                Vec3::new(x as f32, y as f32, z as f32)
            })
            .unwrap_or(Vec3::ZERO);
        if transform.translation != translation {
            transform.translation = translation;
        }
    }
}

/// Cancel an in-progress gesture when the window loses focus (mirrors
/// `camera::fly_mode_toggle`'s focus-loss exit). `ButtonInput<MouseButton>` is NOT
/// released on focus loss, so without this an alt-tab while holding LMB would leave
/// the gesture — and the camera suspension — stuck. The gesture is cancelled, never
/// committed: a lost focus is not a deliberate release, so it must not land a nudge.
fn cancel_drag_on_focus_loss(mut focus: MessageReader<WindowFocused>, mut drag: ResMut<CoilDrag>) {
    let lost = focus.read().any(|event| !event.focused);
    if lost && drag.active.is_some() {
        drag.active = None;
    }
}

// --- Keyboard: mode / axis / reset ------------------------------------------

/// `M` toggles move-coil mode, `X` toggles the perturbation axis, `Backspace` resets
/// the whole perturbation layer (restoring the pristine coils, exactly, and
/// rechecking clearance).
fn move_coil_key_input(
    keys: Res<ButtonInput<KeyCode>>,
    mut mode: ResMut<MoveCoilMode>,
    mut axis: ResMut<PerturbAxis>,
    mut perturbation: ResMut<CoilPerturbation>,
    mut coils: ResMut<Coils>,
    mut coils_changed: MessageWriter<CoilsChanged>,
) {
    if keys.just_pressed(KeyCode::KeyM) {
        mode.toggle();
    }
    if keys.just_pressed(KeyCode::KeyX) {
        *axis = axis.toggled();
    }
    // Backspace on wasm can trigger browser history-back; winit preventDefaults key
    // events for the focused canvas, so this stays a reset. (Advisory — noted.)
    if keys.just_pressed(KeyCode::Backspace) && !perturbation.offsets.is_empty() {
        // If an external load landed this frame, the offsets are already stale — drop
        // them (resync) and leave the fresh dataset; otherwise restore pristine.
        if !resync_pristine(&mut perturbation, &coils) {
            perturbation.offsets.clear();
            rebuild(&mut perturbation, &mut coils, &mut coils_changed);
        }
    }
}

// --- Cursor affordance ------------------------------------------------------

/// The window cursor for the current move-coil and hover state: an open hand only
/// over a banana coil that can actually be moved, a closed hand while a nudge drag
/// is live, a pointer over other selectable geometry, and the plain arrow otherwise.
/// The action-bar toggle remains the persistent armed-state signal; the cursor is
/// therefore free to describe the action available at its current location. Pure
/// so the mapping is unit-tested without a window.
fn move_coil_cursor(
    move_mode: bool,
    dragging: bool,
    hovered_selectable: bool,
    hovered_movable_coil: bool,
) -> SystemCursorIcon {
    if dragging {
        SystemCursorIcon::Grabbing
    } else if move_mode && hovered_movable_coil {
        SystemCursorIcon::Grab
    } else if hovered_selectable {
        SystemCursorIcon::Pointer
    } else {
        SystemCursorIcon::Default
    }
}

type CursorHoverTargets<'w, 's> = Query<
    'w,
    's,
    Option<&'static CoilTag>,
    Or<(
        With<CoilTag>,
        With<GroupTag>,
        With<FluxSurfaceTag>,
        With<ViolationMarker>,
    )>,
>;

/// Classify the authoritative mouse hover as selectable and, more specifically,
/// as a banana coil accepted by [`on_coil_press`]. UI nodes block lower scene hits
/// in [`HoverMap`], so the grab hand never leaks onto panels or controls.
fn cursor_hover_state(
    hover_map: &HoverMap,
    targets: &CursorHoverTargets,
    coils: &Coils,
) -> (bool, bool) {
    let Some(hits) = hover_map.get(&PointerId::Mouse) else {
        return (false, false);
    };
    let mut hovered_selectable = false;
    let mut hovered_movable_coil = false;
    for entity in hits.keys() {
        let Ok(coil_tag) = targets.get(*entity) else {
            continue;
        };
        hovered_selectable = true;
        hovered_movable_coil |= coil_tag.is_some_and(|tag| is_movable_coil(coils, &tag.id));
    }
    (hovered_selectable, hovered_movable_coil)
}

/// Drive the primary window's [`CursorIcon`] from the live move-coil state and
/// authoritative picking hover ([`move_coil_cursor`]). coil_drag is the sole cursor
/// authority — its combined hover/move policy also covers the plain pointer/arrow the
/// selection plugin used to write. The write is queued in [`PostUpdate`] as a
/// component entry so it inserts the icon when the window has none yet and otherwise
/// mutates only on a real change, so stable frames do not churn the window component
/// or winit (which consumes the icon in [`Last`]). It recomputes every frame because
/// the hover state is external. A bare `App` with no primary window simply no-ops.
fn sync_move_coil_cursor(
    mode: Res<MoveCoilMode>,
    drag: Res<CoilDrag>,
    hover_map: Res<HoverMap>,
    targets: CursorHoverTargets,
    coils: Res<Coils>,
    windows: Query<Entity, With<PrimaryWindow>>,
    mut commands: Commands,
) {
    let (hovered_selectable, hovered_movable_coil) =
        cursor_hover_state(&hover_map, &targets, &coils);
    let desired = CursorIcon::System(move_coil_cursor(
        mode.is_armed(),
        drag.is_active(),
        hovered_selectable,
        hovered_movable_coil,
    ));
    for window in windows.iter() {
        queue_cursor_update(&mut commands, window, desired.clone());
    }
}

/// Queue the cursor write as an idempotent component entry: insert it when the window
/// has none, and mutate only when the value actually differs. The `and_modify` closure
/// reads the live component at command-apply time, so the write stays correct even if a
/// later `PostUpdate` system also touched the cursor, without marking an unchanged icon
/// as changed every frame.
fn queue_cursor_update(commands: &mut Commands, window: Entity, desired: CursorIcon) {
    commands
        .entity(window)
        .entry::<CursorIcon>()
        .and_modify({
            let desired = desired.clone();
            move |mut current| {
                if *current != desired {
                    *current = desired;
                }
            }
        })
        .or_insert(desired);
}

// --- HUD --------------------------------------------------------------------

/// Marks the single perturbation HUD node this plugin owns.
#[derive(Component)]
struct PerturbationHud;

/// Spawn the (hidden) perturbation HUD: a dark-glass badge, bottom-left, mirroring
/// the hover tooltip's style. Node + `Text` on one entity (as `picking::spawn_tooltip`
/// does) and `Pickable::IGNORE` so it never blocks the picker beneath.
fn spawn_perturbation_hud(mut commands: Commands) {
    commands.spawn((
        PerturbationHud,
        Node {
            position_type: PositionType::Absolute,
            bottom: px(14.0),
            left: px(14.0),
            max_width: px(400.0),
            display: Display::None,
            padding: UiRect::axes(px(9.0), px(6.0)),
            border: UiRect::all(px(1.0)),
            border_radius: BorderRadius::all(px(6.0)),
            ..default()
        },
        BackgroundColor(Color::srgba_u8(0x0c, 0x10, 0x18, 0xee)),
        BorderColor::all(Color::srgb_u8(0x2a, 0x31, 0x42)),
        GlobalZIndex(10),
        Pickable::IGNORE,
        Text::new(""),
        TextFont {
            font_size: 12.0,
            ..default()
        },
        TextColor(Color::WHITE),
    ));
}

/// Show the HUD while move mode is on or a perturbation exists, and keep its text in
/// step with the live gesture / committed layer (write-on-change only, like
/// `ui::sync_fly_badge`).
fn sync_perturbation_hud(
    mode: Res<MoveCoilMode>,
    axis: Res<PerturbAxis>,
    perturbation: Res<CoilPerturbation>,
    drag: Res<CoilDrag>,
    mut hud: Query<(&mut Node, &mut Text), With<PerturbationHud>>,
) {
    if !(mode.is_changed() || axis.is_changed() || perturbation.is_changed() || drag.is_changed()) {
        return;
    }
    let Ok((mut node, mut text)) = hud.single_mut() else {
        return;
    };
    let visible = mode.is_armed() || !perturbation.offsets.is_empty();
    node.display = if visible {
        Display::Flex
    } else {
        Display::None
    };
    if visible {
        text.0 = hud_text(&mode, *axis, &perturbation, &drag);
    }
}

/// The HUD body: the mode line + key hints, the live gesture preview (or the
/// committed summary, or "no perturbation"), and the geometric-not-confinement note.
fn hud_text(
    mode: &MoveCoilMode,
    axis: PerturbAxis,
    perturbation: &CoilPerturbation,
    drag: &CoilDrag,
) -> String {
    let mut lines = Vec::new();
    if mode.is_armed() {
        lines.push(format!(
            "MOVE-COIL ON — drag a banana coil, snaps ±0.25/0.5 mm along {}",
            axis.label()
        ));
        lines.push("M: exit · X: axis · Backspace: reset".to_string());
    }
    if let Some(active) = &drag.active {
        lines.push(format!(
            "dragging {}  {:+.2} mm {}",
            active.coil_id,
            active.pending_steps as f64 * STEP_MM,
            active.axis.label()
        ));
    } else if let Some(summary) = perturbation.summary() {
        lines.push(summary);
    } else {
        lines.push("no perturbation".to_string());
    }
    lines.push(
        "geometric fit probe — clearance recheck, not confinement (reloading/hiding a design clears it)"
            .to_string(),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::camera::NormalizedRenderTarget;
    use bevy::ecs::world::CommandQueue;
    use bevy::picking::backend::HitData;
    use bevy::picking::pointer::Location;
    use hbt_clearance_core::{compute, Params};

    fn coil(id: &str, points: Vec<[f64; 3]>) -> Coil {
        Coil::new(id.to_string(), points)
    }

    fn layer(entries: &[(&str, PerturbAxis, i32)]) -> HashMap<String, CoilOffset> {
        entries
            .iter()
            .map(|&(id, axis, steps)| (id.to_string(), CoilOffset { axis, steps }))
            .collect()
    }

    /// Counts `CoilsChanged` messages so a test can assert a recompute was (not)
    /// signalled by the commit path.
    #[derive(Resource, Default)]
    struct ChangedCount(usize);

    fn count_changes(mut reader: MessageReader<CoilsChanged>, mut count: ResMut<ChangedCount>) {
        count.0 += reader.read().count();
    }

    /// A bare App wired with the perturbation resources (Coils already reflecting
    /// `offsets` applied to `pristine`), a `CoilsChanged` counter, and default input.
    fn perturbed_app(pristine: CoilSet, offsets: HashMap<String, CoilOffset>) -> App {
        let applied = apply_offsets(&pristine, &offsets);
        let mut app = App::new();
        app.add_message::<CoilsChanged>()
            .add_message::<WindowFocused>()
            .init_resource::<ChangedCount>()
            .init_resource::<CoilDrag>()
            .init_resource::<ButtonInput<MouseButton>>()
            .insert_resource(Coils(applied.clone()))
            .insert_resource(CoilPerturbation {
                pristine,
                applied,
                offsets,
            });
        app
    }

    #[test]
    fn snap_steps_snaps_drag_travel_to_the_tolerance_grid() {
        // Screen-up (negative y) is positive; ~50 px per 0.25 mm step.
        assert_eq!(snap_steps(0, 0.0), 0);
        assert_eq!(snap_steps(0, -60.0), 1); // one step up
        assert_eq!(snap_steps(0, 60.0), -1); // one step down
        assert_eq!(snap_steps(0, -110.0), 2); // rounds to +0.5 mm
                                              // Clamped to the ±0.5 mm band, never a continuous drift.
        assert_eq!(snap_steps(0, -400.0), MAX_STEPS);
        assert_eq!(snap_steps(0, 400.0), -MAX_STEPS);
        // Refines an existing offset, then re-clamps at the band edge.
        assert_eq!(snap_steps(1, -60.0), 2);
        assert_eq!(snap_steps(2, -60.0), 2);
    }

    #[test]
    fn zup_vector_points_outward_for_r_and_up_for_z() {
        // A coil at 45° in the XY plane: +0.5 mm radial splits evenly across X and Y.
        let diagonal = coil("d", vec![[1.0, 1.0, 0.3]]);
        let radial = CoilOffset {
            axis: PerturbAxis::R,
            steps: 2,
        }
        .zup_vector(&diagonal);
        let component = 0.5e-3 / 2.0_f64.sqrt();
        assert!((radial[0] - component).abs() < 1e-12);
        assert!((radial[1] - component).abs() < 1e-12);
        assert_eq!(radial[2], 0.0);

        // Z is the pure machine vertical regardless of azimuth.
        let vertical = CoilOffset {
            axis: PerturbAxis::Z,
            steps: -2,
        }
        .zup_vector(&diagonal);
        assert_eq!(vertical, [0.0, 0.0, -0.5e-3]);
    }

    #[test]
    fn move_mode_does_not_start_a_banana_mount_nudge_on_an_umbilic() {
        let umbilic = Coil {
            id: "coil1".to_string(),
            points: vec![[1.0, 0.0, 0.0]],
            frames: Some(Vec::new()),
            section: None,
        };
        let mut app = App::new();
        app.insert_resource(MoveCoilMode(true))
            .insert_resource(PerturbAxis::R)
            .init_resource::<CoilPerturbation>()
            .init_resource::<CoilDrag>()
            .insert_resource(Coils(CoilSet::from_coils(vec![umbilic])))
            .add_observer(on_coil_press);
        let entity = app
            .world_mut()
            .spawn(CoilTag {
                id: "coil1".to_string(),
                kind: crate::state::CoilKind::Tube,
            })
            .id();

        app.world_mut().trigger(Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None {
                    width: 0,
                    height: 0,
                },
                position: Vec2::ZERO,
            },
            Press {
                button: PointerButton::Primary,
                hit: HitData::new(Entity::PLACEHOLDER, 0.0, None, None),
            },
            entity,
        ));

        assert!(
            !app.world().resource::<CoilDrag>().is_active(),
            "the banana mounting-tolerance grid must not perturb umbilic geometry"
        );
    }

    #[test]
    fn perturbing_a_coil_changes_the_analytic_clearance_report() {
        // Two single-point coils 10 mm apart in z; +0.5 mm along z on the upper one
        // opens the coil↔coil gap to 10.5 mm.
        let pristine = CoilSet::from_coils(vec![
            coil("a", vec![[1.0, 0.0, 0.0]]),
            coil("b", vec![[1.0, 0.0, 0.010]]),
        ]);
        let params = Params::default();
        let baseline = compute(&pristine, &params);
        assert!((baseline.cc_min - 10.0).abs() < 1e-9);

        let perturbed = apply_offsets(&pristine, &layer(&[("b", PerturbAxis::Z, 2)]));
        assert!((compute(&perturbed, &params).cc_min - 10.5).abs() < 1e-9);
    }

    #[test]
    fn reset_restores_the_baseline_report_exactly_for_diagonal_coils() {
        // Off-axis coils so the exactness claim is real: an incremental arithmetic
        // undo would round, but a rebuild from `pristine` is bit-exact.
        let pristine = CoilSet::from_coils(vec![
            coil("a", vec![[1.0, 1.0, 0.3]]),
            coil("b", vec![[1.2, 0.9, 0.31]]),
        ]);
        let params = Params::default();
        let baseline = compute(&pristine, &params);

        let offsets = layer(&[("a", PerturbAxis::R, 2), ("b", PerturbAxis::R, -1)]);
        let perturbed = apply_offsets(&pristine, &offsets);
        assert_ne!(compute(&perturbed, &params).cc_min, baseline.cc_min);

        // Reset = rebuild from pristine with an empty layer → exactly the pristine coils.
        let reset = apply_offsets(&pristine, &HashMap::new());
        assert_eq!(reset, pristine);
        assert_eq!(compute(&reset, &params), baseline);
    }

    #[test]
    fn end_drag_moves_the_coil_and_signals_recompute() {
        let pristine = CoilSet::from_coils(vec![
            coil("a", vec![[1.0, 0.0, 0.0]]),
            coil("b", vec![[1.0, 0.0, 0.010]]),
        ]);
        let mut app = perturbed_app(pristine, HashMap::new());
        app.world_mut().resource_mut::<CoilDrag>().active = Some(ActiveDrag {
            coil_id: "b".to_string(),
            axis: PerturbAxis::Z,
            start_steps: 0,
            pending_steps: 2,
            moved: true,
        });
        app.add_systems(Update, (end_drag, count_changes).chain());
        app.update();

        let moved_z = app
            .world()
            .resource::<Coils>()
            .0
            .get("b")
            .expect("coil b")
            .points[0][2];
        assert!((moved_z - 0.0105).abs() < 1e-12); // +0.5 mm along z
        assert!(app.world().resource::<ChangedCount>().0 >= 1); // recompute signalled
        assert!(!app.world().resource::<CoilDrag>().is_active()); // gesture consumed
                                                                  // The write is recorded as `applied`, so the next frame's sync won't mistake
                                                                  // our own commit for an external replacement.
        let coils_now = app.world().resource::<Coils>().0.clone();
        assert_eq!(
            app.world().resource::<CoilPerturbation>().applied,
            coils_now
        );
    }

    #[test]
    fn end_drag_moves_the_loaded_design_solid_with_its_clearance_geometry() {
        let pristine = CoilSet::from_coils(vec![coil("json1:banana_001", vec![[1.0, 0.0, 0.010]])]);
        let mut app = perturbed_app(pristine, HashMap::new());
        app.init_resource::<ButtonInput<KeyCode>>();
        app.add_plugins(CoilDragPlugin);
        app.world_mut().resource_mut::<CoilDrag>().active = Some(ActiveDrag {
            coil_id: "json1:banana_001".to_string(),
            axis: PerturbAxis::Z,
            start_steps: 0,
            pending_steps: 2,
            moved: true,
        });
        let solid = app
            .world_mut()
            .spawn((
                crate::state::CoilSolidTag {
                    mesh_id: "generated_coil_001".to_string(),
                    design_id: Some(0),
                    fallback_group: crate::state::Group::GeneratedCoil,
                },
                Transform::default(),
            ))
            .id();

        app.update();

        let translation = app
            .world()
            .entity(solid)
            .get::<Transform>()
            .unwrap()
            .translation;
        assert_eq!(
            translation,
            Vec3::new(0.0, 0.0, 0.5e-3),
            "visible generated solid must follow the same exact translation as the swept clearance geometry"
        );

        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Backspace);
        app.update();
        let reset_translation = app
            .world()
            .entity(solid)
            .get::<Transform>()
            .unwrap()
            .translation;
        assert_eq!(
            reset_translation,
            Vec3::ZERO,
            "reset must restore the generated solid together with the pristine clearance geometry"
        );
    }

    #[test]
    fn zero_drag_click_preserves_a_cross_axis_offset() {
        // Coil "b" carries a deliberate R+0.5 mm; the user switches to the Z axis and
        // clicks it without dragging (moved == false). The offset must survive — a
        // stray click can never delete a perturbation.
        let pristine = CoilSet::from_coils(vec![coil("b", vec![[1.0, 0.0, 0.0]])]);
        let mut app = perturbed_app(pristine, layer(&[("b", PerturbAxis::R, 2)]));
        app.world_mut().resource_mut::<CoilDrag>().active = Some(ActiveDrag {
            coil_id: "b".to_string(),
            axis: PerturbAxis::Z,
            start_steps: 0,
            pending_steps: 0,
            moved: false,
        });
        app.add_systems(Update, (end_drag, count_changes).chain());
        app.update();

        let perturbation = app.world().resource::<CoilPerturbation>();
        assert_eq!(perturbation.offsets["b"].steps, 2);
        assert_eq!(perturbation.offsets["b"].axis, PerturbAxis::R);
        assert_eq!(app.world().resource::<ChangedCount>().0, 0); // no recompute
        assert!(!app.world().resource::<CoilDrag>().is_active());
    }

    #[test]
    fn focus_loss_cancels_an_active_drag_without_committing() {
        let pristine = CoilSet::from_coils(vec![coil("b", vec![[1.0, 0.0, 0.0]])]);
        let mut app = perturbed_app(pristine, HashMap::new());
        // A live, moved drag with the button still held (as during an alt-tab): the
        // mouse button is NOT released on focus loss, so only the cancel path frees it.
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        app.world_mut().resource_mut::<CoilDrag>().active = Some(ActiveDrag {
            coil_id: "b".to_string(),
            axis: PerturbAxis::Z,
            start_steps: 0,
            pending_steps: 2,
            moved: true,
        });
        let window = app.world_mut().spawn_empty().id();
        app.world_mut().write_message(WindowFocused {
            window,
            focused: false,
        });
        app.add_systems(
            Update,
            (cancel_drag_on_focus_loss, end_drag, count_changes).chain(),
        );
        app.update();

        assert!(!app.world().resource::<CoilDrag>().is_active()); // cancelled
        assert!(app
            .world()
            .resource::<CoilPerturbation>()
            .offsets
            .is_empty()); // no phantom nudge
        assert_eq!(app.world().resource::<ChangedCount>().0, 0);
    }

    #[test]
    fn external_replacement_resnapshots_and_own_commit_survives() {
        let base = CoilSet::from_coils(vec![coil("b", vec![[2.0, 0.0, 0.0]])]);
        let mut app = App::new();
        app.init_resource::<CoilPerturbation>();
        app.insert_resource(Coils(base.clone()));
        app.add_systems(Update, sync_pristine_on_external_change);

        // First frame: pristine is snapshotted from the loaded dataset.
        app.update();
        assert_eq!(app.world().resource::<CoilPerturbation>().pristine, base);
        assert!(app
            .world()
            .resource::<CoilPerturbation>()
            .offsets
            .is_empty());

        // Our own commit: set offsets AND write Coils == apply(pristine, offsets),
        // recording it as `applied`. The sync must NOT treat this as external.
        let offsets = layer(&[("b", PerturbAxis::R, 2)]);
        let applied = apply_offsets(&base, &offsets);
        {
            let mut perturbation = app.world_mut().resource_mut::<CoilPerturbation>();
            perturbation.offsets = offsets;
            perturbation.applied = applied.clone();
        }
        app.world_mut().resource_mut::<Coils>().0 = applied;
        app.update();
        assert_eq!(app.world().resource::<CoilPerturbation>().offsets.len(), 1);

        // An external design load replaces Coils only (applied left stale) → the layer
        // is dropped and pristine re-snapshots to the fresh dataset (exact detection).
        let fresh = CoilSet::from_coils(vec![coil("b", vec![[3.0, 0.0, 0.0]])]);
        app.world_mut().resource_mut::<Coils>().0 = fresh.clone();
        app.update();
        assert!(app
            .world()
            .resource::<CoilPerturbation>()
            .offsets
            .is_empty());
        assert_eq!(app.world().resource::<CoilPerturbation>().pristine, fresh);
    }

    #[test]
    fn move_coil_cursor_maps_state_to_the_grab_affordance() {
        assert_eq!(
            move_coil_cursor(false, false, false, false),
            SystemCursorIcon::Default
        );
        assert_eq!(
            move_coil_cursor(false, false, true, false),
            SystemCursorIcon::Pointer
        );
        assert_eq!(
            move_coil_cursor(true, false, true, true),
            SystemCursorIcon::Grab
        );
        assert_eq!(
            move_coil_cursor(true, false, true, false),
            SystemCursorIcon::Pointer
        );
        assert_eq!(
            move_coil_cursor(true, true, false, false),
            SystemCursorIcon::Grabbing
        );
        // A live drag shows grabbing regardless of the mode flag (a gesture in flight
        // outranks the armed/disarmed state).
        assert_eq!(
            move_coil_cursor(false, true, false, false),
            SystemCursorIcon::Grabbing
        );
    }

    #[test]
    fn cursor_policy_tracks_hover_and_restores_pointer_when_move_mode_exits() {
        let mut app = App::new();
        app.insert_resource(MoveCoilMode(true))
            .init_resource::<CoilDrag>()
            .init_resource::<HoverMap>()
            .insert_resource(Coils(CoilSet::from_coils(vec![coil(
                "banana",
                vec![[1.0, 0.0, 0.0]],
            )])))
            .add_systems(PostUpdate, sync_move_coil_cursor);
        let hovered_coil = app
            .world_mut()
            .spawn(CoilTag {
                id: "banana".to_string(),
                kind: crate::state::CoilKind::Tube,
            })
            .id();
        app.world_mut()
            .resource_mut::<HoverMap>()
            .0
            .entry(PointerId::Mouse)
            .or_default()
            .insert(
                hovered_coil,
                HitData::new(Entity::PLACEHOLDER, 0.0, None, None),
            );
        let window = app.world_mut().spawn(PrimaryWindow).id();
        app.update();
        assert_eq!(
            app.world().entity(window).get::<CursorIcon>(),
            Some(&CursorIcon::System(SystemCursorIcon::Grab)),
            "an armed, eligible banana coil must show the open-hand grab cursor"
        );

        app.world_mut().resource_mut::<MoveCoilMode>().0 = false;
        app.update();
        assert_eq!(
            app.world().entity(window).get::<CursorIcon>(),
            Some(&CursorIcon::System(SystemCursorIcon::Pointer)),
            "exiting move mode over a selectable must restore the pointer cursor"
        );
    }

    #[test]
    fn queued_cursor_write_reconciles_against_a_later_direct_write() {
        let mut world = World::new();
        let window = world.spawn(CursorIcon::System(SystemCursorIcon::Grab)).id();
        let mut queue = CommandQueue::default();
        {
            let mut commands = Commands::new(&mut queue, &world);
            queue_cursor_update(
                &mut commands,
                window,
                CursorIcon::System(SystemCursorIcon::Grab),
            );
        }

        *world
            .entity_mut(window)
            .get_mut::<CursorIcon>()
            .expect("test window has a cursor") = CursorIcon::System(SystemCursorIcon::Pointer);
        queue.apply(&mut world);

        assert_eq!(
            world.entity(window).get::<CursorIcon>(),
            Some(&CursorIcon::System(SystemCursorIcon::Grab)),
            "the queued entry must compare against the live value at apply time, so it \
             stays correct even if another PostUpdate system writes the cursor first"
        );
    }
}
