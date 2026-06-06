# Hardware Violation Indication Implementation Plan

## Purpose

Plan how the HBT clearance viewer should indicate when loaded Boozer viewer JSON
coil designs hit, touch, or come too close to existing machine hardware. This is
a planning artifact only; it does not implement the feature.

The target user need is visual triage: when a loaded JSON design is not hardware
safe, the viewer should make the violating coil, impacted part, severity, and
location obvious without confusing those violations with the yellow CAD banana
reference solids.

## Goals

- Show scene-level violation indications for loaded JSON coil designs: red hit
  regions, amber near-miss regions, contact markers, and impacted hardware tint.
- Add a `Hardware violations` panel that summarizes each loaded JSON design by
  hit count, near-miss count, worst clearance, and impacted part names.
- Support multiple loaded JSON designs without collapsing all violations into one
  ambiguous aggregate.
- Exclude yellow CAD banana solids and generated/reference banana overlays from
  the hardware target set.
- Keep heavy geometry checks on the existing async report path so JSON loading
  stays responsive.
- Add no new Rust runtime dependency; extend the existing parry3d-backed
  geometry/report path.

## Non-Goals

- Do not change solver, Simsopt, Boozer-surface conversion, or promotion logic.
- Do not treat yellow CAD banana solids (`Group::CadCoil`) as collision targets.
- Do not treat generated coil overlays (`Group::GeneratedCoil`) as collision
  targets.
- Do not hide or discard near-frontier designs because they violate hardware;
  this viewer classifies and visualizes violations.
- Do not claim a signed physical penetration depth unless a well-defined and
  validated metric is added. The current parry3d surface report can honestly
  report `overlapping=true` and `gap_mm=0.0`.

## Current Context

- The viewer app lives at
  `/Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer`.
- `crates/app/src/state.rs` currently stores `MachineMeshes` with combined
  `vessel`, combined `shell`, and named `cad_coils`. It does not yet store all
  non-banana hardware meshes as per-part collision targets.
- `Group::CadCoil` is the yellow CAD banana solid layer and
  `Group::GeneratedCoil` is the sim-generated coil-solid layer. These must be
  excluded from hardware violation targets.
- `Group::Vessel`, `Group::Shells`, `Group::Sensors`, `Group::Solenoid`,
  `Group::Remc`, `Group::FramePieces`, `Group::Sample`, and `Group::Banana`
  are existing hardware/equipment groups to evaluate against. `Group::Banana`
  maps to `banana_frame_channel` and `banana_collars`; it is distinct from the
  yellow `Group::CadCoil` CAD banana solid layer.
- `crates/app/src/scene.rs` already harvests vessel/shell/cad-coil meshes while
  spawning named GLB nodes. The same named-node path can harvest per-part
  hardware target meshes with stable labels.
- `crates/app/src/scene.rs` already computes expensive reports through
  `ReportComputeWorker` on `AsyncComputeTaskPool`, then writes `Interference` and
  `CadDeviation` back to Bevy resources.
- `crates/core/src/interference.rs` already has parry3d contact primitives:
  `Contact`, `Witness`, `interference(...)`, and CAD deviation reporting. It
  reports exact surface distance, boolean overlap, and closest-point witnesses
  when disjoint.
- `LoadedJsonDesigns` in `crates/app/src/state.rs` tracks multiple loaded viewer
  JSON designs and their visibility; `Coils` is currently rebuilt from the
  visible subset. Hardware violation reporting must preserve per-design identity,
  not only the aggregate `Coils`.
- `crates/app/src/ui.rs` already has a loaded JSON list, group visibility
  controls, HUD text, and `Orbit` access through UI actions.
- `crates/app/src/coils.rs` gives each loaded coil tube/frame its own
  `ClipMaterial`, but the least invasive violation rendering is to add local
  overlay geometry rather than recolor existing coil entities in place.
- The scene renders under a Z-up→Y-up `MachineRoot` rotation
  (`Quat::from_rotation_x(-π/2)` in `crates/app/src/scene.rs`), and coil and
  machine meshes are spawned as its children. Consequently the
  `interference(...)`/CAD report coordinates and parry `Witness` points are in
  the physical Z-up frame, in metres. Geometry consumed in world/render space
  must apply that same rotation: `draw_callout` in `crates/app/src/coils.rs`
  already does this for the worst-pair callout, and `Orbit.target`/`Orbit.radius`
  are defined in the Y-up render frame (`crates/app/src/camera.rs`).

## Rationale

Use a separate hardware-violation report and visual overlay rather than folding
this into the current CAD deviation readout. CAD deviation answers "how far is
the JSON centerline from the as-drawn yellow banana CAD coil?" Hardware
violation answers "does this loaded JSON coil collide with existing machine
equipment?" Those are different contracts and should stay visibly separate.

The first implementation should prioritize trustworthy signals over decorative
rendering. A compact panel plus red/amber markers gives users a fast answer.
Translucent red duplicate overlays on impacted hardware are safer than mutating
shared materials because the original group colors, toggles, and CAD context
remain intact. Local red coil-segment overlays are also safer than trying to
split and recolor existing coil meshes.

## Assumptions

- The yellow banana coils in the current screenshot correspond to
  `Group::CadCoil` and should be excluded from the hardware target set.
- Loaded JSON coil designs are the moving/test geometry. Existing hardware
  meshes are static targets.
- Hardware collision checks should consider static hardware even when its visual
  group is currently hidden; visibility controls should not change the physical
  clearance result.
- `Group::Banana` represents banana coil frame/channel hardware rather than the
  yellow CAD banana solid layer; include it as hardware unless the node mapping
  changes.
- Amber near-miss threshold can initially use an existing manufacturing clearance
  threshold if one is confirmed, or a new typed hardware-clearance threshold if
  the device team owns that policy.
- Native desktop async compute is the responsiveness target. The wasm build
  should keep compiling, but web may need a worker-backed compute design before
  claiming heavy hardware checks are off the browser main thread.

## Implementation Plan

1. Define the hardware violation report contract.
   - [ ] Add core data types in `crates/core/src/interference.rs` or a sibling
     `hardware_violation.rs`: `HardwareTarget`, `HardwareContact`,
     `HardwareDesignReport`, `HardwareViolationReport`, and
     `HardwareViolationSeverity`.
   - [ ] Model severities explicitly:
     - `Hit`: parry reports `overlapping=true`.
     - `NearMiss`: no overlap, but `gap_mm` is below the selected hardware
       clearance threshold.
     - `Clear`: no overlap and `gap_mm` is at or above threshold.
   - [ ] Preserve `gap_mm`, `overlapping`, `witness`, coil id, target id, target
     label, target group, and design source name in the report.
   - [ ] Keep "signed penetration" out of the first contract. Display hard
     intersections as `HIT` unless a later validated metric defines a negative
     value.
   - [ ] Add a helper for display labels so the UI consistently renders
     `HIT`, `+1.8 mm`, or `clear` without duplicating severity logic.

2. Harvest all static hardware targets.
   - [ ] Extend `MachineMeshes` in `crates/app/src/state.rs` with
     `hardware_targets: Vec<HardwareTargetMesh>`.
   - [ ] Define `HardwareTargetMesh` with stable `id`, `label`, `group`, and
     `geom::Mesh`.
   - [ ] In `crates/app/src/scene.rs`, accumulate one target mesh per named
     assembly node so reports can name impacted parts like `vessel_large_ports`
     or `mounts_HFS_sol`.
   - [ ] Include `Group::Vessel`, `Group::Shells`, `Group::Sensors`,
     `Group::Solenoid`, `Group::Remc`, `Group::FramePieces`, `Group::Sample`,
     and `Group::Banana`.
   - [ ] Exclude `Group::CadCoil` and `Group::GeneratedCoil` from
     `hardware_targets`.
   - [ ] Keep the existing combined `vessel` and `shell` fields for the current
     `InterferenceReport` until hardware violation reporting fully supersedes
     or extends it.
   - [ ] Tag spawned hardware render entities with a stable target id if the
     visualization needs to map report rows back to scene entities.

3. Compute per-design hardware violations on the async report path.
   - [ ] Refactor the core contact path so arbitrary coil-set vs target-mesh
     reports can reuse the current parry3d `Contact` / `Witness` behavior.
   - [ ] Build each coil U-channel once per design using
     `geom::u_channel_from_params`.
   - [ ] Use each `LoadedJsonDesign.params` value when building that design's
     U-channels. Do not reuse aggregate `AppParams`, which currently follows the
     latest visible design.
   - [ ] Build or cache target `TriMesh` values for static hardware targets
     inside the async job, keeping all expensive work off the render thread.
   - [ ] In `scene.rs`, clone visible loaded-design snapshots (`id`, `info`,
     `params`, and `coils`) into the `ReportComputeWorker` input so the result
     preserves per-design rows without borrowing Bevy resources across threads.
   - [ ] Continue computing the aggregate current `InterferenceReport` for HUD
     compatibility until the hardware panel can replace or supplement it.
   - [ ] Clear stale hardware violation reports on `CoilsChanged` and when a
     loaded design is toggled on/off.
   - [ ] Extend `ReportComputeStatus` or add `HardwareViolationStatus` so the
     panel can show `computing...` without showing stale results.

4. Add hardware violation resources and scene overlays.
   - [ ] Add `HardwareViolations(pub Option<HardwareViolationReport>)` to
     `state.rs` and initialize it in `StatePlugin`.
   - [ ] Add `ViolationMarker`, `ViolationSegmentOverlay`, and
     `ViolationHardwareOverlay` components in the app crate.
   - [ ] Spawn these overlay entities as children of `MachineRoot` so they
     inherit the Z-up→Y-up rotation, exactly as coil entities are spawned today;
     witness/report points are otherwise in the physical Z-up frame.
   - [ ] Spawn small red/amber markers at witness points for disjoint near misses.
   - [ ] For hard hits where parry does not provide a single witness, add a
     fallback marker position from the closest centerline sample or closest
     sampled coil-mesh vertex to the impacted target surface. Label this as a
     hit location, not a penetration-depth witness.
   - [ ] Render local red/amber coil-segment overlays as short tube sleeves near
     the hit/near-miss location rather than splitting existing coil meshes.
   - [ ] Render impacted hardware as a translucent red/amber duplicate overlay
     mesh so the original hardware material and group toggle behavior are
     preserved.
   - [ ] Limit always-visible labels to the worst hit per design by default;
     show additional labels only when a design or violation row is selected.

5. Add the `Hardware violations` panel.
   - [ ] Add a panel section near the existing `Loaded JSON` list in
     `crates/app/src/ui.rs`.
   - [ ] For each loaded JSON design, show a compact row:
     `<source>  <hit count> hits  <near count> near  worst <label>`.
   - [ ] Include impacted part names in an expanded/detail row, sorted by
     severity then worst gap.
   - [ ] Add a `Show violations only` toggle that hides non-violating loaded
     designs and non-impacted hardware overlays without changing the underlying
     physical report.
   - [ ] Add a selected-violation state so clicking a row focuses the scene,
     highlights only that design/target pair, and shows detailed marker labels.
   - [ ] Add `Action::FocusViolation(...)` or an equivalent typed UI action that
     sets `Orbit.target` to the selected witness midpoint and reduces
     `Orbit.radius` for inspection. Rotate the midpoint from the physical Z-up
     report frame into the Y-up render frame with the same `MachineRoot` −π/2 X
     rotation `draw_callout` applies; `Orbit.target` is world-space, so a raw
     report point would aim the camera at the wrong location.

6. Tune the visual language.
   - [ ] Red means `Hit`: surfaces overlap or touch.
   - [ ] Amber means `Near miss`: positive gap below the configured hardware
     clearance threshold.
   - [ ] Green means `Clear`: no hit and gap above threshold.
   - [ ] Use explicit text labels: `hit`, `near miss`, and `clear`.
   - [ ] Keep yellow exclusively for CAD banana reference solids.
   - [ ] Keep cyan/green for loaded JSON coils when clear; do not make normal
     loaded coils red unless a local violation overlay is present.
   - [ ] Avoid dense always-on 3D text. Prefer markers plus panel details, with
     labels expanded for the selected violation.

7. Preserve multi-design behavior.
   - [ ] Store per-design reports keyed by `LoadedDesignId`.
   - [ ] Make panel rows and marker colors inherit each loaded design's identity
     while still using red/amber severity overlays for unsafe regions.
   - [ ] When several designs are visible, show aggregate badges but keep markers
     filterable by design.
   - [ ] When a design is hidden from the loaded JSON list, remove its markers
     and exclude it from violation counts.
   - [ ] Ensure CSV loads clear JSON-specific violation rows the same way they
     clear loaded JSON design state today.

8. Documentation and operator guidance.
   - [ ] Update `docs/boozer_surface_json_drag_drop_render_implementation_plan.md`
     to reference the hardware-violation layer once implemented.
   - [ ] Add a short user-facing note to the viewer docs explaining that yellow
     CAD banana solids are references, not violation targets.
   - [ ] Document the hardware target inclusion/exclusion table by `Group`.
   - [ ] Document the exact amber threshold source.
   - [ ] Document that hard-hit labels are boolean unless a signed metric is
     explicitly implemented and validated.

## Validation Plan

- [ ] `cargo fmt --check`
- [ ] `cargo clippy -p hbt-clearance-app -- -D warnings`
- [ ] `cargo clippy -p hbt-clearance-core -- -D warnings`
- [ ] `cargo test -p hbt-clearance-core interference -- --nocapture`
- [ ] After adding the new core report tests:
  `cargo test -p hbt-clearance-core hardware_violation -- --nocapture`
- [ ] `cargo test -p hbt-clearance-app`
- [ ] `cargo check -p hbt-clearance-app --target wasm32-unknown-unknown`
- [ ] `HBT_SMOKE=1 HBT_SMOKE_FRAMES=180 cargo run -p hbt-clearance-app`
- [ ] Add a core unit test with a coil U-channel intersecting a cube hardware
  target; assert severity `Hit`, `overlapping=true`, and no fabricated signed
  penetration.
- [ ] Add a core unit test with a positive but below-threshold gap; assert
  severity `NearMiss` and a positive `gap_mm` label.
- [ ] Add a core unit test with a gap above threshold; assert severity `Clear`.
- [ ] Add a multi-design regression with different `Params` values and assert
  each design's hardware report uses its own conductor dimensions.
- [ ] Add an app test that harvested hardware targets include vessel/shell/frame
  hardware and exclude `Group::CadCoil` and `Group::GeneratedCoil`.
- [ ] Add an app/UI test that a loaded design row displays hit count, near count,
  worst label, and impacted part names.
- [ ] Manual native test: load a real viewer artifact JSON, verify the panel
  computes asynchronously and the scene remains responsive.
- [ ] Manual native test: use a deliberately shifted JSON/viewer artifact that
  intersects hardware and verify red markers, red hardware overlay, and panel
  row agree on the same part.
- [ ] Manual native test: toggle a JSON design off and verify its markers,
  segment overlays, and row counts disappear.
- [ ] Manual visual QA with the current screenshot scenario: yellow CAD banana
  solids remain yellow/reference-only and do not produce hardware violations.
- [ ] Web QA: verify `cargo check -p hbt-clearance-app --target
  wasm32-unknown-unknown` still passes, but do not claim heavy hardware checks
  are nonblocking in the browser unless a worker-backed compute path is added.

## Risks and Mitigations

- Risk: A red `-4.2 mm` penetration label implies a precise depth that the
  current surface-to-surface parry query does not provide.
  Mitigation: First implementation labels intersections as `HIT`. Add negative
  numeric labels only after defining and testing a signed metric.

- Risk: Violation overlays visually overwhelm the dense CAD scene.
  Mitigation: Show markers and hardware tint for all hits, but reserve 3D text
  labels for selected or worst violations.

- Risk: Multiple visible JSON designs make it unclear which design caused a hit.
  Mitigation: Key every report, marker, and panel row by `LoadedDesignId`; add
  isolate/filter actions.

- Risk: Hidden hardware groups are omitted from collision checks and create false
  clearance confidence.
  Mitigation: Treat UI visibility as visual only; compute against all harvested
  static hardware targets unless the user explicitly asks for a different mode.

- Risk: Per-part hardware checks are slower than the current vessel/shell-only
  report.
  Mitigation: Keep the computation in `AsyncComputeTaskPool`, cache or prebuild
  static target meshes, and cap marker spawning to report rows that pass the
  severity threshold.

- Risk: Native Bevy async compute is thread-backed, but the web task path can
  run on browser-local task scheduling, so CPU-heavy checks may still block web
  rendering.
  Mitigation: Treat native desktop as the first performance target. For web,
  gate heavy hardware checks behind a worker-backed implementation or smaller
  checked artifacts before claiming nonblocking behavior.

- Risk: Open or non-watertight hardware meshes make signed inside/outside tests
  unreliable.
  Mitigation: Use parry surface overlap and distance as the binding truth; avoid
  inside/outside-derived penetration depth until mesh quality is proven.

- Risk: Hardware target grouping accidentally includes the yellow CAD banana
  solids.
  Mitigation: Add explicit tests for the `Group::CadCoil` and
  `Group::GeneratedCoil` exclusions.

## Completion Criteria

- [ ] Loaded JSON coils that hit hardware are visibly marked red in the scene.
- [ ] Hardware pieces hit by loaded JSON coils receive a red translucent overlay
  or equivalent high-contrast indication.
- [ ] Near misses below the selected threshold are marked amber, not red.
- [ ] The `Hardware violations` panel lists per-design hit counts, near counts,
  worst clearance/hit label, and impacted part names.
- [ ] Per-design hardware reports use each loaded design's own `Params` rather
  than aggregate `AppParams`.
- [ ] Clicking a violation row focuses the orbit camera on the worst violation.
- [ ] `Show violations only` isolates violating designs/parts without changing
  the underlying report.
- [ ] Yellow CAD banana solids and generated/reference banana overlays are never
  counted as hardware targets.
- [ ] Heavy geometry checks remain async and do not reintroduce the post-load
  freeze.
- [ ] Validation commands and manual QA items above pass.

## Open Questions

- What exact amber near-miss threshold should apply to frame pieces, mounts,
  sensors, and samples: existing `coil_plasma_limit_mm`, a new hardware-specific
  value, or per-group thresholds?
- Should CSV-loaded coils also receive hardware violation reports, or is this
  feature strictly for loaded Boozer viewer JSON designs?
- Is a signed negative label required for hard hits, or is `HIT` plus nearest
  location enough for the first production version?
- Should violation reports be exported to JSON/CSV for offline review, or remain
  viewer-only?
