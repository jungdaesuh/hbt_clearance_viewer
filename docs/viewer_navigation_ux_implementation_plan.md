# Viewer Navigation & UX Implementation Plan

Date: 2026-06-11. Branch context: `feat/hbt-clearance-viewer-port`.
Source: 5-agent UX audit (camera semantics, picking/selection, UI panels, scene
presentation, input/platform) of `crates/app`. All `file:line` anchors below were
verified against the working tree on the date above; items marked **(inferred)**
were reasoned from Bevy 0.18.1 source/docs but not observed at runtime.

## Purpose

Turn the navigation/UX audit findings into ordered, executable work. The viewer
faithfully ports the old HTML/three.js demo controls; this plan upgrades it to
CAD-viewer-grade navigation and inspection for the real workflow: physicists
judging mm-scale coil-vs-hardware clearances on a ~1 m torus.

## Goals

- Zoom/orbit/pan feel correct on macOS trackpad **and** mouse wheel (magnitude-
  and unit-aware zoom, pinch gesture support, no fixed 8 %-per-event steps).
- The camera can reach and frame mm-scale gaps (zoom-to-cursor, real
  fit-to-bounds, close-approach clamp derived from real geometry).
- Camera input never fires through UI panels (no scroll-through zoom, no
  drag-through orbit).
- Users can click things in 3D: select a coil/part, focus a violation, step
  through violations by severity.
- The scene communicates orientation (where on the torus am I?), depth
  (shadows), the cutaway plane, and severity (colorblind-safe, magnitude-aware).
- UI panels are scrollable where they claim to be, shortcuts are discoverable,
  and load/empty/progress states are honest.

## Non-Goals

- True cutaway capping (stencil fill) — stays deferred as in
  `IMPLEMENTATION_PLAN.md:29` (the plane *indicator* is in scope; the cap is not).
- SSAO / order-independent transparency — WebGPU-only in Bevy; the web target is
  WebGL2 (`crates/app/Cargo.toml` keeps webgpu off).
- Touchscreen/tablet navigation — only if wasm-on-tablet becomes a deliverable
  (see Open Questions).
- Point-to-point measure probe and occluded-pick cycling — stretch items,
  listed in Phase 6, not required for completion of this plan.
- Re-tuning physics/interference logic — this plan touches presentation and
  input only; `crates/core` stays untouched except where noted (none).

## Current Context (verified)

- Bevy **0.18.1**, winit 0.30.13 (Cargo.lock); `MeshPickingPlugin` already runs
  (`crates/app/src/picking.rs:21`); UI is Bevy UI, not egui.
- Camera is a hand-rolled az/el/r orbit (`crates/app/src/camera.rs`):
  - Zoom: `signum() * ZOOM_STEP` — scroll magnitude and `MouseScrollUnit`
    discarded (`camera.rs:146`); clamp `[fit*0.15, fit*6]` (`camera.rs:148`),
    duplicated in `ui.rs:1068-1069`.
  - `fit_radius` is hardcoded `1.25` (`camera.rs:61`) and never recomputed from
    loaded geometry → closest approach ≈ 19 cm; new designs never reframe.
  - No `PinchGesture`/`Touches`/`MouseScrollUnit` reader anywhere in
    `crates/app/src/` (grep-verified); macOS pinch arrives as a winit
    `PinchGesture` event and is currently dropped.
  - `handle_orbit_input` reads global input with no UI-hover gate
    (`camera.rs:116-151`) → wheel-over-panel zooms the scene.
  - Auto-spin advances `0.18°` per *frame* (`camera.rs:36,159`); no `Res<Time>`
    anywhere in the app crate (grep-verified).
- The only 3D interaction is a hover tooltip (`picking.rs:67-88`); the hit's
  world `position` is discarded. No `Selected*` state exists in the app crate
  (grep-verified). Violation markers are immediate-mode `Gizmos` spheres
  (`scene.rs:603,633`) — not entities, intrinsically unpickable.
- The panel "Focus" path already writes the camera correctly
  (`ui.rs:1066-1071`); `Orbit` is touched outside `camera.rs` only at
  `ui.rs:1018,1056,1060,1067-1070`.
- All four lights have `shadows_enabled: false` (`lib.rs:107,118`,
  `camera.rs:97`); no orientation aids (grep for axes/grid/triad: empty); no
  `GizmoConfig` customization.
- Legend panel sets `overflow: Overflow::scroll_y()` (`ui.rs:303`) but nothing
  writes `ScrollPosition` — the scroll is fake.
- Status palette is red/amber/green defined in three places (`coils.rs:65-67`,
  `ui.rs:97-111`, `scene.rs:684-690`) — color-only severity, SSOT violation.
- Tube cross-section is a 12-gon (`coils.rs:50`).
- Repo validation gates (from `IMPLEMENTATION_PLAN.md:229-231`):
  `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --check`. Unit tests exist in every app module incl.
  `ui.rs:1923`. **No Trunk/index.html wasm harness exists in-repo yet**
  (checked 2026-06-11); wasm-only tasks are gated on it.
- Core golden fixtures are clearance/frames oracles extracted from the original
  HTML viewer by `tools/gen_golden.mjs` (see its header); they encode no
  tessellation, and `TUBE_RADIAL_SEGMENTS` exists only in
  `crates/app/src/coils.rs:50,148` — app-side render constants cannot move the
  goldens. `gen_golden.mjs` is re-run only if the HTML clearance math changes.
- Bevy API conventions for this repo live in `tools/bevy_0.18_api_notes.md` —
  update it when new API surface (gestures, ScrollPosition, GizmoConfig) is used.

## Rationale

The audit's input-platform agent verified (crates.io/GitHub, 2026-06-11) that
`bevy_editor_cam` 0.8 targets Bevy 0.18, is CAD-oriented, and reuses the
already-present `bevy_picking`. Adopting it resolves zoom-to-cursor, unit-aware
zoom, pinch, momentum, and pointer/UI awareness in one move, with a small
verified migration surface (4 `Orbit` touch points in `ui.rs`). A timeboxed
spike (Phase 1) de-risks the unknowns (feel parity, spin/focus shims, ui.rs
tests) before committing; the hand-rolled fallback is fully enumerated so the
spike failing does not stall the plan. Everything after Phase 1 is
path-independent.

`bevy_panorbit_camera` 0.34 was considered and rejected as primary: its UI
gating is egui-only (this app is Bevy UI) and it has no picking integration for
depth-true zoom-to-cursor.

## Assumptions

- `bevy_editor_cam` 0.8 ↔ Bevy 0.18 compatibility holds at implementation time.
  Verified on crates.io 2026-06-11: `bevy_editor_cam 0.8.0` requires
  `bevy ^0.18.0-rc.2` (satisfied by the repo's 0.18.1) and additionally pulls
  `bevy_framepace ^0.21`; `bevy_panorbit_camera 0.34.0` requires `bevy ^0.18`.
  Re-check only if the spike starts much later than this date.
- Directional shadow maps work under WebGL2 in Bevy 0.18 (standard; verify on
  the wasm build when a harness exists).
- The dirty working tree on `feat/hbt-clearance-viewer-port` is the intended
  base; this plan's edits stay inside `crates/app` + docs.

## Implementation Plan

Phases 2–5 are independent of each other once Phase 1 lands. Audit IDs
(#1–#20 + Tier-4 bullets) are noted for traceability to the audit report.

### Phase 1 — Camera controller foundation (#1, #2, #3, #5, #6, #8)

1. Decision spike (timebox: ~half a day), on a scratch branch:
   - [ ] Add `bevy_editor_cam = "0.8"` to `crates/app/Cargo.toml`; replace the
         camera entity's control path (`camera.rs`) with the crate's controller
         component; keep the child point light.
   - [ ] Shim the 4 external `Orbit` touch points: Reset (`ui.rs:1060`), Spin
         toggle (`ui.rs:1056`), Focus-violation write (`ui.rs:1067-1070`),
         `ClickCtx` field (`ui.rs:1018`) — either keep `Orbit` as a thin facade
         resource that drives the controller, or port the call sites.
   - [ ] Re-implement auto-spin as a small system driving the controller's yaw,
         time-based (`Res<Time>`, degrees/second).
   - [ ] Acceptance gates for adopting: trackpad two-finger zoom is
         proportional to gesture; pinch zooms; wheel notch feels like the old
         8 %; zoom-to-cursor works against meshes; scroll/drag over panels does
         NOT move the camera; `ui.rs:1923` tests pass (adapted if the facade
         changed); `R`-reset and Focus still frame correctly.
   - [ ] Record the decision + outcome in this file (Decision Log below).
2. If the spike FAILS a gate → hand-rolled fallback (same coverage, in
   `camera.rs`):
   - [ ] Unit-aware exponential zoom: read `AccumulatedMouseScroll.unit`;
         `lines = delta.y` for `Line`, `delta.y / 100.0` for `Pixel`
         (Bevy's `SCROLL_UNIT_CONVERSION_FACTOR`); then
         `radius *= (-lines * ZOOM_STEP).exp()` — replaces `camera.rs:146`.
   - [ ] Pinch: `MessageReader<PinchGesture>` (native-only,
         `#[cfg(not(target_arch = "wasm32"))]`), folded into the same
         exponential zoom with a tuned `PINCH_GAIN`.
   - [ ] Zoom-to-cursor: `viewport_to_world` + `MeshRayCast` to get hit `p`;
         `target += (p - target) * (1 - r1/r0)`; fall back to center-dolly on
         miss.
   - [ ] UI gate: `PointerOverUi(bool)` resource written from UI hover state;
         early-return scroll/drag branches in `handle_orbit_input` when true.
   - [ ] 1:1 screen-space pan: replace `PAN_GAIN` with
         `2 * radius * tan(fov/2) / viewport_height` (`camera.rs:139-140`).
3. Path-independent (do regardless of spike outcome):
   - [ ] Fix auto-spin timestep: `Res<Time>` + degrees/second constant
         (`camera.rs:36,154-160`) — if the crate path is taken this lands in the
         spin shim above.
   - [ ] Append new API surface used (gestures, editor_cam, scroll units) to
         `tools/bevy_0.18_api_notes.md`.

### Phase 2 — Real fit-to-bounds & zoom range (#4)

- [ ] Add a system (on scene-ready + on `CoilsChanged`/design load) that unions
      `Aabb` × `GlobalTransform` over machine + coil meshes, computes the
      bounding-sphere radius, and writes `orbit.fit_radius` (replacing the
      hardcoded `1.25` at `camera.rs:61`); reframe like the HTML `fitR * 2.2`.
      Gate on async GLB readiness (`scene.rs` machine-meshes-ready signal).
- [ ] Extract the zoom clamp into ONE helper (SSOT) used by both
      `camera.rs:148` and `ui.rs:1068-1069`.
- [ ] Lower the close-approach floor from `fit*0.15` to ~`fit*0.02`, or derive
      it from `near` (0.01) + FOV so a few-cm approach never clips.
- [ ] Re-tune `Orbit::default()` only if startup framing visibly changes.

### Phase 3 — Selection & inspection workflow (#9, #10, #11, #12, #13)

1. Click-to-select:
   - [ ] `Selected` resource in `state.rs` (`enum { Coil(id), Part(key), None }`).
   - [ ] Global `Pointer<Click>` observer in `picking.rs` mirroring `on_over`:
         resolve `CoilTag`/`PartLabel` → write `Selected`; empty-space click
         clears it.
2. Focus-on-point (uses the camera write pattern proven at `ui.rs:1066-1071`):
   - [ ] `F` key frames the current selection; double-click sets
         `orbit.target = hit.position` (the `on_over`/click `HitData.position`
         that `picking.rs:67-88` never reads today) and tightens radius.
3. Clickable violation markers:
   - [ ] Replace/augment the `Gizmos` spheres (`scene.rs:603-670`) with small
         marker **entities** (`Mesh3d` + `ViolationMarker { coil, target_key }`),
         spawned/despawned on `HardwareContacts` change (not per-frame);
         `Pointer<Click>` on a marker focuses it and sets `Selected`.
   - [ ] Label marker-derived values "hit region (approx.)" — the marker point
         is a ≤256-sample vertex projection
         (`crates/core/src/interference.rs:75,468-491`), per
         `docs/hardware_violation_indication_implementation_plan.md:213`.
4. Violation stepping:
   - [ ] `ViolationCursor` resource over a severity-sorted list (reuse
         `severity_rank`, `ui.rs:1121-1127`); `[`/`]` keys step prev/next,
         each step focusing + selecting. Works across all designs, not just
         the per-row worst target.
5. Selection/hover feedback in-scene:
   - [ ] Emissive "pop" on the selected/hovered entity's own material (pattern
         proven by the tint system, `scene.rs:523-527`); restore on
         deselect/`Pointer<Out>`.
   - [ ] Cursor icon change on hover of pickable meshes (`picking.rs`).
6. Hardware tooltips with clearance data:
   - [ ] In `on_over` (`picking.rs:78-82`), when the entity's `GroupTag`
         `is_static_hardware()`, look up `HardwareContacts` by `target_key()`
         and append worst severity + offending coils + gap (mirror
         `target_severity`, `scene.rs:532-553`).

### Phase 4 — Spatial readability (#15, #16, #17, #18, #19)

1. Depth via lighting:
   - [ ] Enable shadows on the key `DirectionalLight` (`lib.rs:104-107`);
         reduce `GlobalAmbientLight` brightness 220 → ~100 (`lib.rs:96-99`);
         keep the camera point light shadowless.
   - [ ] Known limit: clipped (cutaway) geometry still casts full shadows —
         the clip runs in the forward fragment only, and the comment at
         `materials.rs:44-46` justifies skipping a prepass override with
         "shadows are disabled on every light in the rig". Enabling shadows
         invalidates that premise: update the comment in the same commit, and
         either accept + document the artifact there or add a prepass clip
         variant (stretch).
2. Orientation aids (new `orient.rs` or a `scene.rs` section, gizmo-based):
   - [ ] Toroidal-angle ring at the machine major radius in the equatorial
         plane: faint circle + ticks every 30° with degree labels (and/or one
         tick per field period). Mind the Z-up→Y-up root (`scene.rs:89-91`,
         `zup_to_render` at `scene.rs:672`).
   - [ ] Corner axes triad: small second `Camera3d` with a corner viewport
         rendering X/Y/Z arrows tracking the main camera's rotation
         (WebGL2-safe). Cheaper interim: `gizmos.axes` at the orbit target.
   - [ ] Toggle for the aids (default on) in the legend panel.
3. Cutaway communication:
   - [ ] Draw the active cut plane: gizmo rectangle/disk outline + a faint
         translucent quad at the plane (exempt from clipping), updating with
         the slider (`cutaway.rs:73`).
4. Severity encoding:
   - [ ] Consolidate the palette to ONE module (SSOT) consumed by
         `coils.rs:65-67`, `ui.rs:97-111`, `scene.rs:684-690`.
   - [ ] Switch to a colorblind-safe set (Okabe-Ito or blue-teal for OK); add
         a glyph (✓/△/✕) beside HUD dots and design badges (dot color is the
         sole channel today, `ui.rs:424-435,1837-1861`).
   - [ ] Continuous gap encoding on markers: map `gap_mm` over
         `[0, HARDWARE_NEAR_MISS_MM]` to a sequential ramp and scale marker
         radius inversely with gap (`scene.rs:623-633`).
5. Gizmo legibility:
   - [ ] Configure `GizmoConfigStore` at startup: line width ~2.5 px; add a
         second `GizmoConfigGroup` with negative `depth_bias` for violation
         markers/callouts so they read through the translucent vessel
         **(inferred default width = 1 px — confirm against Bevy 0.18 docs)**.

### Phase 5 — UI panel fixes (Tier-4 bullets)

1. - [ ] Panel scrolling: a `scroll_panels` system that routes
         `AccumulatedMouseScroll` to the hovered scroll-node's
         `ScrollPosition` (clamped) — makes `ui.rs:303` real. Must compose
         with the Phase-1 UI gate so one wheel event either scrolls a panel
         or zooms the scene, never both.
2. - [ ] Shortcut discoverability: button labels gain keys — "Spin (Space)",
         "Reset (R)", "Load design (L)" (`ui.rs:506-508`); add a small
         dismissible Controls overlay (`?` button / `H`) listing
         drag/pan/zoom/F/[/]/Space/R/L.
3. - [ ] Honest empty state: when only the bundled CSV is loaded, HUD +
         design list say "Bundled sample_coils.csv (default)" instead of
         "No Boozer JSON loaded" (`state.rs:209`, `ui.rs:1420`).
4. - [ ] HUD hierarchy: split `update_hud`'s single Text blob (fn at
         `ui.rs:1745`, gap lines built ~`ui.rs:1770-1793`, provenance appended
         by `append_loaded_design`, `ui.rs:1864`) into a headline block
         (contract gaps, colored, with dots) and a collapsible provenance
         sub-panel; color the TRUE-interference lines against the same
         thresholds (`cc_limit_mm` `ui.rs:1840`, `coil_plasma_limit_mm`
         `ui.rs:1854`).
5. - [ ] Progress feedback: animated indicator (cycling dots) while
         `ReportComputeStatus.pending` (`ui.rs:1783`, rows at `ui.rs:1642`).
6. - [ ] Design list: `max_height` + scroll on the list container
         (`ui.rs:1395`), rows sorted by severity instead of insertion order
         (`ui.rs:1432`).
7. - [ ] Tube silhouette: bump `TUBE_RADIAL_SEGMENTS` 12 → 16 (`coils.rs:50`,
         consumed at `coils.rs:148`). App-render-only; core goldens are
         unaffected (see Current Context).
8. - [ ] Checkbox glyph "x" → "✓" or accent-filled box when checked
         (`ui.rs:735,942,1567` + the two sync systems).
9. - [ ] Filenames: middle-ellipsize for display with full name on hover;
         keep `LineBreak::AnyCharacter` as safety net
         (`ui.rs:449,572,894,1587`).
10. - [ ] Drop affordance: on `FileDragAndDrop::HoveredFile`, highlight the
          load target / show "Drop to load"; clear on drop/cancel. Native-only
          today — `accept_dropped_files` is `cfg(not(wasm32))`
          (`csv_load.rs:221-224`).
11. - [ ] Review the `isolate_hits` transient-override vs sticky-checkbox
          interaction (`state.rs:157-164`, `ui.rs:491`): either make it a
          momentary action or snapshot/restore prior group visibility, and
          indicate the override visually.

### Phase 6 — Stretch (not required for completion)

- [ ] Two-click distance probe: `MeshRayCast` hit A/B, gizmo line + mm label
      (surface-to-surface, which is correct for clearance).
- [ ] Occluded-pick cycling: repeated clicks at the same screen position cycle
      through the sorted hit list.
- [ ] Standard views (top/front/side keys) + orthographic projection toggle
      (#7) — easy under the hand-rolled path; check what the crate offers
      first if Phase 1 adopted it.
- [ ] Saved viewpoints (store/recall `Orbit` snapshots on Shift+digit/digit).
- [ ] Wasm: when a Trunk harness lands, ensure the canvas has `tabindex="0"`
      (keyboard focus for Space/R), and verify ctrl+wheel pinch and
      `CursorGrabMode` behavior in-browser.

## Validation Plan

- [ ] `cargo test --workspace` green after every phase. Core goldens must not
      regress — and cannot legitimately change under this plan: they are
      HTML-derived clearance/frames oracles independent of app render
      constants (see Current Context). A golden failure during this work
      signals an accidental core change, not a fixture to regenerate.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` and
      `cargo fmt --check` clean.
- [ ] Manual QA on `cargo run` (macOS, trackpad + mouse), per phase:
  - Phase 1: pinch zooms; two-finger scroll zoom scales with gesture; one
    wheel notch ≈ old step; zoom-to-cursor lands on the hovered part; scroll
    and drag over every panel move ONLY the panel/UI; spin speed identical at
    60 vs 120 Hz (ProMotion vs external display).
  - Phase 2: load a design via drag-drop → view reframes; closest zoom fills
    the screen with a ~10 mm gap without clipping.
  - Phase 3: click coil → highlight + `Selected`; `F` frames it; click red
    marker → camera frames that violation; `[`/`]` walk violations by
    severity; hovering tinted hardware names the offending coils + gap.
  - Phase 4: cut plane visibly indicated while sliding; near-touching
    surfaces show contact shadow; axes triad + angle ring readable; severity
    distinguishable in a colorblind simulator (e.g. Sim Daltonism).
  - Phase 5: shrink the window → legend scrolls; 8+ designs → list scrolls,
    severity-sorted; long filename middle-ellipsized; banner/load states per
    the matrix in `ui.rs` tests.
- [ ] `ui.rs:1923` unit tests extended for: clamp helper, severity sort order,
      ellipsize helper, selected-state transitions.

## Risks and Mitigations

- Risk: `bevy_editor_cam` feel diverges from the HTML-parity feel users know,
  or its API can't express Reset/Spin/Focus cleanly.
  Mitigation: Phase 1 is a timeboxed spike with explicit acceptance gates and
  a fully enumerated hand-rolled fallback; decision recorded before any other
  phase builds on it.
- Risk: replacing gizmo markers with entities churns spawns every frame.
  Mitigation: spawn/despawn only on `HardwareContacts` change detection (the
  contacts resource already updates only on recompute).
- Risk: enabling key-light shadows shows artifacts with the cutaway (clipped
  geometry still casts) and double-sided vessel.
  Mitigation: ship behind the existing visual-toggle pattern; document the
  prepass limitation (`materials.rs:46`); revert to ambient-drop-only if
  artifacts dominate.
- Risk: palette consolidation silently changes test-asserted colors.
  Mitigation: grep test modules for the old hex values before the swap; update
  assertions in the same commit.
- Risk: zoom clamp floor near `near`-plane causes z-fighting/clipping at
  extreme close-up.
  Mitigation: derive floor from `near` + FOV (Phase 2 task), QA at the closest
  approach against the thinnest geometry (6 mm tube).
- Risk: scroll routing (panel vs camera) double-fires with the Phase-1 gate.
  Mitigation: single SSOT `PointerOverUi` resource consumed by both; one QA
  case explicitly wheels over every panel.

## Completion Criteria

- [ ] Phases 1–5 checkboxes done (Phase 6 explicitly optional).
- [ ] All Validation Plan items pass; goldens either untouched or
      deliberately regenerated with rationale in the commit message.
- [ ] `tools/bevy_0.18_api_notes.md` updated for every new Bevy API surface
      used (gestures, ScrollPosition, GizmoConfig, editor_cam if adopted).
- [ ] Decision Log below records the Phase-1 outcome.
- [ ] This file's checkboxes updated as work lands (it is the tracking
      artifact for this effort).

## Decision Log

- 2026-06-11 — Plan created from the 5-agent UX audit. Camera-controller
  question (adopt `bevy_editor_cam` 0.8 vs extend hand-rolled) deliberately
  left to the Phase-1 spike; recommendation on record is to adopt if gates
  pass. This supersedes the open question at `IMPLEMENTATION_PLAN.md:282`
  (hand-port vs `bevy_panorbit_camera`) with a better-fitting candidate.

## Open Questions

- Is wasm-on-tablet (touch) an actual deliverable? Determines whether Phase 6
  touch work gets promoted. Owner: JD.
- Should violation-marker click select the coil, the hardware target, or a
  composite? Affects Phase 3.3/3.4 `Selected` semantics. Decide at
  implementation; default proposal: composite (coil + target_key).
- Palette change (Phase 4.4) alters slide-facing colors — confirm the new
  severity colors are acceptable for Prof. Paul's slide pipeline before
  consolidating.
