# Hit-Point Enumeration & Location Implementation Plan

## Purpose

The HARDWARE VIOLATIONS panel now shows a per-target rollup (e.g. `Vacuum vessel ✕ hit ×4`),
but there is no way to enumerate the *individual* contacts behind those counts, no way to
read a contact's location as actionable numbers, and the 3D scene under-reports hits: the
report stores exactly **one witness point per (coil, target) pair**, so a coil that enters
*and* exits the vessel renders as a single marker. This plan turns "all the hit points,
individual and locations" into shipped behavior, in four phases ordered by the UX root-cause
analysis (2026-06-11): information architecture first, data honesty second, scene treatments
third, overview/pipeline last.

## Goals

- From the panel, expand any violated target to its per-coil contacts and click a row to
  select that coil and fly the camera to that exact contact.
- Read the focused contact as machine coordinates (R, φ, Z in the physical z-up metre frame)
  from the selection inspector.
- Hits carry a magnitude (penetration depth, mm), like near-misses already carry a gap.
- One marker per contact *region* (enter/exit each get one), not per (coil, target) pair.
- Show the spatial *extent* of a hit (intersection contour polyline), not just a point.
- Keep ~70 simultaneous contacts legible: cluster overlapping markers, counterized
  `[`/`]` stepping.
- Export every contact (coil, target, severity, depth/gap, region locations) as JSON for the
  `CurveHardwareDistance` keep-out term and offline analysis.

## Non-Goals

- No new visual direction: every surface reuses the `palette.rs` SSOT (severity = glyph +
  colour, `DIM/TXT/ACCENT`, `label …… status` row idiom, 10/10.5/11 px registers).
- No coil↔coil contact enumeration (this plan is coil↔static-hardware only).
- No editing/dragging of coils in the viewer.
- No screen-reader accessibility work (Bevy UI has no a11y tree); keyboard-first is the bar.

## Current Context (confirmed in repo, 2026-06-11)

- `crates/core/src/interference.rs` — `HardwareTargetContact { target_key, target_label,
  contact: Contact { gap_mm, witness, overlapping }, severity, marker: Option<Witness> }`;
  exactly one record per (coil, target) built by `hardware_target_contact`; only Hit/Near
  records are emitted (Clear pairs return `None`). `Witness.on_a/on_b` are physical-frame
  metres, z-up. `HARDWARE_NEAR_MISS_MM` is the near band SSOT.
- `crates/app/src/scene.rs` — `respawn_violation_markers` despawns/respawns one
  `ViolationMarker { coil, target_key }` sphere per recorded pair whose `marker` witness
  is present and whose severity survives the near-miss gate (hits always; near-misses only
  while `show_near_misses` is on). Marker colour + radius come from a continuous gap ramp
  quantised into `GAP_RAMP_BUCKETS` cached (mesh, material) assets (`gap_ramp_color`,
  `gap_marker_radius`) so respawns never leak assets. `draw_nearest_coil_regions` draws a
  per-frame gizmo callout for *every* spawned marker (not just the focused one).
  `static_target_key(&str) -> Option<&'static str>` maps report keys to the static
  `HardwareGroup` key set. Expensive reports already run as async jobs off the render thread
  (`scheduled swept-solid report job` pattern, `ReportComputeStatus.pending`), sharing
  prebuilt parry shapes via `Arc<MachineShapes>`.
- `crates/app/src/selection.rs` — `Selected` (coil/hardware), `FocusedViolation(Option<(String,
  &'static str)>)`, `[`/`]` stepping via `step(forward)`, `marker_point(coil, target_key)`
  reads the spawned marker's transform, `clear_stale_violation_focus` janitor.
- `crates/app/src/ui.rs` — panel target rows: `DesignTargetRow`, `design_target_rows`,
  `add_design_target_row` (non-interactive today); inspector rows: `add_inspector_row` with
  `InspectorRowAction::SelectCoil { coil, target_key: &'static str }` already implementing
  click → select + focus; `sync_loaded_design_list` / `sync_selection_inspector` are
  change-gated and rebuild via `despawn_related::<Children>()`; `Action` enum +
  `on_action_click` route button clicks; the keybind help list carries `("[ / ]",
  "Prev / next violation")`.
- `crates/app/src/camera.rs` — `CameraCommand::Focus(Vec3)` message flies the camera;
  `zup_to_render` (ui.rs) converts physical z-up points to render frame.
- Panel width is 236 px; rebuilds are change-gated (perf commit `9373a3f` discipline).

## Rationale

A flat all-contacts table as the default view would put ~70 undifferentiated rows in front
of the user (Hick's/Miller's); the existing per-target chunks are the right top level, so
the missing levels are added by progressive disclosure (panel → target → coil) and by a
detail card (inspector → regions → coordinates). Scene work is sequenced *after* the data
fix because any marker/contour treatment drawn from one-point-per-pair data annotates a
wrong picture. Phases are independently shippable; each ends with the full local gate
(fmt, clippy, tests) plus a Crucible review per repo workflow.

## Assumptions (verify before relying on them)

- **Verified (parry3d 0.28.0 registry source, 2026-06-11):**
  `parry3d::transformation::intersect_meshes` / `intersect_meshes_with_tolerances` exist
  (`src/transformation/mesh_intersection/`), alongside a `triangle_triangle_intersection`
  helper in the same module. The BVH type at this version is `Bvh`
  (`src/partitioning/bvh/`; `Qbvh` no longer exists), with
  `Bvh::intersect_aabb(&Aabb) -> impl Iterator<Item = u32>` available for the manual
  pair-candidate fallback (query each coil triangle's AABB against the target's `Bvh`).
- Still assumed: TriMesh-vs-TriMesh penetration depth via `parry3d::query::contact` —
  only composite-vs-*shape* dispatch (`contact_composite_shape_shape`) was sighted in the
  source; composite-vs-composite is unconfirmed. **Verify at Phase 2 start; fallback is
  depth from the intersection region (max distance from region vertices to the other
  surface).**
- Witness/marker points are in the physical z-up metre frame (confirmed for `Witness`;
  re-confirm for marker transforms which live in the render frame — `marker_point` returns
  render-frame, so coordinate readouts must convert back or read report data directly).
- Clipboard access needs a new dependency (e.g. `arboard`): verified `bevy_winit` 0.18.1
  ships no clipboard API (registry source grep, 2026-06-11). **New direct dependency
  requires explicit user approval before adding** (repo dependency rule); until approved,
  "copy" falls back to writing the line into the log + the Phase 4 export file.

## Implementation Plan

**Status 2026-06-11: Phases 1 and 2 implemented and gated** (fmt/clippy clean; 106 app +
58 core tests green). Decisions recorded against the open items:
- Candidate pairs: manual BVH path (`TriMesh::bvh()` + `Bvh::intersect_aabb` per coil
  triangle, `query::intersection_test` on `Triangle` pairs) — `triangle_triangle_intersection`
  is `pub(crate)` at parry3d 0.28.0 and `intersect_meshes` is a watertight-input CSG boolean,
  so both plan alternatives were rejected; see `contact_regions` in
  `crates/core/src/interference.rs` for the decision block.
- Depth: composite-vs-composite `query::contact` IS dispatched but returns the deepest
  leaf-triangle EPA contact (not a solid-overlap depth for thin shells) — rejected. Depth =
  BFS over coil vertices classified inside the target via point projection; hardware target
  trimeshes now build with `TriMeshFlags::ORIENTED` (winding-derived `is_inside`), which
  changes no distance results (equality test proves it).
- Hit rows read `✕ -4.2 mm` (deepest region, ASCII minus); region-less hits keep `✕ hit`.
- Stepping walks `(coil, target, region)` triples deepest-region-first; markers, panel child
  rows, and inspector `①②…` coordinate lines all resolve per region.
- Copy affordance = camera-focus + `info!` log per the no-new-dependency fallback; φ stays
  `(−180°, 180]` pending the bench convention (Open Questions).
- Known limitation (Crucible-confirmed, threshold-pinned): the clustering connects
  surface-CROSSING triangles only, so a single pass through a wall thicker than the coil
  tessellation's axial spacing (~40-60 mm for the 96-segment test tube) reports its entry
  and exit faces as two regions, each with an honest depth. Real targets are thin shells
  (one region per pass); the core docs state the actual contract.
- Panel/inspector coil-row clicks now also fly the camera to the contact's marker (plan
  Goal 1), matching the 3D marker click; the camera stays put when no marker is spawned
  (e.g. near-miss with the overlay off).
Phases 3–4 are NOT started; their checkboxes below remain open.

### Phase 1 — Panel drill-down + coordinate readout (wiring only, no new math)

1. Expandable per-target rows in the HARDWARE VIOLATIONS panel
   - [x] Add `ExpandedViolationTargets(BTreeSet<(LoadedDesignId, String)>)` resource
         (ui.rs): accordion open-state must live *outside* the rows because
         `sync_loaded_design_list` despawns/respawns them on every report change.
   - [x] Lead each `add_design_target_row` line with `▸`/`▾` and make the row a `Button`
         observing a new `Action::ToggleViolationTarget(design_id, target_key)`; whole row
         is the click target with ≥20 px hit height (Fitts), hover fill =
         `CONTROL_HOVER` resting `Color::NONE` (inspector-row idiom).
   - [x] When expanded, spawn per-coil child rows under the target (indented one more
         step, `label …… status` idiom): label = coil id middle-ellipsized, status =
         `target_status_text` of that coil's record. Order: hits first, then nears
         tightest-first (`target_row_order` — already the SSOT comparator).
   - [x] Per-coil row click = select + focus: map the report key through
         `scene::static_target_key` to the `&'static str` the focus machinery needs, then
         write `Selected::Coil` + `FocusedViolation` and fly via the existing marker path
         (`marker_point` → `CameraCommand::Focus`) — same behavior as clicking the 3D
         marker or an inspector row. Reuse/extract the shared handler from
         `on_inspector_row_click` rather than duplicating it.
   - [x] `show_violations_only`/`isolate_hits` interplay: expansion state survives filter
         toggles; a row hidden by filters drops out of the panel but keeps its set entry.
   - [x] Unit tests: open-state survives a simulated report-change rebuild; per-coil rows
         order hits-then-nears; report-key→static-key mapping skips unknown keys.
2. Machine-coordinate readout for the focused contact (inspector)
   - [x] Add a coordinate line to the focused row's inspector card: compute from the
         *report's* physical-frame witness/marker midpoint (do **not** read the render-frame
         marker transform): `R = √(x²+y²)`, `φ = atan2(y, x)` in degrees, `Z = z`. Format
         `R 0.920 m · φ 134.2° · Z +0.180 m` (TXT, 10.5 px).
   - [x] Show the same line for hit rows and near rows (near uses the closest-point
         witness midpoint; hit uses the projection marker).
   - [x] Pure helper `machine_coords([f32;3]) -> (r, phi_deg, z)` + unit test with a
         hand-computed point (e.g. `[1.0, 1.0, 0.5]` → R≈1.414, φ=45.0°, Z=0.5).
   - [x] Copy affordance: pending the `arboard` decision (Open Questions), log the line
         via `info!` on click so it is selectable from the terminal.

### Phase 2 — Honest contact data: per-region records + penetration depth (core crate)

1. Region extraction in `crates/core/src/interference.rs`
   - [x] Trial `intersect_meshes`/`triangle_triangle_intersection` vs the manual
         `Bvh::intersect_aabb` pair-candidate path on a real overlapping artifact, verify
         whether TriMesh-vs-TriMesh `query::contact` supports composite-vs-composite
         penetration (see Assumptions), and record both decisions here.
   - [x] New type `ContactRegion { representative: [f32;3], deepest_mm: f32 }` (physical
         z-up metres; `deepest_mm` = max penetration within the region).
   - [x] For each overlapping (coil, target) pair: collect intersecting-triangle-pair
         centroids, cluster into connected blobs (union–find over shared triangles or
         distance threshold ~ coil channel width), emit one `ContactRegion` per blob.
   - [x] Extend `HardwareTargetContact` with `regions: Vec<ContactRegion>` (empty for
         near-misses); keep `marker` as the first/deepest region's witness so existing
         consumers keep working until migrated.
   - [x] Penetration depth: per region, depth at the representative point (parry contact
         query or distance-from-intersection fallback); expose
         `HardwareTargetContact::deepest_mm() -> Option<f32>`.
   - [x] Core tests (`crates/core/tests/interference.rs`): a synthetic coil tube crossing a
         plane-like target twice yields **two** regions; depth of a known interpenetration
         matches analytic value within tolerance; near-miss records keep `regions` empty.
   - [x] Runtime budget: region extraction runs inside the existing async report job; log
         duration; budget ≤ ~2× current job time (currently ~0.26 s for 10 coils).
2. Consume regions in the app
   - [x] `respawn_violation_markers`: one marker per region (hits), unchanged single marker
         for near-misses; `ViolationMarker` gains a `region: usize` index. Per-region
         markers must reuse the cached gap-ramp buckets (`MarkerAssetsCtx`) — no per-region
         asset allocation; the bucket table exists precisely to keep respawns leak-free.
   - [x] Panel/inspector rows show depth for hits: `✕ -4.2 mm` via `target_status_text`
         extension (worst region per pair; design row shows worst across coils).
   - [x] Inspector focused card lists regions `①②…` with coordinates and per-region Focus,
         clicking flies to that region's marker.
   - [x] `[`/`]` stepping iterates (coil, target, region) triples; `marker_point` resolves
         by region index.
   - [x] Update the two panel-row tests and inspector tests for the depth-bearing format.

### Phase 3 — Extent + legibility (scene)

1. Intersection contours
   - [ ] Per hit region, stitch the triangle–triangle intersection segments into polyline
         loops in the core job (store as `Vec<[f32;3]>` per region, decimated to a vertex
         budget); draw with `Gizmos` polylines in BAD colour, render-frame converted.
   - [ ] Toggle lives with the existing violation toggles (`Show contours`, default on for
         hits); honour `show_near_misses` semantics (contours are hit-only).
   - [ ] Async + budgeted: contours computed in the same report job; if over budget, ship
         markers-only and log the skip (no silent cap).
2. Marker clustering
   - [ ] When >N (start N=5) markers share a target part and screen-space proximity,
         collapse to one badge marker with a count; expanding = focusing the part
         (`Selected::Hardware`) which reveals individual markers for that part only.
   - [ ] Add a shape channel on top of the existing continuous colour+size gap ramp:
         hits = filled spheres (sized by depth once Phase 2 lands), nears = rings sized by
         gap — severity stops relying on colour and size alone.
3. Step counter
   - [ ] HUD shows `contact 3/14` while a `FocusedViolation` is set (count = total
         steppable triples in the current report); clears with the focus janitor.
   - [ ] Update the keybind help entry `[ / ]` description to mention the counter.

### Phase 4 — Overview & pipeline

1. Contacts export
   - [ ] Keybind + panel button: write `contacts_<artifact>.json` next to the loaded
         artifact: per contact `{ design, coil, target_key, severity, gap_mm, deepest_mm,
         regions: [{ r_m, phi_deg, z_m, xyz_m }] }` — the same vocabulary the
         `CurveHardwareDistance` keep-out term consumes.
   - [ ] Round-trip test: export from a synthetic report, parse, compare.
2. Hardware heatmap toggle
   - [ ] Async job colours each static-hardware mesh's vertices by min distance to any
         coil surface (BAD at 0, WARN at the near band, base colour beyond); toggle in the
         tools panel; recomputed with the report job only when the toggle is on.
3. Contact tour
   - [ ] `Tour` action: timer-driven walk of the steppable triples reusing
         `CameraCommand::Focus`; any input cancels; pairs with the existing Spin for
         screen-recording slides.

## Validation Plan

- [ ] Per phase: `cargo fmt -p hbt-clearance-app [-p hbt-clearance-core]`,
      `cargo clippy --all-targets`, `cargo test -p hbt-clearance-app -p hbt-clearance-core`,
      `cargo check --workspace` — all green before review.
- [ ] Per phase: Crucible adversarial review to strict PASS (repo workflow).
- [ ] Phase 1 manual: load `KiLnQcN7…vers0.json`; expand `Quartz spools (generic)`; click
      `banana_001` → coil selected, camera flies to that contact, inspector shows
      `R/φ/Z`; keyboard-only pass (expand via click is mouse-only — confirm `[`/`]` still
      reaches every contact).
- [ ] Phase 2 manual: a coil visibly passing through the vessel shows ≥2 markers (entry +
      exit); panel shows `✕ -X.X mm` depths; job duration logged within budget.
- [ ] Phase 3 manual: contours hug the visible intersection; spool ring with 8 hits shows
      one ×8 badge until the part is selected; HUD counter steps `1/N → N/N` and wraps.
- [ ] Phase 4 manual: exported JSON opens and matches the panel's counts; heatmap red zones
      coincide with hit markers; tour visits every contact and cancels on input.
- [ ] Regression: existing 96 app tests + core interference tests stay green throughout;
      `hud_leaves_text_unmarked_on_frames_where_no_input_changed` guards the change-gating
      discipline for any new HUD writes (extend it for the step counter).

## Risks and Mitigations

- Risk: `intersect_meshes` proves numerically fragile on real near-degenerate inputs (the
  `_with_tolerances` variant exists for a reason), or TriMesh-vs-TriMesh `query::contact`
  lacks composite-vs-composite penetration dispatch.
  Mitigation: first Phase 2 checkbox trials both paths on a real overlapping artifact; the
  fallback (`Bvh::intersect_aabb` pair candidates + `triangle_triangle_intersection`) uses
  primitives verified present in parry3d 0.28.0.
- Risk: region/contour extraction blows the report-job budget on the ~440k-triangle targets.
  Mitigation: reuse prebuilt `Arc<MachineShapes>` BVHs, restrict to pairs already known
  overlapping, decimate contours, log durations, and ship markers-only on overrun (loud,
  not silent).
- Risk: accordion state desync — rows are despawned/respawned on every report change, so
  per-entity state evaporates.
  Mitigation: open-state lives in the `ExpandedViolationTargets` resource keyed by
  `(design_id, target_key)`; unit test simulates a rebuild.
- Risk: coordinate readout uses the render-frame marker transform and silently reports
  rotated coordinates.
  Mitigation: compute from report-frame data only; hand-computed unit test pins the frame.
- Risk: `ViolationMarker` gaining a region index breaks `marker_point`/click resolution.
  Mitigation: migrate all three consumers (markers, stepping, inspector) in the same Phase 2
  slice; clippy + tests gate the slice.
- Risk: clipboard dependency (`arboard`) added without approval violates the repo
  dependency rule.
  Mitigation: explicitly parked in Open Questions; Phase 1 ships with the log fallback.

## Completion Criteria

- [ ] Every individual contact (coil × target × region) is reachable in ≤2 clicks from the
      panel and via `[`/`]`, and shows R/φ/Z coordinates.
- [ ] A coil crossing a hardware surface twice produces two markers and two listed regions.
- [ ] Hits display penetration depth in mm everywhere a near-miss displays a gap.
- [ ] Contours, clustering, counter, export, heatmap, and tour each shipped with their
      phase's validation checked off, or explicitly descoped with a dated note here.
- [ ] All phases passed fmt/clippy/tests and a Crucible strict PASS.

## Open Questions

- Clipboard: approve `arboard` as a new direct dependency for "copy coordinates", or keep
  the log/export fallback permanently? (Owner: JD)
- φ convention: degrees 0–360 or ±180? Machine-coordinate convention should match what the
  HBT-EP group uses on the bench (check with Paul's group before Phase 1 lands the format).
- Region clustering threshold: union–find over shared triangle adjacency vs a metric
  distance threshold (~ channel width). Decide during Phase 2 verification with a real
  overlapping artifact.
- Cluster badge threshold N=5 and the depth→marker-radius mapping: tune on the real
  10-coil artifact during Phase 3.
