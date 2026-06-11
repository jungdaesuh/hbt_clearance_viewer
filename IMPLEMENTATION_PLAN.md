# HBT-EP Clearance Viewer — Rust/Bevy Port Implementation Plan

## Purpose

Track the build of a pure-Bevy desktop + web replacement for
`../hbt_coil_clearance_viewer.html`, from the verified pure-logic core through a
full-featured viewer with a true swept-solid interference engine. This file is
the execution + review + progress artifact; design rationale and the verified
API/version facts live in `../bevy_port_brainstorm.md`.

Phase 1 (the `hbt-clearance-core` crate) is **done and committed** (`b189479`);
this plan covers Phases 2–9 and keeps Phase 1 as a completed reference.

## Goals

- A single Rust source tree producing both a native binary (macOS/Linux/Win) and
  a wasm web build, with no three.js and no JS UI framework (pure `bevy_ui`).
- Visual + interaction parity with the HTML viewer: grouped machine render,
  coil conductors + U-channel frames, Filament/As-built and ±pair/Clearance
  modes, cutaway, HUD, hover tooltips, group toggles, vessel α, spin/reset,
  drag-drop CSV.
- A **true surface-to-surface interference** engine (parry3d) replacing the
  centerline + 29 mm worst-case heuristic — the headline new capability.
- Every physics/geometry claim in the core stays pinned to the JS golden or a
  new golden of its own.

## Non-Goals

- Solid capping of cutaway sections (hollow cuts match the original; capping is a
  later stretch).
- Editing/optimizing coils — this is a viewer/inspector, not a designer.
- Re-deriving the equilibrium/coil physics; we validate geometry only (same scope
  boundary the clearance report states).
- Mobile/touch tuning beyond what `bevy_ui` + the camera give for free.

## Current Context

- **Repo:** `columbia` repo, branch `feat/hbt-clearance-viewer-port`. Workspace at
  `CAD/banana_coils/hbt_clearance_viewer/`.
- **Core crate (`crates/core`, `hbt-clearance-core`) — committed, verified:**
  - `compute(&CoilSet, &Params) -> ClearanceReport` (analytic; JS-golden to 1e-9 mm).
  - `ClearanceReport { per: Vec<(String, PerCoil)>, cc_min, cc_pair: [String;2],
    cc_loc: Option<[Point;2]>, cc_asbuilt, wall_min, outboard_fits, shell_min,
    shell_asbuilt }`; `PerCoil { cc, cc_with, wall, shell, status }`;
    `Status { Green, Amber, Red }` (`.as_str()`).
  - `CoilSet` (first-seen order preserved, order-preserving `Deserialize`),
    `Coil { id, points }`, `Point = [f64;3]`.
  - `parse_coil_csv(&str) -> Result<ParsedCsv{coils,meta}, CsvParseError::NoCoils>`.
  - `Params` (`Default` = canonical contract; `apply_meta` = the `applyMeta` map).
  - Tests: `tests/parity.rs` (golden), `tests/csv.rs` (real `assets/sample_coils.csv`).
    `tools/gen_golden.mjs` regenerates `tests/golden/*.json` from the HTML.
- **Asset, confirmed usable:** `../hbt_assembly.glb` (glTF 2.0, 23 named meshes ==
  the `MANIFEST` groups: `vessel_large_ports`, `vessel_small_ports`, `shells`,
  `sensors_PA`, `sensors_TA`, `mounts_HFS_sol`, `mounts_LFS_sol`,
  `remc_end_flange`, `remc_mid_chamber`, `remc_shaft_collars`, `sample_*`,
  `frame_piece_*`; **plus** `banana_frame_channel`, `banana_collars`), **no
  embedded materials** — we assign per-group materials in code.
- **CAD overlay asset, implemented 2026-06-01:** `crates/app/assets/bananas_from_step.glb`
  is generated from the Vectorworks STEP banana solids via Autodesk Fusion MCP
  tessellation and contains 10 named nodes (`banana_coil_1..10`, 22,334 triangles).
  `crates/app/assets/frame_contract.json` records source STEP provenance,
  Fusion cm→viewer m registration, and `centerline_extraction_from_step=false`.
  The app loads this as a dedicated `Group::CadCoil` layer, independent from the
  simsopt CSV coil layer and from `Group::Banana` frame/collar reference hardware.
- **CAD overlay deviation:** `hbt-clearance-core` now exposes
  `cad_surface_deviation`, which maps each simsopt coil id to its assigned
  `banana_coil_<id>` STEP surface before running parry3d point-to-surface queries.
  It fails closed on missing assignments instead of using nearest-any-surface
  matching. The HUD reports global mean/max deviation; the bundled sample pins
  the assignment-preserving offset at mean ≈93 mm / max ≈229 mm.
- **Boozer render artifact ingest, implemented 2026-06-04:** the app's load path
  accepts either coil CSV or a preconverted viewer-owned JSON artifact
  (`artifact_type = hbt_clearance_boozer_render_artifact`, `schema_version = 1`).
  Raw Simsopt `SIMSON` / `BoozerSurface` JSON is not interpreted in Rust. Native
  raw-file drops resolve a same-directory `<raw-stem>.viewer.json` sidecar when
  present; otherwise the raw drop is rejected and must be converted with
  `simsopt-surrogate/examples/single_stage_optimization/banana_opt/viewer_export.py`.
  The artifact parser lives in the core crate, validates metre-frame centerlines
  plus optional generated meshes, and reports source lineage/provenance in the HUD.
- **HTML feature anchors still to port:** `seg-view` (Filament/As-built),
  `seg-color` (±pair/Clearance), `cb-tubes`, `cb-frames`, `opac` (vessel α),
  `cut-mode`/`cut-pos` (cutaway), `b-spin`, `b-reset`, `FileReader` (CSV
  drag-drop), `clippingPlanes` (cutaway), `Raycaster` (hover).
- **Toolchain:** rustc/cargo 1.89.0; Node v25 (golden gen). No wasm target yet.
- **Versions (verified 2026-06-01):** Bevy 0.18.x, parry3d 0.28.

## Rationale

- **Core/app split** keeps all physics+geometry knowledge in one no-GPU crate that
  stays golden-pinned and fast to test; the app crate owns only rendering/UI/input.
  Changing a clearance rule never touches render code, and vice versa (SSOT).
- **Load the GLB directly** (vs the old base64/packed-binary): node names already
  match groups and there are no materials to fight, so it's the lowest-ambiguity
  path and drops ~9 MB out of the wasm binary.
- **`bevy_ui` not egui**: the user asked for pure Bevy; cost is a small hand-rolled
  widget set, paid once.
- **parry3d for interference**: writing robust TriMesh distance/penetration by hand
  is in the "do not roll your own" computational-geometry category; parry is the
  maintained, BVH-accelerated, wasm-capable choice.
- **Cutaway via `ExtendedMaterial` + fragment `discard`**: Bevy has no built-in
  arbitrary clip plane; this is the confirmed-feasible, WebGL2-safe approach.

## Assumptions

- Bevy 0.18 builds cleanly on rustc 1.89 for both native and `wasm32-unknown-unknown`
  (verify by building; bump rustc if MSRV demands).
- The GLB's coordinate frame matches the coil CSV frame (both metres, same axes) so
  machine + generated coils register without a transform beyond the viewer's
  Z-up→Y-up root rotation (`root.rotation.x = -π/2` in the HTML).
- `assets/sample_coils.csv` is the default coil set shipped with the app (same
  5dg8x587 geometry the HTML inlines).
- WebGL2 is the web backend (broad support); WebGPU is a later build flag.
- Hollow cutaway sections are acceptable (parity with the HTML).
- parry3d's default `f32` precision is sufficient for mm-scale interference (the
  analytic f64 path remains the cross-check).

## Implementation Plan

### Phase 1 — Pure clearance core *(DONE — committed `b189479`)*
- [x] `Params` / `CoilSet` / `parse_coil_csv` ported (f64; order-preserving).
- [x] `clearance::compute` mirrors `clearances()`.
- [x] `tools/gen_golden.mjs` + `tests/golden/*.json` oracle.
- [x] Parity to 1e-9 mm incl. `cc_loc` and `cc_pair` order; CSV tests; clippy/fmt clean.
- Decision (2026-06-01): keep **first-seen coil order** (engine tie-breaks depend on it).
- Decision (2026-06-01): malformed numeric CSV cell drops its row (no silent zero-fill).

### Phase 2 — App scaffold + GLB render + camera
1. Add the app crate.
   - [ ] `crates/app` (`hbt-clearance-app`), `[[bin]]`, add to workspace `members`.
   - [ ] Deps: `bevy = "0.18"`, `hbt-clearance-core = { path = "../core" }`,
     `glam` (via Bevy re-export where possible). Pin exact versions; commit `Cargo.lock`.
   - [ ] App skeleton: `App::new().add_plugins(DefaultPlugins)`, dark clear color
     `0x0b0e14`, and the HTML's lighting rig: hemisphere + ambient + 2 directional
     lights + a point light parented to the camera.
2. Asset loading + materials.
   - [ ] Copy `../hbt_assembly.glb` → `assets/hbt_assembly.glb`.
   - [ ] Port the `GROUPS` table (color/opacity/metalness/roughness/side/depth_write)
     and the node-name→`Group` map (incl. `NICE` labels) into a `groups.rs` resource.
   - [ ] Load the GLB scene; on load, for each named mesh entity attach
     `MeshMaterial3d<StandardMaterial>` from its group + a `GroupTag(Group)` +
     `PartLabel(String)` component. Hide `banana_*` and `on:false` groups by default.
3. Camera + frame.
   - [ ] `root` entity with the Z-up→Y-up rotation; parent machine + coils under it.
   - [ ] Orbit camera (az/el/r) + pan + wheel zoom; port the HTML math, or use
     `bevy_panorbit_camera` (decide in-phase). Fit-to-bounding-sphere on startup.
   - [ ] `b-reset` behavior (recenter on bounds), `b-spin` toggle (auto-az).

### Phase 3 — Coil geometry + view/color modes + HUD
1. Geometry generation in core (display-grade).
   - [ ] Add `glam` to core. Port `frames(P, R0)` → per-point `{tangent, radial,
     tangential}`; golden-test against a Node dump of the HTML `frames()`.
   - [ ] Port `buildUChannel` (8-pt profile from `Params`; Type KK default
     46.1772 x 16.256 mm, 3 mm wall) →
     `(Vec<[f32;3]>, Vec<u32>)`; visual golden (vertex/tri counts + spot points).
   - [ ] Tube generation: closed Catmull-Rom (tension 0) through centerline +
     12-gon sweep (r = 6 mm) → mesh. (Display only; clearances never use it.)
2. App wiring.
   - [ ] Spawn one tube entity + one U-channel entity per coil with `CoilTag{id,kind}`.
   - [ ] `seg-view` Filament/As-built: frames visible only in As-built (mirror `applyView`).
   - [ ] `seg-color` ±pair/Clearance: port `pairColors` (circular-mean φ grouping)
     and `Status`→color; recolor system on a `CoilsChanged` event.
   - [ ] `cb-tubes` / `cb-frames` visibility toggles.
   - [ ] Callout: line + endpoint spheres at `report.cc_loc` (rebuilt on change).
3. `bevy_ui` chrome + widget kit.
   - [ ] `widgets.rs`: `checkbox_row`, `segmented`, `slider`, `dropdown`, `tooltip`
     (flexbox + `BackgroundColor`/`BorderColor`/`BorderRadius`; `Interaction`-driven).
   - [ ] HUD panel: cc/as-built/wall/shell with colored status dots, bound to
     `ClearanceReport`; title + legend panels styled like the dark-glass original.

### Phase 4 — Cutaway shader
- [ ] `ClipExt` material extension: `plane: Vec4` (`xyz` normal, `w` constant) +
  enable flag; WGSL fragment imports PBR fragment and `discard`s on the cull side.
- [ ] Wrap all machine + coil materials as `ExtendedMaterial<StandardMaterial, ClipExt>`.
- [ ] `Cutaway` resource (Off / Toroidal(angle) / Equatorial(height)); one system
  writes the plane uniform (mirror `updateClip`). `cut-mode` dropdown + `cut-pos` slider.

### Phase 5 — True swept-solid interference engine *(headline)*
1. Core engine (`interference.rs`, GPU-free).
   - [ ] Add `parry3d = "0.28"` + `gltf` (read GLB buffers in core) to core deps.
   - [ ] Build each as-built coil as a closed `TriMesh` (U-channel ∪ tube, capped
     ends, consistent winding) from the Phase 3 generators.
   - [ ] Build vessel/shell `TriMesh`es from the GLB buffers.
   - [ ] `interference(coils, machine) -> InterferenceReport`: per neighbor-pair and
     per coil-vs-vessel/shell `query::distance` + `closest_points` (witness points) +
     `query::contact` (signed penetration). Analytic `compute()` as broad-phase + cross-check.
2. App integration.
   - [ ] HUD shows real min gap + pass/fail vs 50 mm / 15 mm contracts; callout drawn
     on true nearest metal (witness points), not centerline.
3. Validation fixtures.
   - [ ] Known-overlap and known-gap fixtures → assert sign + magnitude of penetration/distance.

### Phase 6 — Picking / hover / remaining toggles
- [ ] `bevy_picking`: `Pickable` on machine + coil entities; `On<Pointer<Over>>`
  observer writes tooltip text (part label, or per-coil `cc`/as-built) into a
  cursor-tracking `bevy_ui` node (mirror `hover`).
- [ ] Per-group visibility checkboxes (from `GROUPS`), driven by `GroupTag`.
- [ ] `opac` vessel-α slider (0–1) on the vessel group's material opacity/`depth_write`.

### Phase 7 — Design load
- [x] Native drag-drop: read `FileDragAndDrop::DroppedFile { path_buf, .. }`,
  dispatch `.csv` through `parse_coil_csv`, dispatch viewer artifact `.json`
  through `parse_boozer_render_artifact`, emit `CoilsChanged`, rebuild + refit.
- [x] "Load design" button / `L` shortcut → `rfd` file dialog (native + wasm async)
  for CSV and viewer artifact JSON.
- [x] On `NoCoils` or invalid artifact JSON, show the warning banner and keep the
  current dataset/scene unchanged.
- [x] Render artifact provenance in HUD; optional generated meshes spawn as the
  `GeneratedCoil` layer and remain separate from static GLB/CAD overlays.

### Phase 8 — Web build
- [ ] `rustup target add wasm32-unknown-unknown`; Trunk `index.html` + `Trunk.toml`;
  copy `assets/`. (Bevy's `webgl2` feature is on by default — no action needed;
  `webgpu` is opt-in and deferred.)
- [ ] Web file-drop glue: `web-sys` `drop` listener reads `File`→bytes → channel/
  event into Bevy (the desktop drag-drop event carries no bytes on web).
- [ ] `console_error_panic_hook`; verify the `ClipExt` material transpiles under WebGL2.
- [ ] Measure parry3d wasm recompute cost on CSV reload; if too heavy, gate full
  interference to native and keep analytic on web (and `log()` the downgrade).
- [ ] Binary-size pass: build with `--profile wasm-release` (`opt-level="z"`, inherits `lto`/strip from release), then `wasm-opt`. Native `release` is `opt-level=3` for speed.

### Phase 9 — Polish
- [ ] Loading overlay (spinner) until assets + first frame ready (AssetServer gate).
- [ ] TF > 80 kA banner from `Params::tf_ka` (presentation layer).
- [ ] Stale-run banner when `run_id` contains "stale".
- [ ] Decide + wire the extra `banana_frame_channel` / `banana_collars` as optional toggles.

## Validation Plan

- [ ] `cargo test --workspace` green after every phase (core golden never regresses).
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check` clean.
- [ ] Phase 2: `cargo run` shows the grouped machine + 10 coils, orbit/zoom/fit work.
- [ ] Phase 3: frames + U-channel golden tests pass; ±pair grouping reproduces the
  HTML's coil color pairing on `sample_coils.csv`.
- [ ] Phase 4: toggling cutaway modes clips machine + coils; no clip when Off.
- [ ] Phase 5: interference fixtures assert correct distance and **signed** penetration;
  on `sample_coils.csv` the real coil-coil min gap is ≥ the centerline-minus-29 mm
  worst case and witness points lie on the solids.
- [ ] Phase 7: dropping a `−80 kA` CSV updates HUD + banner; a coil-less file errors loudly.
- [ ] Phase 8: `trunk serve` renders in a WebGL2 browser; drag-drop works; record
  wasm size + cold-load time.
- [ ] Acceptance: side-by-side with the HTML on `sample_coils.csv` — HUD numbers
  match the analytic path; visuals and interactions correspond.

## Risks and Mitigations

- Risk: Bevy 0.18 MSRV exceeds rustc 1.89, or wasm build breaks.
  Mitigation: build native + wasm early in Phase 2; bump toolchain if required;
  pin exact Bevy patch in `Cargo.lock`.
- Risk: `ClipExt` WGSL doesn't transpile under WebGL2 / GLSL.
  Mitigation: it's a plain fragment `discard` (no compute); test in-browser in Phase 8;
  fall back to per-group `Visibility` culling for cutaway if a shader path stalls.
- Risk: generated U-channel solid isn't watertight/correctly wound → parry `contact`
  penetration sign wrong.
  Mitigation: cap ends + assert consistent winding; Phase 5 known-overlap fixtures
  catch sign errors before app integration.
- Risk: GLB vessel/shell meshes are decimated/segmented (report flags shell
  segmentation) → surface-distance carries mesh-resolution error.
  Mitigation: report a ± tolerance like the HTML; keep analytic torus as cross-check.
- Risk: parry3d wasm recompute makes CSV reload janky on web.
  Mitigation: measure; gate full interference to native, analytic on web, and log it.
- Risk: `bevy_ui` widget work balloons.
  Mitigation: build the minimal widget kit once in Phase 3; reuse; no per-panel bespoke UI.
- Risk: f32 display/interference geometry vs f64 analytic core drift.
  Mitigation: clearances stay f64 (golden-pinned); only mesh/parry geometry is f32,
  where mm-scale precision is ample.

## Completion Criteria

- [ ] Native binary and wasm build both run the viewer with full feature parity to
  the HTML (machine, coils, modes, cutaway, HUD, hover, toggles, α, spin/reset, CSV).
- [ ] True interference engine live: HUD reports real min gap + contract pass/fail and
  the callout sits on actual nearest metal; analytic path retained as cross-check.
- [ ] `cargo test --workspace` (incl. core golden + frames/U-channel + interference
  fixtures) green; clippy `-D warnings` + fmt clean; `Cargo.lock` committed.
- [ ] Web build documented (Trunk command) with recorded wasm size + cold-load time.
- [ ] New dependencies (`bevy`, `parry3d`, `glam`, `rfd`, `web-sys`,
  `console_error_panic_hook`, `wasm-bindgen`; Trunk as a build tool) acknowledged by
  the user per the dependency gate.

## Open Questions

- Camera: hand-port the HTML orbit math (exact parity) or adopt `bevy_panorbit_camera`
  (less code, slightly different feel)? — decide in Phase 2.
- Web CSV drop a hard requirement, or is the `rfd` "Load CSV" button enough on web?
  — affects Phase 7/8 scope.
- Fidelity bar: pixel-faithful dark-glass clone, or clean Bevy look at the same info?
  — affects Phase 3 UI effort.
- Interference on web: acceptable to ship analytic-only on web if parry is too heavy?
  — decide after the Phase 8 measurement.
- Should the doc/feature branches (`docs/bevy-port-brainstorm`, this `feat/…`) be
  merged to `main`, or stay open until parity? — repo-workflow decision for the user.
