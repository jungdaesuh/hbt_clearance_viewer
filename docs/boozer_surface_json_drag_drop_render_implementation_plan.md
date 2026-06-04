# BoozerSurface JSON Drag-Drop Rendering Implementation Plan

## Purpose

This file plans how `hbt_clearance_viewer` can render single-stage
`BoozerSurface` designs by drag-drop or file picker without making the Rust Bevy
viewer depend on Simsopt, Python, or converter-side CAD/mesh packages. Raw
Simsopt JSON is converted outside the viewer into a stable viewer render
artifact; the Rust app loads only that artifact contract.

## Goals

- A user can drop or pick a viewer render artifact JSON on native or web builds and see the corresponding coil layer rendered.
- A native user who drops raw Simsopt `surf_*_boozer_surface.json` gets the corresponding same-directory `<raw-stem>.viewer.json` sidecar loaded when present, and gets a clear sidecar-required error otherwise.
- A separate converter can transform raw single-stage Boozer JSON from `simsopt-surrogate` and `baseline-original` into the same viewer artifact schema.
- Conversion preserves source provenance, units, coil identity, winding-surface frame, and generated-solid validation metrics.
- The UI exposes clear loading, success, and rejection states with keyboard and screen-reader-accessible controls.
- The implementation remains compatible with the existing CSV load path and current GLB/CAD overlay layers.

## Non-Goals

- Do not deserialize arbitrary Simsopt `SIMSON` graphs directly in Rust.
- Do not invoke Python, Simsopt, shell commands, or converter processes from the Rust viewer.
- Do not add new Rust runtime dependencies for conversion. Use the existing `serde` / `serde_json` artifact parse path.
- Do not make the web build execute Simsopt Python locally in the browser.
- Do not silently best-fit or rotate coil data to hide CAD-vs-Simsopt disagreement.
- Do not silently reinterpret finite-current `BoozerSurfaceFiniteI` artifacts as vacuum `BoozerSurface` artifacts.
- Do not replace the existing CSV workflow; keep it as a first-class load path.
- Do not add a general-purpose CAD kernel to the Rust app.

## Current Context

- Current viewer app: `/Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer`.
- Simsopt single-stage source/converter repo: `/Users/suhjungdae/code/columbia/simsopt-surrogate`.
- Baseline single-stage contract compatibility target: `/Users/suhjungdae/code/hbt-compare/repos/baseline-original`.
- Current runtime coil ingestion is CSV-only in `crates/app/src/csv_load.rs`: native drag-drop and file picker read `.csv`; web uses `rfd::AsyncFileDialog` bytes and the same `load_coils` sink.
- Current scene loading is hardcoded startup GLB loading in `crates/app/src/scene.rs`: `hbt_assembly.glb`, `bananas_from_step.glb`, and `bananas_generated.glb`.
- Current Rust render path already has reusable pieces: `CoilsChanged`, `Coils`, `AppParams`, `geom::tube`, `geom::u_channel_from_params`, `Group::GeneratedCoil`, and named glTF node rendering.
- Current Rust workspace already depends on `serde` and `serde_json`; the artifact load path can use those without adding Rust crates.
- Current untracked CAD helper tooling in this checkout already knows how to interpret Simsopt JSON. Treat these files as prototype/evidence, not as committed viewer API, unless they are promoted into a tracked converter package:
  - `tools/banana_coils_io.py` loads either `biot_savart_opt.json` or `surf_*_boozer_surface.json` via `simsopt._core.load`.
  - `tools/export_sample_coils.py` emits centerline CSV from the loaded `BiotSavart`.
  - `tools/generate_banana_cad.py` emits STEP and GLB from `surf_*_boozer_surface.json` or `biot_savart_opt.json`.
- A plain upstream Simsopt environment may not deserialize surrogate banana files because the banana runs rely on `CurveCWSFourierCPP`; the converter must run in an environment compatible with the selected source contract.
- `simsopt-surrogate` already has the single-stage JSON semantics the converter should reuse:
  - `src/simsopt/_core/optimizable.py` exposes JSON `load(...)` through Simsopt's `GSONDecoder`.
  - `src/simsopt/_core/json.py` serializes `SIMSON` graph/object registry documents.
  - `examples/single_stage_optimization/banana_opt/json_compat.py` provides `load_boozer_finite_i(...)` for legacy and examples-side finite-current artifacts.
  - `examples/single_stage_optimization/banana_opt/artifact_contracts.py` validates vacuum/current-lineage Boozer-surface artifacts and recognizes `BoozerSurface` plus `BoozerSurfaceFiniteI`.
  - `examples/single_stage_optimization/banana_opt/single_stage_geometry.py` writes `*_boozer_surface.json` and validates current lineage in the single-stage pipeline.
- `baseline-original` has an older single-stage contract family the converter must not blur with finite-current compatibility:
  - Tracked source: `examples/single_stage_optimization/HBT_BANANA/new_hw_pareto_ramp_plan.md` requires the vacuum-current contract: signed TF current, signed banana currents from telemetry, signed `G < 0`, no `I` field, no `BoozerSurfaceFiniteI`, and no proxy/VF/plasma-current finite-current terms.
  - Current local working-tree helper evidence, untracked during this review: `examples/single_stage_optimization/HBT_BANANA/utils/hardware_metrics.py::boozer_json_vacuum_lineage(...)` treats lineage as valid only when the JSON contains plain upstream `simsopt.geo.boozersurface.BoozerSurface`, has no `I` key, and does not reference `BoozerSurfaceFiniteI`.
  - Current local working-tree test evidence, untracked during this review: `tests/geo/test_hbt_banana_hardware_metrics.py` covers accepting a plain `BoozerSurface` SIMSON payload and rejecting a finite-current `BoozerSurfaceFiniteI` payload.
  - The baseline checkout was inspected read-only. It currently has unrelated dirty files, so compatibility evidence must not depend on mutating that tree.
- The current checkout already contains uncommitted viewer work around `bananas_generated.glb`, source JSON conversion tools, and frame-contract provenance. This plan does not assume those changes are committed.

## Research Anchors

- Official Bevy docs via Context7 and docs.rs:
  - `FileDragAndDrop` exposes `DroppedFile { window, path_buf }`, `HoveredFile`, and `HoveredFileCanceled`.
  - `MessageReader<FileDragAndDrop>` is the Bevy event path for native file drops.
  - `Gltf` stores `named_nodes`, `named_meshes`, and scene/mesh/material handles; this matches the viewer's current named-node spawning approach.
  - Sources: https://docs.rs/bevy/0.18.1/bevy/prelude/enum.FileDragAndDrop.html and https://docs.rs/bevy/0.18.1/bevy/gltf/struct.Gltf.html
- Official `rfd` docs.rs docs and current local code. Context7 did not identify the Rust `rfd` crate during this review, so docs.rs and `crates/app/src/csv_load.rs` are the authoritative evidence for this point:
  - Native file picker returns paths.
  - Web picker returns file bytes asynchronously; arbitrary browser filesystem paths are unavailable.
  - Sources: https://docs.rs/rfd/0.17.2/rfd/struct.AsyncFileDialog.html and https://docs.rs/rfd/0.17.2/rfd/struct.FileHandle.html
- Simsopt source/docs:
  - `simsopt._core.json` serializes graphs as `SIMSON` documents with object registries and references.
  - `simsopt._core.optimizable.load` loads JSON through Simsopt's Python decoder and class registry.
  - `BoozerSurface` is a Simsopt optimization object, not a simple mesh schema.
  - Local single-stage wrappers add `BoozerSurfaceFiniteI` compatibility and artifact lineage validation; the converter should call those helpers instead of duplicating the rules.
  - Sources: `/Users/suhjungdae/code/columbia/simsopt-surrogate/src/simsopt/_core/json.py`, `/Users/suhjungdae/code/columbia/simsopt-surrogate/src/simsopt/_core/optimizable.py`, `/Users/suhjungdae/code/columbia/simsopt-surrogate/src/simsopt/geo/boozersurface.py`, `/Users/suhjungdae/code/columbia/simsopt-surrogate/examples/single_stage_optimization/banana_opt/json_compat.py`, `/Users/suhjungdae/code/columbia/simsopt-surrogate/examples/single_stage_optimization/banana_opt/artifact_contracts.py`, https://simsopt.readthedocs.io/latest/, and https://github.com/hiddenSymmetries/simsopt
- Baseline-original local contract anchors:
  - Vacuum-current compatibility means plain upstream `BoozerSurface`, no `I` field, no `BoozerSurfaceFiniteI`, and no proxy/VF/plasma-current metadata.
  - Tracked source: `/Users/suhjungdae/code/hbt-compare/repos/baseline-original/examples/single_stage_optimization/HBT_BANANA/new_hw_pareto_ramp_plan.md`.
  - Local dirty-tree evidence only until promoted/mirrored: `/Users/suhjungdae/code/hbt-compare/repos/baseline-original/examples/single_stage_optimization/HBT_BANANA/utils/hardware_metrics.py` and `/Users/suhjungdae/code/hbt-compare/repos/baseline-original/tests/geo/test_hbt_banana_hardware_metrics.py`.
- Open-source implementation references:
  - Bevy engine examples for event systems, file drops, asset server, and glTF loading: https://github.com/bevyengine/bevy
  - Simsopt object serialization and Boozer surface implementation: https://github.com/hiddenSymmetries/simsopt
  - `build123d` for STEP construction and `trimesh` for GLB export/proximity checks remain suitable converter-side dependencies, not Rust runtime dependencies.
- Blogs / community references:
  - Bevy Cheat Book drag-and-drop notes are useful for workflow patterns but must be treated as secondary because Bevy APIs move quickly. Official docs.rs and current `Cargo.toml` versions stay authoritative.
  - Source: https://bevy-cheatbook.github.io/input/dnd.html
- Literature / physics context:
  - Simsopt paper: Landreman, Medasani, Wechsung, Giuliani, Jorge, Zhu, "SIMSOPT: A flexible framework for stellarator optimization", JOSS.
  - Boozer-surface computation context: Giuliani et al., direct computation of magnetic surfaces in Boozer coordinates and coil optimization for quasi-symmetry.
  - Boozer coordinate basis: Boozer coordinates represent magnetic-field-aligned coordinates used for stellarator analysis; rendering must not imply a Boozer-coordinate computation was revalidated unless the loaded artifact contains that evidence.
  - Sources: https://joss.theoj.org/papers/10.21105/joss.03525, https://arxiv.org/abs/2203.03753, and https://www.cambridge.org/core/journals/journal-of-plasma-physics/article/direct-computation-of-magnetic-surfaces-in-boozer-coordinates-and-coil-optimization-for-quasisymmetry/E2759EF9020ABEFAD498A7FED524FA8C
- GPD planning guidance used:
  - `gpd-plan-phase` route selected research -> plan -> verify workflow.
  - `symbolic-to-numerical` protocol checkpoints were adapted as data-translation checks: unit consistency, known fixture parity, mesh/centerline convergence, and no proxy-only validation.
- Design skills used:
  - `design-system`: treat JSON loading as a documented load pattern with variants, states, tokens, and component behavior.
  - `accessibility-review`: require keyboard access, focus visibility, explicit error identification, and accessible status text for load/conversion states.

## Rationale

The safest design is an explicit three-stage boundary:

1. External converter owns Simsopt-specific knowledge: `SIMSON` graph loading, `CurveCWSFourierCPP` selection, `BoozerSurfaceFiniteI` compatibility, baseline vacuum-current lineage checks, winding-surface frame extraction, generated mesh construction, and provenance hashing.
2. Viewer artifact schema owns the interchange contract: versioned JSON with explicit source contract family, lineage verdicts, units, frame, centerlines, optional meshes, and validation metrics.
3. Rust viewer owns interactive rendering only: file acquisition, user feedback, typed render-artifact parsing, ECS state swaps, mesh spawning, toggles, and reporting.

This avoids a shallow Rust clone of Simsopt's serializer and avoids hiding a Python/Simsopt runtime dependency inside the viewer. Native builds load `.csv`, viewer render artifact `.json`, or a raw Simsopt JSON only through an already-converted same-directory `<raw-stem>.viewer.json` sidecar. Web builds load `.csv` or viewer render artifact `.json` through the picker and reject raw Simsopt JSON with an actionable preconversion message. The converter is a separate tool that can be run in the correct Simsopt checkout/environment before opening the viewer.

## Assumptions

- The native workflow must not rely on a configured Simsopt-surrogate Python executable, `SIMSOPT_SURROGATE_ROOT`, or a subprocess converter.
- Native and web builds both require preconverted render artifacts for Boozer designs; native raw-file loads can resolve the deterministic sidecar path.
- The render artifact schema can be versioned independently of Simsopt's `SIMSON` schema.
- The viewer can render generated geometry from in-memory Rust meshes, not only GLB files served by Bevy `AssetServer`.
- Raw dropped JSON files are external input and must fail loudly with non-sensitive diagnostics.
- The external converter can support multiple source contract families, but the viewer treats them as metadata in the artifact, not as executable loading policies.

## Implementation Plan

1. Define the render artifact contract.
   - [ ] Add `crates/core/src/render_artifact.rs` with typed `BoozerRenderArtifact`, `BoozerRenderSource`, `RenderedCoil`, `RenderedMesh`, and `RenderArtifactError`.
   - [ ] Include `schema_version`, source path display name, source SHA-256, source repo/commit when known, source contract family, source object class, coil count, points per coil, units, coordinate frame, current values, winding-surface `R0/a`, and optional generated mesh vertices/indices.
   - [ ] Add explicit lineage fields:
     - `contract_family`: `baseline_original_vacuum`, `simsopt_surrogate_vacuum`, `simsopt_surrogate_finite_i`, or `unknown_diagnostic`.
     - `vacuum_lineage_ok`: true only for plain upstream `BoozerSurface` artifacts with no `I` key and no `BoozerSurfaceFiniteI` reference.
     - `finite_current_lineage_ok`: true only when surrogate-side validation accepts the finite-current lineage.
     - `promotion_eligible`: false for diagnostic or finite-current artifacts unless the selected contract family explicitly allows them.
   - [ ] Keep the schema independent from Simsopt `SIMSON`; Rust parses only this viewer-owned contract.
   - [ ] Keep JSON parsing on the existing `serde` / `serde_json` dependency path. Do not add new Rust crates for Simsopt, Python, subprocess control, or CAD conversion.
   - [ ] Add serde tests using a checked-in minimal fixture under `crates/core/tests/golden/boozer_render_artifact.json`.

2. Design the external converter as the single Simsopt boundary.
   - [ ] Add the source-owned converter in `/Users/suhjungdae/code/columbia/simsopt-surrogate/examples/single_stage_optimization/banana_opt/viewer_export.py` or in a dedicated converter package that is not called by the Rust viewer.
   - [ ] The converter CLI should be explicit, for example:
     - `python viewer_export.py --input surf_opt_boozer_surface.json --output design.viewer.json --contract-family auto --mode generated-solid`
     - `python viewer_export.py --input surf_opt_boozer_surface.json --output design.viewer.json --contract-family baseline_original_vacuum --source-root /Users/suhjungdae/code/hbt-compare/repos/baseline-original`
   - [ ] Support `--contract-family auto|baseline_original_vacuum|simsopt_surrogate_vacuum|simsopt_surrogate_finite_i|unknown_diagnostic`; `auto` may classify, but an explicit family must fail if the input violates that contract.
   - [ ] For `baseline_original_vacuum`, reproduce the tracked `new_hw_pareto_ramp_plan.md` lineage rule: require plain `simsopt.geo.boozersurface.BoozerSurface`, no `I` key, and no `BoozerSurfaceFiniteI` reference. The current untracked `HBT_BANANA/utils/hardware_metrics.py::boozer_json_vacuum_lineage(...)` helper can be mirrored into converter tests, but the converter must not import from the mutable baseline checkout.
   - [ ] For `simsopt_surrogate_vacuum`, reuse `artifact_contracts.validate_vacuum_boozer_surface_json(...)` and record the same lineage verdict in the viewer artifact.
   - [ ] For `simsopt_surrogate_finite_i`, reuse `examples/single_stage_optimization/banana_opt/json_compat.py::load_boozer_finite_i` and `artifact_contracts.validate_boozer_surface_json_current_lineage(...)`.
   - [ ] Reuse or port the inspected `banana_coils_io.load_biotsavart`, `banana_coils`, `tf_current_kA`, and `winding_surface_R0_a` logic only after the selected source contract has passed. If that helper stays under the CAD repo, promote it to a tracked non-runtime converter module before treating it as API.
   - [ ] Emit centerlines and metadata into the render artifact schema.
   - [ ] Port the light display-mesh generation from `generate_banana_cad.py` into a reusable function so the converter can optionally include generated coil solids.
   - [ ] Record validation metrics: frame parity error, centerline-to-generated-surface mean/max, radial/binormal half-extent probes, mesh watertightness, triangle counts, and source SHA-256.
   - [ ] Add a converter `--mode centerline-only|generated-solid` option; default to generated-solid for native and centerline-only for lightweight web artifacts.
   - [ ] Document the converter's Python/Simsopt dependencies in converter docs only. The viewer docs should say those dependencies are not viewer runtime dependencies.

3. Add a unified load plugin in the Bevy app.
   - [ ] Replace CSV-only UI naming with a generic `Load design` command while preserving CSV compatibility.
   - [ ] Split file acquisition from data interpretation: `file_load.rs` owns path/bytes acquisition, `csv_load.rs` owns CSV parsing, and new `boozer_render_load.rs` owns viewer artifact JSON parsing.
   - [ ] Detect file kind by extension and top-level shape:
     - `.csv` -> existing CSV path.
     - viewer render artifact JSON -> parse directly in Rust on native and web.
     - Simsopt `SIMSON` `BoozerSurface` or `BoozerSurfaceFiniteI` JSON -> on native, load a same-directory `<raw-stem>.viewer.json` sidecar when present; otherwise reject with "sidecar required". On web, reject with "preconvert required".
   - [ ] Do not spawn converter processes, resolve converter paths, inspect Python environments, or read Simsopt checkouts from the Rust app.
   - [ ] For raw Simsopt JSON rejection, show deterministic sidecar guidance that references the external converter documentation, not a local absolute converter path.
   - [ ] Preserve the current loaded dataset if conversion or parsing fails.

4. Render artifact geometry in-memory.
   - [ ] Add a `DynamicGeneratedCoils` resource that tracks entities spawned from the current render artifact.
   - [ ] Reuse existing materials and `Group::GeneratedCoil` for generated solids.
   - [ ] For artifact centerlines, reuse existing `Coils` and `CoilsChanged` so clearance and interference recompute through the existing path.
   - [ ] For artifact meshes, spawn `Mesh3d` entities directly from `RenderedMesh` vertices/indices instead of requiring `AssetServer` to load a temporary GLB.
   - [ ] Ensure replacing a dropped artifact despawns the prior dynamic generated-coil entities without touching fixed `hbt_assembly.glb` and `bananas_from_step.glb` entities.
   - [ ] Keep generated coils excluded from vessel/shell interference harvest, matching the current fixed `bananas_generated.glb` semantics.

5. Design the load experience.
   - [ ] Add a drop-hover overlay state using Bevy UI: neutral idle, hover valid, hover invalid, loading/parsing, loaded, rejected.
   - [ ] Keep button/icon treatment consistent with current top-right tool buttons; use one `Load design` action rather than separate visible controls for every file type.
   - [ ] Document the load pattern as a design-system component: variants, states, tokens, focus behavior, keyboard behavior, and error/status copy.
   - [ ] Add an unobtrusive source/provenance status line: file name, coil count, units, source class, and conversion mode.
   - [ ] Add a dismissible error/status panel with concise messages and a "details" expander for artifact-embedded converter diagnostics or validation metrics.
   - [ ] Add keyboard support: `L` opens the load picker; `Escape` dismisses error/details; tab order reaches load controls before detail controls.
   - [ ] Add accessible labels/name-role-value for load button, status, errors, and toggles; ensure focus indicators are visible.
   - [ ] Do not add large instructional prose to the main viewport; keep help in tooltip/details UI.

6. Add provenance and validation reporting.
   - [ ] Extend `CadOverlayInfo` or add `LoadedDesignInfo` so UI can show source SHA-256, converter version, source contract family, lineage verdicts, Simsopt version when known, schema version, coil count, and generated mesh triangle count.
   - [ ] Add a load-history entry in memory only for the current session; do not persist absolute local paths into committed assets.
   - [ ] If the artifact includes generated-solid validation metrics, surface mean/max centerline-to-surface distance and radial/binormal half-extents in the HUD/details panel.
   - [ ] Reject artifacts whose declared units are not metres or whose coil IDs are duplicated/missing.
   - [ ] Do not let the viewer promote or downgrade physics contract status. It may display `promotion_eligible` and lineage fields from the artifact, but the converter owns those verdicts.

7. Document the workflow.
   - [ ] Update `hbt_clearance_viewer/IMPLEMENTATION_PLAN.md` with the new load/render phase.
   - [ ] Add `hbt_clearance_viewer/docs/boozer_render_artifact_schema.md` with schema fields, examples, and native/web support matrix.
   - [ ] Add example converter commands using a real path such as `runs/current_ablation_final_core_2026-06-03/D_vacuum_descent_v3/.../surf_opt_boozer_surface.json`.
   - [ ] Add a baseline-original example showing `--contract-family baseline_original_vacuum --source-root /Users/suhjungdae/code/hbt-compare/repos/baseline-original`.
   - [ ] Record the Context7/official-docs anchors, the current Bevy/rfd versions, and the exact `simsopt-surrogate` commit used for converter validation.

## Validation Plan

- [ ] `cd /Users/suhjungdae/code/columbia/simsopt-surrogate && python -m py_compile examples/single_stage_optimization/banana_opt/viewer_export.py`
- [ ] `cd /Users/suhjungdae/code/columbia/simsopt-surrogate && python -m pytest tests/geo/test_stage2_single_stage_handoff.py tests/geo/test_boozersurface.py -q` or the narrower converter/lineage tests added for this feature.
- [ ] Add converter tests that convert one `simsopt_surrogate_vacuum` fixture, one `simsopt_surrogate_finite_i` fixture, and one `baseline_original_vacuum` fixture, then assert contract family, lineage validation, coil count, units, source class, and SHA-256 metadata.
- [ ] Add a regression test that legacy finite-current JSON routed through `load_boozer_finite_i(...)` produces the same viewer artifact as the current single-stage loader path.
- [ ] Add a regression test that a baseline-original finite-current-looking payload with an `I` key or `BoozerSurfaceFiniteI` reference is rejected under `--contract-family baseline_original_vacuum`.
- [ ] Mirror the baseline `boozer_json_vacuum_lineage(...)` plain/reject fixtures into converter tests. The local command `cd /Users/suhjungdae/code/hbt-compare/repos/baseline-original && python -m pytest tests/geo/test_hbt_banana_hardware_metrics.py -q` is useful only as working-tree evidence while those helper/test files remain untracked.
- [ ] `cd /Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer && cargo test -p hbt-clearance-core render_artifact -- --nocapture`
- [ ] `cd /Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer && cargo test -p hbt-clearance-core csv`
- [ ] `cd /Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer && cargo test -p hbt-clearance-core interference`
- [ ] `cd /Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer && cargo test -p hbt-clearance-app`
- [ ] `cd /Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer && cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cd /Users/suhjungdae/code/columbia/CAD/banana_coils/hbt_clearance_viewer && cargo fmt --check`
- [ ] `cd /Users/suhjungdae/code/columbia/CAD/banana_coils && python3 -m py_compile hbt_clearance_viewer/tools/banana_coils_io.py hbt_clearance_viewer/tools/export_sample_coils.py hbt_clearance_viewer/tools/generate_banana_cad.py` plus the external converter module if it lives outside the CAD repo.
- [ ] In the converter environment, run import checks for converter-side dependencies such as Simsopt, `build123d`, and `trimesh`; those checks are converter validation, not viewer runtime validation.
- [ ] Run converter on a real BoozerSurface JSON from `/Users/suhjungdae/code/columbia/autoresearch/runs/current_ablation_final_core_2026-06-03/D_vacuum_descent_v3` and verify the output JSON parses with Rust tests.
- [ ] Compare converter centerline output against current `export_sample_coils.py` CSV output for the same source; coordinates and currents must match within formatting tolerance.
- [ ] Validate generated mesh orientation: radial half-extent near 10 mm and binormal half-extent near 14.5 mm for the 29 mm x 20 mm conductor envelope.
- [ ] Native manual test: drag preconverted viewer render artifact JSON onto the app; verify render, toggles, HUD provenance, and no stale prior layer.
- [ ] Native manual test: drag raw Simsopt `surf_opt_boozer_surface.json` onto the app with `<raw-stem>.viewer.json` present; verify the sidecar renders and that no converter process runs.
- [ ] Native manual test: drag raw Simsopt `surf_opt_boozer_surface.json` without the sidecar; verify it is rejected with sidecar guidance and the current scene remains unchanged.
- [ ] Native manual test: drag malformed JSON and wrong-object JSON; verify current scene remains unchanged and error status is visible.
- [ ] Web manual test: load preconverted render artifact JSON through picker; verify render and accessible status; verify raw Simsopt JSON is rejected with the same preconversion message.
- [ ] Dependency audit: prove the Rust diff adds no Simsopt, Python, subprocess, CAD, mesh-conversion, or new parser crate dependencies.
- [ ] Accessibility pass: keyboard-only load/reject/details path, visible focus, status text announced, touch target >= 44 px, contrast >= WCAG 2.1 AA.
- [ ] Screenshot/check visual inspection across desktop and web viewports: generated coils are visible, independently toggleable, and not occluding fixed CAD/vessel controls.

## Risks and Mitigations

- Risk: Reimplementing Simsopt `SIMSON` deserialization in Rust becomes brittle and incomplete.
  Mitigation: Keep raw Simsopt JSON interpretation outside the viewer in the converter and define a viewer-owned artifact schema for Rust.

- Risk: Users expect raw Simsopt JSON to render directly after drag-drop.
  Mitigation: Reject raw `SIMSON` JSON with explicit preconversion guidance and keep viewer behavior identical on native and web.

- Risk: The converter becomes an implicit viewer dependency through app configuration or subprocess code.
  Mitigation: Do not add converter paths, Python executables, environment variables, or subprocess spawning to the Rust app. Keep converter docs and commands outside the runtime.

- Risk: Artifact files become too large if every generated solid is stored at high mesh density.
  Mitigation: Default to the light display mesh density already used by `generate_banana_cad.py`; support centerline-only artifacts.

- Risk: Converter and viewer disagree on coil ordering or conductor frame.
  Mitigation: Keep converter adapters as the coil-selection SSOT for each source contract, reuse `banana_coils_io.py` where applicable, and add parity tests against `geom.rs` frame fixtures.

- Risk: Finite-current artifacts are accepted without preserving their lineage semantics.
  Mitigation: Route finite-current raw JSON through converter-side `json_compat.load_boozer_finite_i(...)` and `artifact_contracts.validate_boozer_surface_json_current_lineage(...)`; record `source_object_class`, `contract_family`, and current metadata in the viewer artifact.

- Risk: Baseline-original vacuum-current artifacts get conflated with surrogate finite-current diagnostics.
  Mitigation: Add `baseline_original_vacuum` as a separate converter contract family that reproduces the baseline `boozer_json_vacuum_lineage(...)` rule: plain upstream `BoozerSurface`, no `I` key, no `BoozerSurfaceFiniteI`.

- Risk: Silent unit/frame mistakes create plausible but wrong geometry.
  Mitigation: Require explicit units/frame fields, reject non-metre artifacts, preserve Z-up physical frame, and include source SHA-256 plus validation metrics.

- Risk: UI adds clutter to a dense CAD viewer.
  Mitigation: Use one load command, transient drop overlay, compact source status, and details-on-demand for converter diagnostics.

## Completion Criteria

- [ ] Native viewer accepts `.csv`, viewer render artifact `.json`, and raw Simsopt JSON with an existing same-directory `<raw-stem>.viewer.json` sidecar; raw without sidecar is rejected with clear sidecar guidance.
- [ ] Web viewer accepts `.csv` and viewer render artifact `.json`, and rejects raw Simsopt JSON with the same clear message.
- [ ] Dropped viewer render artifact JSON renders the corresponding centerline and optional generated-solid coil layer.
- [ ] Rust viewer implementation adds no Simsopt, Python, subprocess, CAD, mesh-conversion, or new parser crate dependency.
- [ ] External converter can emit viewer artifacts for `simsopt_surrogate_vacuum`, `simsopt_surrogate_finite_i`, and `baseline_original_vacuum` inputs, with contract family and lineage fields preserved.
- [ ] Source provenance and conversion validation metrics are visible in the UI and covered by tests.
- [ ] Failed loads preserve the previous scene and emit visible, non-sensitive diagnostics.
- [ ] Design review criteria are met: consistent control pattern, clear states, keyboard path, focus visibility, and accessible status/error text.
- [ ] Documentation includes commands, schema, source requirements, and native/web support matrix.

## Open Questions

- Should the converter live only in `simsopt-surrogate`, in a dedicated converter package, or as a repo utility that is clearly not part of the Rust runtime?
- Should converted artifacts be stored beside source runs, under an ignored converter output directory, or under a repo-level archive with source SHA-256 names?
- Should generated-solid meshes be included in the JSON artifact, emitted as sidecar GLB, or both?
- Should a future hosted service convert raw Simsopt JSON server-side, or is explicit local preconversion sufficient?
