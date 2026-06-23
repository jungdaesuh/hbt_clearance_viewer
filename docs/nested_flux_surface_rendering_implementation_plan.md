# Nested Flux Surface Rendering — Implementation Plan

## Purpose

Add the ability to render **flux surfaces** (the BoozerSurface boundary, a closed
toroidal shell) in the HBT clearance viewer — both a **single** surface and an
ordered **nested set** of concentric surfaces (e.g. the `inner0 ⊂ inner1 ⊂ outer`
family from a multi-surface run). Today the viewer decodes raw BoozerSurface JSON
into coil **centerlines only** (`boozer_decode.rs` → `conversion_mode:
"centerline_only"`); the flux surface itself is never meshed or drawn. This file
is the execution plan for closing that gap.

Scope decision recorded by the feasibility analysis (2026-06-23): take the
**native Rust tensor‑Fourier decode** path (the surface is re‑evaluable and stays
tied to the loaded JSON), not the GLB‑drop quick path (frozen, decorative,
stale‑pairing‑prone). See `docs/cad_simsopt_overlay_implementation_plan.md` and
`docs/boozer_surface_json_drag_drop_render_implementation_plan.md` for adjacent
work this builds on.

## Goals

- Decode a `SurfaceXYZTensorFourier` flux surface from raw SIMSON JSON natively in
  Rust (no Python sidecar), tessellate it to a closed toroidal `geom::Mesh`,
  pinned against `simsopt`'s own `gamma()` at parity.
- Render one translucent, double‑sided flux‑surface shell for a single surface.
- Render an **ordered nested set** of N shells from N surface files, sorted by
  `BoozerSurface.targetlabel` (volume), as concentric entities under one design.
- Make nesting actually perceivable: correct transparent compositing (OIT),
  cutaway (already auto‑applies), and per‑shell visibility/opacity controls.
- Gate rendering on per‑surface validity so a non‑nested/broken surface is flagged,
  not silently drawn as a tangle.

## Non-Goals

- Feeding the flux surface into the **clearance / interference engine**. The
  surface is decorative; clearance pairs coils with banana‑coil *solids*
  (`interference.rs cad_surface_deviation`), not a flux surface. Out of scope
  unless explicitly requested later.
- The GLB‑ingest quick path (add a `Group` variant + node‑name map for a
  build123d‑exported surface STL/GLB). Recorded as a rejected alternative.
- Computing/optimizing surfaces. We render what the solver already produced.
- Finite‑current (`BoozerSurfaceFiniteI`) special‑casing beyond reading the
  surface DOFs (the example data is `strict_vacuum`, `boozer_surface_has_i_field:
  false`).

## Current Context

Confirmed by direct inspection (2026-06-23):

- **Flux surface representation** = `SurfaceXYZTensorFourier` (`mpol=10, ntor=10,
  nfp=5, stellsym=true`), DOFs named `x(m,n)/y(m,n)/z(m,n)` (~661 with stellsym).
  The `simsopt` formula (verified against local source
  `simsopt-surrogate/src/simsopt/.../surfacexyztensorfourier.py`):
  `x̂=Σ x_{ij} w_i(θ)v_j(φ)`, `ŷ` likewise, then
  `x = x̂ cosφ − ŷ sinφ`, `y = x̂ sinφ + ŷ cosφ`, `z = Σ z_{ij} w_i(θ)v_j(φ)`,
  with `w_i ∈ {1,cos mθ,sin mθ}`, `v_j ∈ {1,cos(nfp φ),sin(nfp φ),…}`, angles ×2π,
  units metres. stellsym uses a checkerboard `(i,j)` block selection.
- The existing `boozer_decode::surface_rz_xyz` (`boozer_decode.rs:674`) evaluates a
  **`SurfaceRZFourier`** — the low‑mode (`mpol=1`) **coil winding surface**, used
  only to place CWS coil centerlines. It is **not** a flux‑surface evaluator. A new
  tensor‑Fourier `gamma` is genuinely net‑new.
- `decode_boozer_surface_json` (`boozer_decode.rs:145`) requires a `BiotSavart`
  (`graph.biot_savart()` at `:152`) and follows only the coil branch
  (`:165-201`); it sets `winding_surface: None` (`:227`) and `generated_meshes:
  Vec::new()` (`:231`). **Surface‑only files have no `BiotSavart`** and would error.
- Artifact schema (`render_artifact.rs`): `BoozerRenderArtifact` (`:24-41`) holds
  `winding_surface: Option<WindingSurface>` (only `{r0_m,a_m}` scalars, `:108-113`)
  and `generated_meshes: Vec<RenderedMesh>` (`{id,positions,indices}`, `:135-149`),
  validated by `validate_meshes` (`:411-463`). `SCHEMA_VERSION = 1` is asserted
  (`:282`); new fields must be `#[serde(default)]`. `RenderedMesh.positions` are
  `f32` (`:138`).
- Meshing primitives (`geom.rs`): `Mesh{positions:Vec<[f32;3]>, indices:Vec<u32>}`
  (`:29-32`), no normals field (normals computed downstream). The torus quad‑stitch
  pattern lives in `sweep_closed_profile` (`:130-164`, `j2=(j+1)%m`, `i2=(i+1)%n`)
  but is specialized to a swept cross‑section, not a `(θ,φ)` surface grid.
- Render path (app): `to_bevy_mesh` (`coils.rs:130-138`,
  `Mesh::new(TriangleList)`+`with_computed_normals()`) → spawn template
  `spawn_generated_meshes` (`csv_load.rs:858-896`) spawns `Mesh3d` +
  `MeshMaterial3d(ClipMaterial)` + `LoadedDesignEntityTag` + `CoilSolidTag` +
  `ChildOf(MachineRoot)`, despawned by `design_id` (`:937-947`).
- Materials: every renderable uses `ClipMaterial = ExtendedMaterial<StandardMaterial,
  ClipExt>` (`materials.rs:58`) so cutaway auto‑applies. Translucent precedent
  exists: vessel `alpha 0.16, AlphaMode::Blend, double_sided:true, cull_mode:None`
  (`state.rs:757-765`). **No OIT and no explicit `Msaa`** anywhere (grep clean) — so
  Bevy's default 4× MSAA is active, which is incompatible with OIT (see Risks).
- Camera spawn: `setup_camera` (`camera.rs:241-297`) spawns the single `Camera3d`
  + `EditorCam` + `ViewerCamera`. OIT settings would attach here.
- Design model: `LoadedJsonDesign`/`LoadedJsonDesigns{designs:Vec<…>}`
  (`state.rs:300-319`) already supports N meshes × M designs.
- Build target: desktop (wgpu native) **and an eventual wasm/WebGL2 build**
  (`Trunk.toml`, WebGL2 backend on, WebGPU off) — relevant to the OIT risk.

## Rationale

Most of the pipeline already exists: the artifact can carry meshes, the spawn
template is a near‑verbatim analog, translucent + double‑sided materials and
cutaway are proven, and the design model holds N meshes. The genuinely new work is
narrow: (1) a `SurfaceXYZTensorFourier` tessellator, (2) a coil‑independent surface
decode + a small typed multi‑surface artifact slot, (3) enabling OIT so concentric
shells composite correctly (Bevy sorts transparency per‑entity, which mis‑orders
nested shells; Bevy ships the `core_pipeline::oit` module precisely for this case).
Native decode keeps the surface tied to the
loaded graph and re‑tessellatable at any resolution; the GLB path can't, and adds a
stale‑pairing hazard.

## Assumptions

- A nested set is presented as **N separate surface files** the user loads
  together; there is no in‑file manifest naming siblings (confirmed). Ordering
  authority is each file's `BoozerSurface.targetlabel` (= `Volume`).
- Surfaces in the example data nest cleanly because all targetlabels (0.010, 0.030,
  0.050) are far below the project's Boozer‑surface breakdown (vol≈0.14–0.16, see
  `memory/project_volume_sweep_findings.md`). The general feature must not *assume*
  this.
- f32 vertex precision is adequate (~0.1 µm at 1 m radius).
- `simsopt` is importable in the test environment for generating the golden
  `gamma()` parity fixture (confirmed: `simsopt-surrogate/src/simsopt`).

## Implementation Plan

1. **Core — `SurfaceXYZTensorFourier` tessellator** (`crates/core`)
   - [ ] Add a grid→mesh helper in `geom.rs` (generalize the `sweep_closed_profile`
         quad‑stitch at `:145-157` to a wrapped `(nθ × nφ)` torus grid →
         `Mesh`), reused by the surface evaluator. Boundary‑free, both wraps closed.
   - [ ] New `crates/core/src/surface_fourier.rs`: parse `SurfaceXYZTensorFourier`
         DOFs (`x(m,n)/y(m,n)/z(m,n)`, `nfp`, `stellsym`) and implement `gamma`:
         build `x̂,ŷ,ẑ` from the separable `w_i(θ)·v_j(φ)` basis, apply the `cosφ/
         sinφ` rotation, honor the stellsym block selection. Sweep φ over full
         `[0,1)` (all field periods — the `nfp` factor makes the series whole‑torus
         periodic, so no explicit rotate‑and‑copy needed).
   - [ ] Reuse the SIMSON graph walker from `boozer_decode.rs` (the private `Graph`
         helpers `deref`/`field`/`as_f64`). Refactor `Graph` into a shared
         submodule (`boozer_decode` + `surface_fourier` both use it) to keep DRY;
         do **not** duplicate the walk.
   - [ ] `parse_mode_indices` (`boozer_decode.rs:731`) already parses `name(m,n)` —
         reuse for the `x(m,n)` DOF names.

2. **Core — coil‑independent surface decode + artifact slot** (`crates/core`)
   - [ ] `decode_flux_surface_json(text, display_name) -> FluxSurface` that follows
         `BoozerSurface.surface` **or** accepts a bare `SurfaceXYZTensorFourier`
         file (e.g. `surf_chomp`, `surf_best_accepted_inner0.json`). Must **not**
         call `graph.biot_savart()` — surface‑only files have no coils. Read
         `BoozerSurface.targetlabel` + `label` class for ordering/role when present.
   - [ ] Schema: add `#[serde(default)] pub flux_surfaces: Vec<FluxSurfaceMesh>` to
         `BoozerRenderArtifact` (`render_artifact.rs:24-41`), where `FluxSurfaceMesh
         { id: String, volume_label: Option<f64>, positions: Vec<[f32;3]>, indices:
         Vec<u32> }`. Keep `SCHEMA_VERSION = 1` (the `serde(default)` keeps old
         `.viewer.json` parsing). Extend `validate_artifact` (`:276-303`) to validate
         the new field via the existing `validate_meshes` logic (`:411-463`), and add
         a `RenderArtifactError::InvalidFluxSurface`.
         - Decision: typed field (carries `volume_label` + ordering semantics) over
           the MVP shortcut of reusing `generated_meshes` with an id convention.
           Note the MVP shortcut in Open Questions if schedule pressure appears.
   - [ ] Multi‑surface assembler: take N decoded `FluxSurface`, sort ascending by
         `targetlabel`, tessellate each, emit them as the ordered `flux_surfaces`
         vec (Vec order == nesting order, inner→outer).

3. **App — render the shells** (`crates/app`)
   - [ ] `spawn_flux_surfaces` mirroring `spawn_generated_meshes`
         (`csv_load.rs:858-896`): for each `flux_surfaces[i]`, `meshes.add(to_bevy_mesh
         (..))`, spawn `Mesh3d` + the new translucent material + a new
         `FluxSurfaceTag { design_id, surface_index: i, volume_label }` +
         `LoadedDesignEntityTag{design_id}` + `ChildOf(MachineRoot)`. Track for
         despawn‑by‑`design_id` (extend the `DynamicGeneratedCoils`‑style registry or
         add a sibling).
   - [ ] Translucent material: `clip_material(StandardMaterial{ base_color: <hue with
         alpha ~0.12–0.25>, alpha_mode: AlphaMode::Blend, cull_mode: None,
         double_sided: true, ..})`. Add a `Group::FluxSurface` arm in
         `Group::material()` (`state.rs:755-833`) or a dedicated constructor in
         `materials.rs`. Optionally scale alpha by `surface_index` so inner shells
         read more solid.
   - [ ] **Enable OIT**: attach `bevy::core_pipeline::oit::
         OrderIndependentTransparencySettings { layer_count: 8, alpha_threshold:
         <tuned> }` (fields are `i32`/`f32`; not in the prelude — import the full
         path) to the `Camera3d` in `setup_camera` (`camera.rs:244-284`). This is
         the fix for nested‑transparency mis‑sort (Bevy sorts transparency
         per‑entity; the `oit` module exists to solve exactly the nested‑shell
         case).
   - [ ] **Required co‑change: disable MSAA on that camera** (`Msaa::Off`). Verified
         hard requirement: `bevy_core_pipeline-0.18.1/src/oit/mod.rs:165-169`
         `check_msaa` **panics** ("MSAA is not supported when using
         OrderIndependentTransparency") if a camera carries OIT with
         `samples() > 1`. The app currently sets no `Msaa` (Bevy default = 4×), so
         OIT without `Msaa::Off` panics at startup. Losing 4× MSAA aliases the shell
         edges — add FXAA/SMAA/TAA as compensating AA if edge quality regresses.
   - [ ] **Feature‑gate OIT** (desktop only): on the wasm/WebGL2 build the OIT
         plugin will not load (see Risks). The shell material must render correctly
         with OIT absent, so the gate must compile and run without it.

4. **App — UX to perceive nesting** (`crates/app`)
   - [ ] Per‑shell visibility toggles + an opacity slider in `ui.rs`, keyed on
         `FluxSurfaceTag.surface_index` (today visibility is per‑group/per‑design
         only). Drive `Visibility` and material alpha.
   - [ ] Cutaway: verify the new `ClipMaterial` shells are clipped by the existing
         equatorial/toroidal planes (`cutaway.rs` `sync_clip_planes`, which stamps
         every `ClipMaterial` asset) — should be automatic.
   - [ ] Selection: add `Selected::Surface` to `selection.rs` (`enum Selected`,
         `:64`) + a
         picking branch and inspector line (surface index + volume label). Document
         that picking returns the front‑most shell through glass; cutaway
         disambiguates inner shells.

5. **Physics gating + provenance** (`crates/core` + `crates/app`)
   - [ ] Per‑surface validity gate: skip/flag a surface whose `targetlabel` exceeds a
         breakdown threshold or whose tessellation is degenerate. Surface a HUD
         warning rather than drawing a tangle.
   - [ ] Optional nesting check: verify `inner ⊂ outer` (inner vertices inside the
         outer shell at matching φ); warn on violation. Cheap sanity guard for the
         "near breakdown" case.

## Validation Plan

- [ ] `cargo test -p hbt-clearance-core` — **parity test**: tessellate `surf_chomp`
      (and one checkpoint surface) and compare vertices to a golden `simsopt
      SurfaceXYZTensorFourier.gamma()` dump from the same DOFs, at `<1e-9 m`
      (mirrors `tests/boozer_decode_parity.rs`).
- [ ] `cargo test -p hbt-clearance-core` — **schema back‑compat**: an existing
      `.viewer.json` (no `flux_surfaces`) still parses; an artifact with
      `flux_surfaces` round‑trips and validates; malformed surface mesh is rejected.
- [ ] `cargo test -p hbt-clearance-core` — centerline parity unchanged
      (`boozer_decode_parity.rs` still green; the surface path is additive).
- [ ] `cargo test -p hbt-clearance-app` — `spawn_flux_surfaces` spawns exactly N
      entities for an N‑surface artifact; remove‑by‑`design_id` despawns all N.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` (no `--all-features`:
      the Bevy feature set is curated — WebGPU is intentionally off, WebGL2 on).
- [ ] Manual (use the `run` skill / `cargo run -p hbt-clearance-app`): load the three
      checkpoint surfaces (`surf_best_accepted_{inner0,inner1,outer}.json`), confirm
      3 concentric translucent shells, correct compositing with OIT on (orbit the
      camera — no flicker), cutaway slices through the stack, per‑shell toggle/opacity
      work. Capture a screenshot.
- [ ] Single‑surface smoke: load `surf_chomp_boozer_surface.json` (bare surface, no
      coils) — must render one shell and **not** error on the missing `BiotSavart`.
- [ ] wasm sanity (if the web build is exercised): confirm the OIT feature‑gate
      compiles out cleanly and that shells still render on WebGL2 with OIT absent
      (the OIT plugin will not load there — see Risks).

## Risks and Mitigations

- Risk: Nested transparent shells composite incorrectly — Bevy sorts the
  transparent pass per‑entity by distance, which mis‑orders concentric shells
  (flicker as the camera orbits).
  Mitigation: enable `OrderIndependentTransparencySettings` (layer_count≈8) on the
  camera.
- Risk: **Enabling OIT panics at runtime if MSAA is left on.** Verified:
  `bevy_core_pipeline-0.18.1/src/oit/mod.rs:165-169` panics when an OIT camera has
  `samples() > 1`; the app uses the default 4× MSAA.
  Mitigation: set `Msaa::Off` on the camera as part of the OIT change (task 3); add
  FXAA/SMAA/TAA if shell‑edge aliasing regresses.
- Risk: **OIT does not load on the wasm/WebGL2 target.** Verified:
  `oit/resolve/mod.rs:30-84` requires `DownlevelFlags::FRAGMENT_WRITABLE_STORAGE`
  and `max_storage_buffers_per_shader_stage ≥ 2`; WebGL2 lacks fragment‑writable
  storage, so the OIT plugin is silently **not loaded** (warn, not panic).
  `Trunk.toml` ships the WebGL2 backend (WebGPU off).
  Mitigation: feature‑gate OIT (desktop on, web off); web fallback = sorted
  `AlphaMode::Blend` with depth‑write off, or render a single shell at a time.
- Risk: stellsym block‑selection or angle‑sign error yields a wrong/torn surface.
  Mitigation: the `gamma()` parity test against `simsopt` is the guard; fail closed.
- Risk: surface‑only files (`surf_chomp`, `surf_best_accepted_inner0.json`) have no
  `BiotSavart` and break the existing decode.
  Mitigation: the new decode path never calls `graph.biot_savart()`; covered by the
  single‑surface smoke test.
- Risk: duplicating the SIMSON graph walker (DRY violation) between `boozer_decode`
  and `surface_fourier`.
  Mitigation: refactor `Graph` + helpers into a shared submodule first (task 1).
- Risk: surfaces near breakdown self‑intersect / do not nest, drawn as a tangle.
  Mitigation: per‑surface validity gate + optional nesting check (task 5); example
  data (vol 0.01–0.05) is in the safe regime.
- Risk: schema change breaks artifact validation for old files.
  Mitigation: `#[serde(default)]`, `SCHEMA_VERSION` unchanged, back‑compat test.

## Completion Criteria

- [ ] A single flux surface renders as a translucent double‑sided shell from raw
      `*_boozer_surface.json` **and** from a bare surface file, with no Python.
- [ ] The three checkpoint surfaces render as an ordered nested set of concentric
      shells with correct compositing (OIT) and working cutaway + per‑shell
      visibility/opacity.
- [ ] Tessellator matches `simsopt gamma()` at `<1e-9 m` (golden test green).
- [ ] All existing tests (centerline parity, artifact validation) remain green;
      clippy clean.
- [ ] Plan‑relevant docs updated (this file checked off; a note added to the viewer
      changelog/README if one tracks features).

## Open Questions

- Load UX for a nested set: explicit multi‑select of N files, or auto‑discover
  sibling `inner*/outer` files by filename convention? Convention is fragile (no
  in‑file sibling manifest) — recommend explicit multi‑select / a small manifest.
- Typed `flux_surfaces` field (recommended) vs MVP reuse of `generated_meshes` with
  an id convention — decide if schedule pressure appears.
- OIT support on the wasm/WebGL2 build — confirm before committing to it as the
  primary compositing fix on web.
- Default tessellation resolution (`nθ × nφ`) — 64×256 (~32k tris/shell) is the
  working assumption; expose as a constant.
- Should the rendered surface ever feed clearance/deviation, or stay strictly
  decorative? (Currently a non‑goal.)
