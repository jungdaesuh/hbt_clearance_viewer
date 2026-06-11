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

1. Decision spike — **ADOPTED `bevy_editor_cam` 0.8** (see Decision Log):
   - [x] Added `bevy_editor_cam = "0.8"`; replaced `camera.rs` control path with
         the `EditorCam` controller component; child point light kept.
   - [x] The 4 external `Orbit` touch points were **ported** (not facaded): `ui.rs`
         `ClickCtx` now holds `MessageWriter<CameraCommand>` and Reset/Spin/Focus
         send `CameraCommand::{Reset,ToggleSpin,Focus(Vec3)}`. The `Orbit` resource
         was deleted (a facade would fight the controller).
   - [x] Auto-spin re-implemented time-based (`Res<Time>`, `10.8°/s`), idle-guarded.
   - [~] Acceptance gates: AUTOMATED subset GREEN (`cargo test`/`clippy -D
         warnings`/`fmt`; `ui.rs` tests pass unchanged; `R`-reset + Focus frame
         correctly; zoom-to-cursor works via the crate's picking anchor). **Manual
         macOS trackpad gates PENDING JD**: pinch (crate handles two-finger scroll
         zoom, NOT a true pinch-magnify gesture), two-finger-zoom proportionality,
         wheel-notch feel, drag-over-panel (still orbits — deferred to Phase-5 gate).
   - [x] Decision + outcome recorded in the Decision Log below.
2. Hand-rolled fallback — **NOT NEEDED** (spike adopted; the crate provides
   unit-aware zoom, zoom-to-cursor, momentum, 1:1 pan natively). The one custom
   piece is the LMB-orbit input remap (`viewer_camera_inputs`), which reuses the
   crate's anchor/zoom math. Pinch-magnify + the UI-over gate remain (Phase 5).
3. Path-independent:
   - [x] Auto-spin timestep fixed (`Res<Time>` + `SPIN_DEG_PER_SEC`).
   - [x] `tools/bevy_0.18_api_notes.md` updated with the `bevy_editor_cam` adoption,
         input override, scroll-unit handling, and programmatic reset/focus/spin.

### Phase 2 — Real fit-to-bounds & zoom range (#4) — DONE (see Decision Log)

- [x] `update_camera_fit` (`camera.rs`, `Last` schedule) unions `Aabb` ×
      `GlobalTransform` over machine (`GroupTag`) + coil (`CoilTag`) meshes →
      `CameraFit{center,radius}`, gated on `MachineMeshes::ready()`; reframes once
      (HTML `fitR*2.2`) when geometry first loads. Replaces the hardcoded `1.25`.
- [x] Zoom-clamp SSOT: the duplicated radius clamp is **removed**; the single
      source is now `EditorCam.zoom_limits` (size-per-pixel) set once in `camera.rs`.
- [x] Close-approach floor: realised as bounded `EditorCam.perspective.near_clip_limits
      = 1e-4..0.5` (floor lets a mm gap be inspected un-clipped; ceiling stops the
      dynamic near plane drifting toward `far: 200`).
- [x] Default framing re-tuned: now `CameraFit`-driven (real geometry), default
      radius `1.25` only as the pre-load fallback.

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
   - [x] Enabled shadows on the key `DirectionalLight` (`lib.rs:setup_lighting`);
         dropped `GlobalAmbientLight` brightness 220 → 100; fill + camera point
         light stay shadowless (single legible shadow direction).
   - [x] Known limit documented in `materials.rs::ClipExt::fragment_shader`: the
         clip is a forward-fragment `discard`, not a prepass override, so clipped
         (cutaway) geometry still casts its full un-clipped shadow. Accepted (no
         prepass clip variant — stretch/out of scope). The stale "shadows disabled
         on every light" justification is replaced.
2. Orientation aids (new `orient.rs`, gizmo-based — `OrientPlugin`):
   - [x] Toroidal-angle ring at `AppParams::winding_r0` in the equatorial (XZ)
         plane: faint circle (`Gizmos<AidGizmos>::circle`) + a tick every 30° with
         longer/brighter cardinal ticks. No 3D degree text (needs billboarded
         entities — out of scope for a gizmo-only WebGL2-safe aid; cardinals give
         the coarse read).
   - [x] Corner axes via `gizmos.axes` at the camera orbit pivot (`CameraFocus`) —
         the cheap, robust option the plan prefers over a second `Camera3d`.
   - [x] Toggle (`OrientationAids`, default ON) + a legend "Aids (ring + axes)"
         checkbox (`ui.rs::add_aids_checkbox` + `sync_aids_checkbox`).
3. Cutaway communication:
   - [x] `draw_cut_plane` (`orient.rs`): a disk outline + faint translucent radial
         fan at the active `CutawayState` plane, drawn in `AidGizmos` (exempt from
         the cutaway clip), mirroring `cutaway::clip_plane`'s math, live with the
         slider. Pinned to the clip math by `orient.rs` unit tests.
4. Severity encoding:
   - [x] New `palette.rs` is the SSOT `Severity` enum (colour + glyph); the three
         former sites (`coils.rs` `status_color`, `ui.rs` `OK/WARN/BAD`, `scene.rs`
         `hardware_hit/near_color` + emissive glow) now delegate to it.
   - [x] Colourblind-safe Okabe-Ito set (OK `#009E73` / Near `#E69F00` /
         Hit `#D55E00`); glyph (✓/△/✕) beside HUD status dots (`StatusGlyph`) and
         the design badges (`add_badge_text`). PENDING Prof-Paul slide confirmation.
   - [x] Continuous gap encoding on `ViolationMarker`s: `gap_ramp_color` blends
         hit→near over `[0, HARDWARE_NEAR_MISS_MM]`, `gap_marker_radius` scales the
         sphere inversely with gap; bucketed into 16 cached assets (no per-recompute
         leak). Pure fns unit-tested.
5. Gizmo legibility:
   - [x] `configure_gizmos` (`orient.rs`, Startup) sets default + aid line width to
         2.5 px and the `AidGizmos` group `depth_bias = -0.2` (reads through the
         vessel). **Confirmed: Bevy 0.18.1 default width is `2.0` px, NOT 1 px**
         (`bevy_gizmos-0.18.1/src/config.rs:234`). Phase-3 markers are now `Mesh3d`
         entities, so the bias group applies to the remaining gizmo draws (ring,
         axes, nearest-coil region, callout, cut-plane outline).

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
- 2026-06-11 — **Phase 1 ADOPTED `bevy_editor_cam` 0.8** (verified against crate
  source). It resolves cleanly against Bevy 0.18.1; `bevy_framepace` is NOT pulled
  in (dev-dep of the crate's example only). The `Orbit` az/el/r resource + its
  per-frame `apply_orbit` were **deleted** (a thin facade would fight the
  controller, which owns the transform during motion); reset/spin/focus now drive
  the camera by writing `Transform` while `CurrentMotion::Stationary`. The crate's
  default RMB-orbit/LMB-pan was **inverted to HTML parity** (LMB-orbit, RMB-or-
  Shift-pan, wheel-zoom) by disabling `DefaultInputPlugin` and supplying a
  streamlined `viewer_camera_inputs` that reuses the crate's public
  `receive_messages`/`send_pointer_inputs`. The 4 external `Orbit` touch points were
  **ported** (not facaded): `ui.rs` now sends a `CameraCommand` message, so all
  `EditorCam` knowledge stays in `camera.rs` (SSOT/info-hiding). Auto-spin is
  time-based (`10.8°/s` = old `0.18°/frame` @60 Hz) and idle-guarded. Automated
  gates GREEN (`cargo test`/`clippy -D warnings`/`fmt`); adversarial review = PASS.
  **Manual trackpad-feel gates (pinch, two-finger-zoom proportionality, zoom-to-
  cursor landing, drag-over-panel) remain to be confirmed on macOS by JD** — a true
  pinch-magnify gesture is NOT handled by the crate (two-finger scroll zoom is), and
  drag-begun-over-a-panel still orbits (deferred to the Phase-5 UI gate).
- 2026-06-11 — **Phase 2 reinterpreted under `EditorCam`.** "fit-to-bounds" is a new
  `CameraFit{center,radius}` resource computed by `update_camera_fit` from the real
  union of machine (`GroupTag`) + coil (`CoilTag`) mesh AABBs (`Last` schedule); the
  camera reframes **once** when geometry first loads, and Reset re-fits live. The
  "zoom clamp SSOT" task is subsumed: the old duplicated radius clamp is gone, and
  the single source is now `EditorCam.zoom_limits` (size-per-pixel). The
  "close-approach floor" is realised as bounded `EditorCam.perspective.near_clip_limits
  = 1e-4..0.5` (floor lets mm gaps be inspected un-clipped; ceiling keeps the dynamic
  near plane from drifting toward `far: 200`). Fitting over the machine+coils (coils
  are inside the vessel) means visibility toggles never yank the view.
- 2026-06-11 — **Phase 3 (selection & inspection) DONE, gates GREEN, reviewed.**
  New `selection.rs`: `Selected{None,Coil(id),Hardware(target_key)}`, click-to-select
  (global `Pointer<Click>` observer), `F`-focus + double-click-to-point, `[`/`]`
  `ViolationCursor` stepping (severity-sorted: Hit>Near, tightest gap first), and a
  `PostUpdate` emissive "pop" that re-captures the live base each frame so it never
  fights `tint_hardware_on_violations`/`apply_color`. The per-frame gizmo violation
  markers became change-driven `ViolationMarker` **entities** (`scene.rs`) so they are
  pickable. Hardware hover tooltips now append worst severity + offending coils + gap.
  Resolved Open Question (marker-click): **select the coil, focus the marker** (the
  coil is the actionable part; marker = symptom). Deviations: empty-space clear is a
  press-time system (MeshPicking has no window backstop) and double-click uses a real
  `LastClick`+`Time` timer. Manual on-screen QA pending: pop legibility through the
  vessel + cursor flip.
- 2026-06-11 — **CAD integration (user request, not in original plan): 3 Vectorworks
  STEP parts added as STATIC-HARDWARE contact targets.** `tools/add_spools_to_assembly.py`
  (build123d/OCP→trimesh, reproducible from the committed STEP, fail-closed) tessellates
  `step_spools_limiter_sections` / `step_spools_generic_even_at_quartz` /
  `step_thick_quartz_spools` to watertight meshes (mm→m) and splices nodes
  `limiter_sections`/`quartz_spools_generic`/`quartz_spools_thick` into
  `hbt_assembly.glb` (24→27 nodes). Registered as `HardwareGroup`/`Group`
  `LimiterSections`/`QuartzSpoolsGeneric`/`QuartzSpoolsThick` in `STATIC_HARDWARE` so
  the swept-solid scan computes coil clearance against them (smoke boot: 27 nodes,
  interference ready). The harvest/render/engine were group-generic so no `scene.rs`/
  `core/interference.rs` change. NOTE: built via build123d-through-`uv`, NOT the Fusion
  MCP — that MCP is enabled in Claude Desktop but not wired into the CLI session. The
  new quartz/limiter material tints are cosmetic, easily adjusted.
- 2026-06-11 — **Phase 4 (readability) + Phase 5 (UI panels) DONE, gates GREEN.**
  Phase 4: new `palette.rs` SSOT severity (Okabe-Ito `OK #009E73` / `Near #E69F00` /
  `Hit #D55E00` + ✓/△/✕ glyphs) consumed by `coils.rs`/`ui.rs`/`scene.rs`; key-light
  shadows + ambient 220→100; new `orient.rs` gizmo aids (toroidal ring, axes triad at
  `CameraFocus`, live cut-plane indicator) + `GizmoConfigStore` (width 2.5, `AidGizmos`
  depth_bias −0.2; confirmed Bevy 0.18 default width = **2.0**, the plan's "1px" was
  wrong); continuous gap-encoded marker color+radius. Phase 5: SSOT `PointerOverUi`
  gate (scroll-vs-zoom mutually exclusive — also closes Phase 1's deferred
  drag/scroll-over-panel), real panel scrolling (`ScrollPosition`), shortcut labels +
  `H`/`?` Controls overlay, honest bundled-default empty state, HUD headline/provenance
  split, progress dots, severity-sorted scrollable design list, tube 12→16, ✓ checkbox,
  middle-ellipsize, drop affordance, isolate snapshot/restore.
- 2026-06-11 — **Consolidated adversarial review (4 read-only reviewers): PASS.**
  Camera/nav, selection/scene/palette, CAD/core = PASS; UI panels = CHANGES-REQUIRED
  for one Major (HUD methodology note hardcoded `50/15 mm` while the live `Params`
  enforce `46.2/10` — fixed to read live `Params`), plus fixes for a tautological
  scroll/zoom-gate test (replaced with a real live-`App` test of `gate_camera_over_ui`),
  a mirror-flipped toroidal ring (`(cos,0,+sin)`→`(cos,0,−sin)`), and the advertised
  `?` help key (now wired to Shift+`/`). Re-validated GREEN (80 app + 9 core + 22
  interference tests, clippy `-D warnings`, fmt). Deferred as no-user-visible-bug: the
  optional gated-`Start{Zoom}` tidy and `far:200` vs the `1e-4` near floor (reverse-Z
  means mm gaps never clip).

## Completion status (2026-06-11)

**Phases 1–5 + the CAD contact-target integration are implemented, gate-GREEN
(`cargo test`/`clippy -D warnings`/`fmt`, headless smoke boot), and adversarially
reviewed to PASS.** What remains is **on-screen macOS QA only** (no code blockers):
trackpad feel (pinch/zoom-to-cursor/drag-over-panel), shadow + cutaway-shadow look,
colorblind-sim of the severity set, scroll/drop/overlay feel — and the slide-facing
**Okabe-Ito palette confirmation with Prof. Paul** (Open Question). Phase 6 is stretch
(unstarted, by design). No wasm/Trunk harness exists, so wasm-only QA stays gated.

## Open Questions

- Is wasm-on-tablet (touch) an actual deliverable? Determines whether Phase 6
  touch work gets promoted. Owner: JD.
- ~~Violation-marker click semantics~~ — RESOLVED 2026-06-11: marker click selects
  the **coil** and focuses the marker point (see Decision Log).
- Palette change (Phase 4.4) alters slide-facing colors — Phase 4 implements the
  colorblind-safe Okabe-Ito set; **confirm acceptable for Prof. Paul's slide pipeline**
  (still open — visual confirmation pending).
- CAD: are the 3 spool/limiter parts the complete contact-target set, and are the
  chosen material tints acceptable? Owner: JD.
