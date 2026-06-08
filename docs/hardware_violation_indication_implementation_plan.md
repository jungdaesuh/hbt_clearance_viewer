# Hardware Contact and Violation UX Implementation Plan

## Purpose

Track the implementation path for hardware-contact and violation indication in
the HBT clearance viewer. The first implementation already provides binary
loaded-coil contact coloring; this plan now covers the remaining richer UX:
hardware tinting, localized hit indication, markers, panel triage, click-to-focus,
near-clearance severity, and "show violations only" filtering.

This file distinguishes confirmed current behavior from planned work. It should
be updated as code lands, not treated as a static design note.

## Goals

- Preserve the current fast binary contact signal: a loaded Boozer viewer JSON
  coil that touches static hardware is visibly alarmed.
- Make the violation source inspectable: users can tell which loaded design,
  coil, and hardware target are involved.
- Add operator-facing triage affordances without flooding the 3D view.
- Keep yellow CAD banana reference coils and generated/reference overlays out of
  the hardware target set and out of alarm recoloring.
- Keep report computation off the main render path and keep wasm compiling.
- Add no new Rust runtime dependency unless a later signed-distance requirement
  explicitly justifies one.

## Non-Goals

- Do not claim signed penetration depth from open/non-watertight CAD/GLB meshes.
  A binary overlap can be reported; a numeric negative depth is not trustworthy
  without a separately validated solid model.
- Do not make hidden hardware groups opt out of contact checks. Visibility is
  visual only; static hardware still constrains the loaded coil.
- Do not treat `Group::CadCoil` (yellow CAD bananas) or `Group::GeneratedCoil`
  as collision targets.
- Do not make amber/near-clearance thresholds appear configurable until the
  threshold owner and units are explicit.
- Do not implement per-hit-region coil coloring by mutating one shared coil
  material; localized coloring needs segment-level render ownership.

## Current Context

- The viewer app lives at
  `/Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer`.
- `crates/app/src/state.rs::MachineMeshes` now stores `hardware:
  Vec<(String, geom::Mesh)>`, one static-hardware target mesh per `Group` label.
- `crates/app/src/state.rs::Group::is_static_hardware()` includes every group
  except `CadCoil` and `GeneratedCoil`; `Group::Banana` is real hardware
  (`banana_frame_channel` / `banana_collars`) and is included.
- `crates/core/src/interference.rs::hardware_contacts(...)` computes per-coil
  boolean overlap against named hardware targets using parry
  `query::intersection_test`.
- `crates/core/src/interference.rs::contact_between(...)` already computes
  `Contact { gap_mm, witness, overlapping }` for full swept-solid interference,
  but `HardwareContact` intentionally carries only boolean target labels today.
- `crates/app/src/scene.rs` runs interference, CAD deviation, and hardware
  contacts through the existing `AsyncComputeTaskPool` report worker.
- `crates/app/src/coils.rs` overrides contacting coil tube/frame materials with
  `hardware_contact_red()` and `hardware_contact_emissive()`.
- `crates/app/src/csv_load.rs::tint_design_solids_on_contact` also tints loaded
  design artifact solids red by trailing numeric coil correspondence.
- `crates/app/src/ui.rs::sync_loaded_design_list` shows a per-design contact
  badge from `design_contact_count(...)`.
- `crates/app/src/scene.rs::spawn_gltf_nodes` already attaches `GroupTag` and
  `PartLabel` to static hardware render entities, but there is no target-key to
  render-entity index yet for hardware tinting or click-to-focus.
- `crates/core/examples/hardware_contact_report.rs` is the machine-readable
  raw contact reporter. Its `hits` count includes every target in its `GROUPS`
  table: vessel, shells, sensors, solenoid, REMC, frame, sample, and
  banana-frame. On
  `/Users/suhjungdae/code/columbia/autoresearch/runs/overnight_2026-06-04/M7_champ_seed_checksummed/surf_opt_boozer_surface.viewer.json`,
  it returns `schema_version=1`, raw `hits=5`, and `total_coils=10`.
- Downstream solver keep-out handoffs may apply a narrower policy than the raw
  viewer reporter. `/Users/suhjungdae/code/columbia/autoresearch/program_cw_poloidal_legacy_fix_signs.md`
  treats the remaining `banana-frame` contact as legacy-mount noise while the
  real in-vessel keep-out cloud is Mirnov sensor arrays, solenoid mounts, and
  REMC mounts; applying that policy to the M7 fixture gives 4 real-cloud hit
  coils, because `banana_001` touches only `banana-frame`.
- `hardware_contact_report.rs` and `hardware_phase_scan.rs` currently duplicate
  the static-hardware node table that the viewer derives from `Group::ALL` /
  `Group::is_static_hardware()`. They are intended to mirror the viewer, but no
  parity test currently proves that the reporter, phase scan, and viewer harvest
  stay in sync.
- Known bug: when a loaded design is hidden, the recomputed report excludes its
  coils but the row can still show `clear` because zero current contacts are
  treated as a clear result instead of "not evaluated".
- The current v1 contact check uses the aggregate `AppParams` that the scene
  renders. This keeps the red verdict consistent with drawn geometry, but it is
  not yet a per-design conductor-dimension report when multiple visible designs
  have different `Params`.

## Rationale

The richer UX should be built on a stable contact-record layer, not directly on
the current `Vec<HardwareContact>`. The current type answers only "which coil
touches which hardware group?" That is enough for red/clear coloring, but not
enough for impacted hardware tinting, click-to-focus, marker placement, severity
labels, or filtering.

The next useful abstraction is a viewer-facing contact record that separates:

- source identity: loaded design id, scene coil id, coil-local id;
- target identity: hardware group, and later hardware part label/entity;
- severity: `contact`, `near_clearance`, or `clear`;
- evidence: optional `gap_mm`, optional witness/marker point, and whether the
  result came from exact overlap or distance;
- visibility state: whether the design was evaluated in the current report.

With that layer in place, the panel, scene coloring, hardware tint, markers, and
camera focus can share one truth source. Without it, each feature would need its
own parsing of coil ids, hardware labels, and report timing, increasing the risk
of contradictory UI.

## Assumptions

- Loaded JSON coil designs are the moving/test geometry. STEP/CAD hardware is a
  static target for the current viewer session.
- Frame assumption to prove: GLB hardware meshes, generated coil meshes, and
  loaded coil centerlines are expected to be in the same metre frame, but this
  plan does not treat identity-pose contact checks as promotion evidence until
  the frame-contract regression below exists.
- Contact checks should include static hardware even if that hardware group is
  visually hidden.
- `Group::Banana` is hardware, not a yellow CAD reference coil.
- Red means actual binary contact/overlap. Amber, if added, means positive
  clearance below an explicit threshold.
- A visible "penetration" number is out of scope until the geometry backend can
  prove signed depth for the relevant mesh class.

## Implementation Plan

1. Close v1 correctness and documentation gaps.
   - [x] Harvest static hardware and exclude `CadCoil` / `GeneratedCoil`.
   - [x] Compute boolean coil-to-hardware overlap on the async report path.
   - [x] Color contacting loaded coil tubes/frames red and emissive.
   - [x] Tint contacting loaded design solid artifacts red and emissive.
   - [x] Show per-design `Loaded JSON` contact/clear badges.
   - [x] Add machine-readable `hardware_contact_report` as a raw contact
     reporter consumed by downstream audit tooling.
   - [x] Document the `hardware_contact_report` optional bracket-width /
     bracket-depth override in the example usage at
     `crates/core/examples/hardware_contact_report.rs`.
   - [x] Distinguish raw viewer/reporter hit counts from narrower downstream
     real-cloud hardware counts used by the solver keep-out handoff.
   - [ ] Promote the reporter to buildability/promotion-gate evidence only after
     the reporter/viewer target parity and frame-contract regressions pass.
   - [ ] Fix hidden-design row semantics: a hidden design must not show `clear`;
     show no badge or an explicit `hidden`/`not evaluated` state.
   - [ ] Add a regression test for toggling a contacting design off and verifying
     the row does not report clear.
   - [ ] Update this checklist as v1 closure items land; do not leave completed
     work unchecked.

2. Introduce a viewer contact-record layer.
   - [ ] Add a viewer-side contact record type in `crates/app/src/state.rs` or a
     small app module, derived from `HardwareContacts` plus `LoadedJsonDesigns`.
   - [ ] Include `design_id: Option<LoadedDesignId>`, `scene_coil_id`,
     `coil_local_id`, `hardware_group`, optional `hardware_part`, `severity`,
     optional `gap_mm`, optional marker point, and evaluated/visible state.
   - [ ] Make `sync_loaded_design_list`, coil coloring, and solid tinting consume
     the contact-record layer instead of independently parsing `HardwareContacts`.
   - [ ] Preserve the current `HardwareContacts` core type as the cheap boolean
     engine output until distance/part evidence is implemented.
   - [ ] Add a per-design `Params` decision gate: either keep checking the
     aggregate `AppParams` that is rendered, or thread per-design `Params` into
     both rendering and contact records in the same change.
   - [ ] Add tests for raw CSV coils, visible loaded designs, hidden loaded
     designs, and multiple visible JSON designs.

3. Split hardware targets from group-level to part-level evidence.
   - [ ] Add a reporter/phase-scan/viewer target parity test, or move the static
     target table to a shared source that the viewer harvest, `hardware_phase_scan`,
     and `hardware_contact_report` all consume.
   - [ ] Replace or augment `MachineMeshes.hardware: Vec<(String, geom::Mesh)>`
     with a target type carrying `Group`, group label, `PartLabel`, and mesh.
   - [ ] Keep a grouped aggregate only if needed for performance, but keep the
     part-level labels available for UI and tinting.
   - [ ] Update `scene.rs::spawn_gltf_nodes` so the same node label that drives
     `PartLabel` also identifies the collision target.
   - [ ] Keep the `CadCoil` / `GeneratedCoil` exclusion at the `Group` predicate,
     not scattered through UI or material code.
   - [ ] Add tests proving sensors, solenoid, REMC, vessel/shell, frame, sample,
     and `Group::Banana` produce hardware targets, while CAD/generated coil
     overlays do not.

4. Add impacted hardware tint/outline.
   - [ ] Track spawned static hardware render entities by hardware target key
     (`Group` plus `PartLabel` or node name).
   - [ ] Add an alarm material override or overlay state for impacted hardware
     targets; restore the original group material when the contact clears.
   - [ ] Start with tint/emissive highlight using existing `ClipMaterial`.
     Screen-space outlines are a later rendering feature unless Bevy support is
     already present locally.
   - [ ] Ensure hardware tint respects cutaway and does not change hardware
     visibility toggles.
   - [ ] Add a test that yellow CAD banana solids never receive the hardware
     target alarm state.

5. Add violation panel triage.
   - [ ] Add a `Hardware violations` panel section grouped by loaded design.
   - [ ] For each visible design, show contact count, worst known severity, and
     impacted hardware group/part names.
   - [ ] For hidden designs, show hidden/not evaluated rather than clear.
   - [ ] Keep text explicit: `hit`, `near`, `clear`, `hidden`.
   - [ ] Add an isolate action that toggles one design visible without changing
     the loaded list.

6. Add click-to-focus and markers.
   - [ ] Add a selected violation state keyed by design, coil, and hardware target.
   - [ ] For binary overlap records without witness points, focus the camera on a
     conservative point: coil centerline segment nearest the target, target
     bounds center, or later a segment-level hit point. Label the source of the
     marker so it is not mistaken for exact penetration evidence.
   - [ ] For positive-clearance records, use `Contact.witness` when available and
     place the marker at the midpoint of the witness pair.
   - [ ] Render markers only for selected rows by default; provide a toggle to
     show all markers after performance and visual-noise QA.
   - [ ] Add a pure test for focus target selection from a contact record.

7. Add hit-region-only coil coloring.
   - [ ] Define a coil render segmentation strategy, such as centerline-span
     chunks aligned to generated U-channel rings.
   - [ ] Emit per-segment material ownership or a shader attribute path so a hit
     span can turn red without recoloring the whole coil.
   - [ ] Compute segment-level contacts only for coils that already have a
     group/part contact in the coarse pass.
   - [ ] Keep whole-coil red as the fallback when segment evidence is unavailable
     or too expensive.
   - [ ] Add tests that segment hit ranges map back to the expected scene coil id
     and do not recolor other designs.

8. Add near-clearance and amber severity.
   - [ ] Decide the owner and value of the amber threshold: hardware-team global
     margin, solver contract margin, or a viewer-only inspection margin.
   - [ ] Extend the core report to compute positive minimum `gap_mm` for hardware
     targets using the existing `contact_between(...)` pattern.
   - [ ] Treat `overlapping = true` as red hit, `0 < gap_mm <= threshold` as amber
     near, and `gap_mm > threshold` as clear.
   - [ ] Do not display negative penetration values. For overlaps, display `hit`
     or `contact`; for near misses, display positive `gap_mm`.
   - [ ] Add regression tests for red contact, amber near-clearance, and green
     clear cases.

9. Add "show violations only".
   - [ ] Define the filter scope explicitly: loaded designs, loaded coil meshes,
     hardware targets, panel rows, or all of them.
   - [ ] Implement as a viewer state toggle that filters from contact records,
     not by recomputing geometry.
   - [ ] Keep yellow CAD reference coils excluded from violation filtering unless
     the user explicitly enables reference overlays.
   - [ ] Add a manual QA checklist for multi-design scenes where one design is
     clear and another hits hardware.

## Validation Plan

Run commands from
`/Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer` unless a
command explicitly changes directory.

- [x] `cargo fmt --check`
- [x] `cargo clippy -p hbt-clearance-core -- -D warnings`
- [x] `cargo clippy -p hbt-clearance-app -- -D warnings`
- [x] `cargo check -p hbt-clearance-app --target wasm32-unknown-unknown`
- [x] `cargo test -p hbt-clearance-core`
- [x] `cargo test -p hbt-clearance-app`
- [x] Exact reporter check:
  ```sh
  cargo run -p hbt-clearance-core --example hardware_contact_report -- /Users/suhjungdae/code/columbia/autoresearch/runs/overnight_2026-06-04/M7_champ_seed_checksummed/surf_opt_boozer_surface.viewer.json
  ```
  returned `schema_version=1`, raw `hits=5`, and `total_coils=10`. This proves
  the current reporter output for that fixture only; it does not prove promotion
  readiness before target-parity and frame-contract regressions exist.
- [x] Exact release-mode reporter check:
  ```sh
  cargo run --release -q -p hbt-clearance-core --example hardware_contact_report -- /Users/suhjungdae/code/columbia/autoresearch/runs/overnight_2026-06-04/M7_champ_seed_checksummed/surf_opt_boozer_surface.viewer.json
  ```
  returned `schema_version=1`, raw `hits=5`, and `total_coils=10`. This proves
  the release binary matches the current raw reporter semantics only; it does
  not close the target-parity or frame-contract gates.
- [ ] Regression: toggling a contacting loaded design off removes red coloring and
  does not show `clear` for that hidden row.
- [ ] Regression: a visible clear loaded design shows clear only after an
  evaluated report exists.
- [ ] Regression: hardware target harvest includes all static hardware groups and
  excludes `CadCoil` / `GeneratedCoil`.
- [ ] Regression: reporter, phase scan, and viewer target mapping stay in sync
  across group labels and node names.
- [ ] Regression: hardware-contact frame contract proves loaded coil centerlines,
  generated solids, and GLB hardware are all in the same metre frame before
  identity-pose contact queries are trusted.
- [ ] Regression: impacted hardware tint restores original material after the
  contact clears.
- [ ] Regression: panel rows, markers, and scene colors all derive from the same
  contact record for a multi-design load.
- [ ] Manual native QA: drag/drop these two viewer JSON artifacts, toggle them
  independently, and verify contact badges, scene alarms, and report latency:
  - `/Users/suhjungdae/code/columbia/autoresearch/runs/overnight_2026-06-04/M7_champ_seed_checksummed/surf_opt_boozer_surface.viewer.json`
    should show raw `5/10 hit` in the current viewer/reporter semantics; applying
    the solver keep-out real-cloud subset gives 4 hit coils.
  - `/Users/suhjungdae/code/columbia/autoresearch/runs/overnight_2026-06-04/M17b_keepout_w2e5/mpol=10-ntor=10-b5944e3d/surf_opt_boozer_surface.viewer.json`
    should show raw `9/10 hit` in the current viewer/reporter semantics.
- [ ] Manual native QA after each rendering-path change:
  ```sh
  HBT_SMOKE=1 HBT_SMOKE_FRAMES=180 cargo run -p hbt-clearance-app
  ```
- [ ] Current v1 visual QA with Computer Use or equivalent: verify red/clear
  signals are legible over vessel transparency and do not occlude loaded-design
  controls.
- [ ] Future amber visual QA: after the near-clearance threshold is owned and
  implemented, verify amber is visually distinct from red contact and normal
  clear geometry.

## Risks and Mitigations

- Risk: Hidden designs can be misreported as clear.
  Mitigation: Make evaluated visibility explicit in the contact-record layer and
  block clear badges for hidden designs.

- Risk: Hardware tinting at group level over-highlights too much geometry.
  Mitigation: split targets by part/node label before using hardware tint as an
  operator-facing signal; use group-level tint only as an explicitly labeled
  fallback.

- Risk: Hit markers imply exact penetration evidence when only boolean overlap
  is known.
  Mitigation: label overlap markers as hit markers, not penetration witnesses;
  show numeric labels only for positive clearances with witness evidence.

- Risk: Segment-level coil coloring creates too many entities/materials and
  slows loading.
  Mitigation: keep the coarse whole-coil alarm as the default, compute segments
  only for already-contacting coils, and measure before enabling all markers or
  all segments by default.

- Risk: Amber threshold becomes a hidden policy decision.
  Mitigation: require one documented global threshold with units and owner before
  rendering amber or "near" labels.

- Risk: Raw viewer/reporter `hits` are mistaken for solver keep-out real-cloud
  hardware counts.
  Mitigation: keep the raw-vs-policy distinction explicit; downstream gating
  must state which hardware subset it counts.

- Risk: Reporter and phase-scan target tables drift from the viewer's
  `Group::is_static_hardware()` harvest.
  Mitigation: add a parity test or shared target table before relying on the
  reporter as a buildability oracle.

- Risk: Contact checks are run in the wrong frame.
  Mitigation: add a frame-contract regression for loaded centerlines, generated
  solids, and GLB hardware before using identity-pose contact results as an
  acceptance gate.

- Risk: Per-design conductor dimensions diverge from rendered geometry.
  Mitigation: either keep checking the aggregate `AppParams` that is drawn, or
  thread per-design `Params` into both render mesh generation and contact checks
  in the same change.

## Completion Criteria

- [ ] Hidden loaded designs never show `clear`; they show hidden/not evaluated or
  no badge.
- [ ] Every violation indicator in the scene and UI derives from one contact
  record source.
- [ ] Impacted static hardware targets can be highlighted and restored without
  affecting yellow CAD banana references.
- [ ] The panel lists loaded designs, hit counts, severity, and impacted
  hardware names for visible evaluated designs.
- [ ] Click-to-focus centers the camera on a selected violation using documented
  marker evidence.
- [ ] Near-clearance/amber labels use positive `gap_mm` only and have a documented
  threshold.
- [ ] "Show violations only" filters visible designs/geometry/panel rows according
  to documented semantics.
- [ ] Each phase can be marked complete only after the validation items added for
  that phase pass; the v1 validation suite alone does not close future tint,
  marker, near-clearance, or filtering phases.

## Open Questions

- Who owns the amber near-clearance threshold, and what exact value/units should
  the viewer use?
- Should vessel/shell contacts appear in the same `Hardware violations` panel as
  sensors/solenoid/REMC/frame/sample/banana, or should vessel/shell keep their
  existing interference-report presentation?
- What is the acceptable default for overlap markers before exact hit-region
  evidence exists: target bounds center, nearest coil centerline segment, or no
  marker until segment-level evidence lands?
- What segment granularity is acceptable for hit-region coloring without making
  JSON loads visibly slower?
- Should "show violations only" hide clear hardware groups too, or only filter
  loaded JSON designs and coils?
