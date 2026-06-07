# Hardware Contact Indication Implementation Plan

## Purpose

Plan how the HBT clearance viewer should indicate when a loaded Boozer viewer
JSON banana-coil design touches existing machine hardware. This is a planning
artifact only; it does not implement the feature.

Scope is deliberately minimal: **if a loaded JSON coil contacts the static
STEP/CAD hardware, color that coil red.** Binary, zero-config — no thresholds,
no near-miss tuning, no policy file.

## Goals

- Color a loaded JSON coil design red when it overlaps/touches static machine
  hardware; leave it its normal color otherwise.
- Run the contact check on the existing async report path so JSON loading stays
  responsive.
- Support multiple loaded JSON designs, each evaluated independently.
- Exclude yellow CAD banana solids and generated/reference banana overlays from
  the hardware set.
- Add no new Rust runtime dependency; extend the existing parry3d-backed path.

## Non-Goals

- No thresholds, near-miss/amber severity, or "too close" distance in v1. Contact
  is binary: overlap/touch (`overlapping = true`) → red; otherwise → not red.
- No per-part impacted-hardware naming, hardware tinting, markers, overlay
  geometry, or click-to-focus in v1. (Possible later polish, listed in Open
  Questions.)
- No config file or per-`Group` threshold table. Nothing to tune.
- Do not change solver, Simsopt, Boozer-surface conversion, or promotion logic.
- Do not treat `Group::CadCoil` (yellow CAD bananas) or `Group::GeneratedCoil`
  as collision targets.
- Do not claim a signed penetration depth. Contact is reported as a boolean.

## Current Context

- The viewer app lives at
  `/Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer`.
- Static hardware is invariant: it comes from STEP files exported to GLB and
  only changes when those STEP/GLB files are re-exported. So hardware target
  geometry can be harvested once at load and cached for the session.
- `crates/app/src/state.rs` stores `MachineMeshes` with a combined `vessel`,
  combined `shell`, and named `cad_coils`. It does not yet store the remaining
  static hardware (sensors/solenoid/REMC/frame/sample/banana) as a collision
  surface.
- `Group` (`crates/app/src/state.rs`) has `Vessel`, `Shells`, `Sensors`,
  `Solenoid`, `Remc`, `FramePieces`, `Sample`, `Banana` (static hardware), plus
  `CadCoil` (yellow CAD banana solids) and `GeneratedCoil` (sim-generated coil
  solids). `CadCoil`/`GeneratedCoil` are excluded from the hardware set;
  `Group::Banana` maps to `banana_frame_channel`/`banana_collars` and is real
  hardware, distinct from the yellow `CadCoil` layer.
- `crates/app/src/scene.rs::spawn_gltf_nodes` already iterates every named GLB
  node, resolves its `Group`, and harvests vessel/shell/cad-coil surfaces into
  `MachineMeshes` via the `MeshAccum` accumulator. The same loop can accumulate
  all static hardware into one combined surface.
- `crates/app/src/scene.rs` already computes expensive reports through
  `ReportComputeWorker` on `AsyncComputeTaskPool` (`recompute_reports`), then
  writes `Interference` and `CadDeviation` back to Bevy resources.
- `crates/core/src/interference.rs` has the parry3d contact primitives:
  `Contact { gap_mm, witness, overlapping }`, `Witness`, and `interference(...)`.
  Overlap uses parry `query::intersection_test`; a touching/interpenetrating
  pair reports `overlapping = true` (with `gap_mm = 0.0`).
- `crates/core/src/geom.rs` builds coil U-channel solids via
  `u_channel_from_params(coil, params)` and stores triangle meshes as `geom::Mesh`.
- `LoadedJsonDesigns` / `LoadedJsonDesign { id, visible, info, params, coils }`
  in `state.rs` track multiple loaded designs; `Coils` is rebuilt from the
  visible subset (`visible_coils()`), and `AppParams` follows the latest visible
  design (`active_params()`). The contact result must stay keyed per design, not
  collapsed into the aggregate `Coils`.
- `crates/app/src/coils.rs::rebuild_coils` spawns each loaded coil's tube and
  frame with **its own `ClipMaterial` handle**, each tagged `CoilTag { id, kind }`
  (defined in `state.rs`). The `id` is the aggregate-`Coils` id, which
  `visible_coils()` formats as `json{design.id + 1}:{coil.id}`, so a coil entity
  maps back to its `LoadedDesignId` by parsing that prefix. Recoloring one
  design's coils red is therefore isolated — no shared-material mutation and no
  overlay geometry needed. Note `rebuild_coils` builds the drawn U-channel frame
  from the aggregate `AppParams`, not per-design params.
- `crates/app/src/ui.rs` already renders the `Loaded JSON` list with per-design
  rows; a contact indicator can attach to those rows.

## Rationale

Contact is the one signal that needs no policy: parry already reports
`overlapping` as a boolean, so "does this coil hit hardware?" is answerable today
with zero configuration. Every threshold/near-miss decision was about the
*proximity* boundary; dropping proximity removes the only thing that required a
device-team number or a settings surface.

Recoloring the contacting design's own `ClipMaterial` is the least-invasive
rendering: each loaded coil already owns its material, so the change is local,
reversible, and needs no new entities. The cutaway clip plane keeps working
because it is carried by every `ClipMaterial`.

Static hardware never moves within a session, so its collision surface is built
once and reused; only the loaded coil geometry changes, so only the coil-vs-
hardware overlap is recomputed.

## Assumptions

- Loaded JSON coil designs are the moving/test geometry. STEP/CAD hardware is a
  static target, fixed until the source STEP/GLB files are re-exported.
- Contact checks consider all static hardware even when a hardware group is
  hidden in the UI; visibility is visual only and must not change the result.
- `Group::Banana` is real hardware (frame channel + collars), included in the
  static target; the yellow `Group::CadCoil` layer is reference, excluded.
- "Contact" means parry `overlapping = true` (surfaces intersect or touch).
  Anything with a positive gap is not colored in v1.
- Native desktop async compute is the responsiveness target. The wasm build
  should keep compiling; web stays nonblocking only insofar as the existing
  async path already is.

## Implementation Plan

1. Harvest one combined static-hardware surface.
   - [ ] Add `hardware: Option<geom::Mesh>` to `MachineMeshes` in
     `crates/app/src/state.rs` (the merged collision surface of all static
     hardware groups).
   - [ ] In `crates/app/src/scene.rs::spawn_gltf_nodes`, accumulate every node
     whose `Group` is static hardware into one `MeshAccum`, reusing the existing
     vessel/shell harvest pattern. Drive inclusion off group membership, not
     `HarvestKind`, so `Group::Banana` nodes are captured regardless of which GLB
     carries them.
   - [ ] Include `Vessel`, `Shells`, `Sensors`, `Solenoid`, `Remc`,
     `FramePieces`, `Sample`, `Banana`. Exclude `CadCoil` and `GeneratedCoil`.
   - [ ] Keep the existing combined `vessel`/`shell`/`cad_coils` fields for the
     current `InterferenceReport` and CAD deviation; this adds the hardware
     surface alongside them.

2. Compute per-design contact on the async report path.
   - [ ] Add a core helper that returns whether a coil set overlaps a target
     mesh, reusing parry `query::intersection_test` (the same primitive
     `interference(...)` already uses). Boolean only — no `gap_mm`, no witness.
   - [x] For each visible coil, build its U-channel with
     `geom::u_channel_from_params` from the same `Coils` + `AppParams` that
     `rebuild_coils` draws, so the contact verdict always matches the rendered
     coil. **Decided (v1): check the drawn geometry** (the aggregate `AppParams`);
     per-design conductor dimensions are deferred — adopt per-design `params` only
     by also threading them into `rebuild_coils`, or the red verdict would diverge
     from what is shown (see Risks).
   - [x] Reuse the existing worker input (the already-cloned `Coils` + `AppParams`);
     per-design identity rides the `json{N}:` coil-id prefix, so no separate
     per-design param snapshot is needed in v1. The combined hardware `geom::Mesh`
     is cloned into the job and built into a `TriMesh` there.
   - [ ] Produce a per-design contact flag (and optionally the count of
     contacting coils). Continue computing the existing aggregate
     `InterferenceReport`/CAD deviation unchanged.
   - [ ] Clear stale contact results on `CoilsChanged` and on design toggle;
     surface "computing…" via the existing `ReportComputeStatus.pending`.

3. Store the contact result and recolor.
   - [x] Add `HardwareContacts` to `state.rs` (per-coil verdicts, `Option` like
     `Interference`/`CadDeviation`), initialized in `StatePlugin`.
   - [x] When `HardwareContacts` changes, set each contacting coil's
     `ClipMaterial` base color to the alarm red and restore the colour-mode hue
     when it is no longer in contact (`apply_color` top-priority branch).
   - [x] Tint the **solid artifact meshes** (`LoadedDesignEntityTag` entities)
     the same translucent alarm red — those chunky solids, not the 6 mm tube,
     are the geometry the user actually looks at, so the tube-only signal is
     invisible in practice. The tint is **per-solid**: each mesh shows its own
     coil's verdict via the trailing-number correspondence
     (`generated_coil_006` ↔ `json1:banana_006`, the same numeric-assignment
     rule `cad_surface_deviation` uses), so a 5/10 contact report reds exactly
     5 solids; a mesh with no numeric identity falls back to design-level alarm.
   - [x] Make the contact style **emissive** (`hardware_contact_red` +
     `hardware_contact_emissive` in `state.rs`, the SSOT): contact surfaces are
     the only glowing surfaces in the scene, so the alarm cannot be confused
     with the non-emissive ±pair palette red or the clearance-status red.
   - [x] Resolve each coil entity to its `LoadedDesignId` by parsing the
     `CoilTag.id` `json{N}:` prefix (`N = design.id + 1`; see Current Context) so
     only the contacting design recolors (`design_contact_count` in `state.rs`).
   - [x] Leave `CadCoil` (yellow) and the static GLB `GeneratedCoil` layer
     untouched (the tint keys on `LoadedDesignEntityTag`, not `GroupTag`).
   - [x] Log `hardware contacts: N/M coils` when a report lands so the pipeline
     is diagnosable from the console as well as the panel badge.

4. Surface contact in the panel.
   - [ ] In `crates/app/src/ui.rs`, add a compact contact indicator to each
     `Loaded JSON` row: e.g. `● contact` (red) vs `✓ clear`, optionally with the
     contacting-coil count.
   - [ ] When a design is hidden or removed from the list, drop its contact flag
     and clear any red coloring.
   - [ ] Ensure a CSV load clears JSON contact state the same way it clears
     loaded JSON design state today.

## Validation Plan

- [ ] `cargo fmt --check`
- [ ] `cargo clippy -p hbt-clearance-app -- -D warnings`
- [ ] `cargo clippy -p hbt-clearance-core -- -D warnings`
- [ ] `cargo test -p hbt-clearance-core interference -- --nocapture`
- [ ] After adding the core overlap helper: a unit test with a coil U-channel
  intersecting a cube target asserting `true`, and a disjoint coil asserting
  `false`.
- [ ] A multi-design test with different `Params` values asserting each design's
  contact flag uses its own conductor dimensions.
- [ ] `cargo test -p hbt-clearance-app`
- [ ] An app test that the harvested combined hardware surface includes
  vessel/shell/frame hardware and excludes `Group::CadCoil`/`Group::GeneratedCoil`.
- [ ] An app/UI test that a contacting loaded design shows the contact indicator
  and a clear design does not.
- [ ] `cargo check -p hbt-clearance-app --target wasm32-unknown-unknown`
- [ ] `HBT_SMOKE=1 HBT_SMOKE_FRAMES=180 cargo run -p hbt-clearance-app`
- [ ] Manual native: load a real viewer artifact JSON; verify the panel and
  coloring compute asynchronously and the scene stays responsive.
- [ ] Manual native: use a deliberately shifted JSON that intersects hardware;
  verify the coil turns red and the row shows contact.
- [ ] Manual native: toggle that design off; verify the red coloring and contact
  row disappear.
- [ ] Manual visual QA: yellow CAD banana solids stay yellow/reference-only and
  never trigger contact coloring.

## Risks and Mitigations

- Risk: Binary contact misses a near-miss — a coil 0.1 mm from hardware reads as
  clear (not red).
  Mitigation: This is by design for v1. A single global "too close" distance can
  be added later (one number, not a per-group table) if assembly reality needs it.

- Risk: Recoloring a design's coils red hides its normal identity color while in
  contact.
  Mitigation: Restore the design's color as soon as it clears; coloring is
  local to that design's own `ClipMaterial`. A "keep identity color" toggle is a
  later option.

- Risk: The drawn coil frame uses the aggregate `AppParams` (`rebuild_coils`),
  but a per-design contact check would use each design's own `params`. With
  multiple designs of differing conductor dimensions, a coil could be colored red
  on a verdict computed from geometry different from what is drawn.
  Mitigation: For v1 use one param source for both render and check. Thread
  per-design `params` into `rebuild_coils` only if per-design conductor
  dimensions matter; otherwise check the same aggregate geometry that is drawn.

- Risk: Hidden hardware groups are skipped, creating false clearance confidence.
  Mitigation: Harvest all static hardware regardless of UI visibility; treat
  visibility as visual only.

- Risk: Open or non-watertight hardware meshes make inside/outside tests
  unreliable.
  Mitigation: Use parry surface intersection (`intersection_test`) as the
  binding truth; never derive penetration from inside/outside.

- Risk: Hardware harvest accidentally includes the yellow CAD banana solids.
  Mitigation: Drive harvest off `Group` membership and add explicit tests for the
  `CadCoil`/`GeneratedCoil` exclusions.

- Risk: Per-design contact checks are slower than the current report.
  Mitigation: Keep the work in `AsyncComputeTaskPool`, cache the combined static
  hardware surface once, and use the cheap overlap query (not distance).

## Completion Criteria

- [ ] A visible loaded JSON coil that overlaps/touches static hardware renders
  red in the scene.
- [ ] A loaded JSON coil with no hardware contact keeps its normal color.
- [x] Each visible coil is evaluated against the drawn geometry and its contact
  rolls up per design via the `json{N}:` id prefix. (v1 checks the aggregate
  `AppParams` that is rendered, so the red verdict always matches what is shown;
  per-design conductor dimensions are the deferred option — see Risks.)
- [ ] The `Loaded JSON` panel shows a per-design contact / clear indicator.
- [ ] Yellow CAD banana solids and generated/reference banana overlays are never
  treated as hardware targets and never recolored.
- [ ] The contact check runs async and does not reintroduce the post-load freeze.
- [ ] Validation commands and manual QA items above pass.

## Open Questions

- Add a single global "too close" distance later (one number) for near-miss
  warning, or keep contact strictly binary?
- Resolved (v1, de facto): CSV-loaded coils get contact coloring too — the check
  runs on the `Coils` resource, which carries CSV coils after a CSV load. They
  get no panel badge (CSV loads clear `LoadedJsonDesigns`, so there is no design
  row), only the red scene coloring. Revisit only if CSV coils should be exempt.
- Color the whole coil red, or only the contacting segment?
- Also tint the impacted hardware part, or color the coil only? (Tinting would
  require the per-part harvest dropped from v1.)
