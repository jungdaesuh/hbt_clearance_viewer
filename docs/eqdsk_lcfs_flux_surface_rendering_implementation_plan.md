# EQDSK LCFS Flux Surface Rendering - Implementation Plan

## Purpose

Define the implementation path for showing the HBT-EP tokamak plasma boundary
from an EQDSK file in the Rust/Bevy clearance viewer. The target visual result is
a translucent LCFS shell loaded as viewer data and rendered by the existing
`flux_surfaces` mesh path, not a standalone PNG/GLB side artifact.

## Goals

- Convert an EQDSK LCFS boundary into a viewer artifact JSON that the Rust app can
  load through the existing design-load path.
- Render the LCFS as one translucent, double-sided `FluxSurfaceMesh` under
  `MachineRoot` in the same `simsopt_xyz_m` metre frame as CAD and banana coils.
- Preserve honest source provenance: the artifact must identify the source as an
  EQDSK/EFIT equilibrium, not as a Simsopt or Boozer surface.
- Include enough validation to trust the rendered shell for visual plasma-volume
  placement reasoning.

## Non-Goals

- Direct `.eqdsk` drag-drop into the viewer. The current viewer load path accepts
  `.csv` and viewer artifact `.json`; direct raw EQDSK ingest is a later feature.
- Adding the LCFS as a startup GLB alongside `hbt_assembly.glb` or
  `bananas_from_step.glb`.
- Feeding the LCFS surface into the swept-solid hardware/contact oracle. This plan
  is for visual plasma-volume context only.
- Replacing the existing nested Simsopt `SurfaceXYZTensorFourier` flux-surface
  renderer.
- Using generated PNG/GLB/OBJ files as the source of truth for the Rust viewer.

## Current Context

- `crates/app/src/csv_load.rs:6` documents the supported viewer input path:
  drag/drop `.csv` or viewer artifact `.json`, with raw Simsopt JSON handling on
  native builds. There is no direct EQDSK file-kind path.
- `crates/app/src/csv_load.rs:1451` classifies non-JSON text as CSV unless it is an
  umbilic frame table, so dropping `.eqdsk` directly would take the wrong path.
- `crates/core/src/render_artifact.rs:24` defines `BoozerRenderArtifact` with
  `flux_surfaces: Vec<FluxSurfaceMesh>`.
- `crates/core/src/render_artifact.rs:347` accepts surface-only artifacts:
  `coils` may be empty when `flux_surfaces` is non-empty.
- `crates/core/src/render_artifact.rs:368` restricts `source.contract_family` to
  Simsopt/Boozer-era values. EQDSK provenance therefore needs a schema/validator
  extension; do not mislabel the EQDSK source as `simsopt_surrogate_vacuum`.
- `docs/boozer_render_artifact_schema.md` is the current viewer artifact wire
  schema. It already documents implemented `flux_surfaces` support; this plan's
  schema work is only the EQDSK provenance extension.
- `crates/core/src/render_artifact.rs:173` defines `FluxSurfaceMesh` as
  `id`, optional `volume_label`, `positions`, and `indices`.
- `crates/app/src/csv_load.rs:1047` already spawns artifact `flux_surfaces` as
  Bevy `Mesh3d` entities with `FluxSurfaceTag`.
- `crates/app/src/csv_load.rs:1087` already gives flux surfaces translucent,
  double-sided material with alpha blending.
- `crates/app/src/scene.rs:91` applies the physical Z-up to Bevy Y-up display
  transform at `MachineRoot`; LCFS vertices should remain in physical
  `simsopt_xyz_m` coordinates and should not be pre-rotated.
- Review baseline on 2026-06-24: the CAD worktree is dirty, including unrelated
  `hbt_clearance_viewer` source changes. Any implementation must begin with
  `git status --short` and preserve unrelated changes.

## Rationale

The viewer already has the correct render hook for this: a surface-only viewer
artifact with one `flux_surfaces` entry becomes a transparent Bevy mesh under the
same root as the CAD and coil geometry. This keeps LCFS display data-driven,
compatible with the existing UI controls, and separate from the fixed startup CAD
GLBs.

The alternative of loading a generated GLB is weaker: startup GLBs are hardwired
through `MachineAsset`, their named nodes must map to viewer `Group`s, and they do
not carry EQDSK provenance or flux-surface controls. Direct `.eqdsk` app loading is
also a larger feature because it adds a new external file contract and parser to
the app load path. The smaller production-grade step is an EQDSK-to-viewer-artifact
bridge plus a narrow schema extension for honest provenance. Keep the existing
`artifact_type` value and Rust type names in this phase; renaming the wire/schema
surface would be a broader compatibility change.

## Assumptions

- The HBT EQDSK file contains explicit LCFS boundary points (`R,Z`) rather than
  requiring contour reconstruction from the poloidal-flux grid.
- The artifact coordinate frame remains `simsopt_xyz_m` with
  `x = R cos(phi)`, `y = R sin(phi)`, `z = Z`.
- `volume_label` for this LCFS artifact should be the axisymmetric enclosed volume
  computed from the boundary polygon by Pappus' centroid theorem.
- The first implementation targets one LCFS shell per artifact. Multiple EQDSK
  time slices can be handled later as multiple artifacts or a follow-up multi-shell
  format.

## Implementation Plan

1. Artifact contract and provenance
   - [ ] Add a supported EQDSK source family to the render artifact validator, for
         example `hbt_ep_eqdsk_equilibrium`, without removing the existing
         Simsopt/Boozer values.
   - [ ] Use and document the source fields for LCFS artifacts:
         `source_object_class = "EQDSKLCFS"` and
         `conversion_mode = "flux_surface_only"`.
   - [ ] Update `docs/boozer_render_artifact_schema.md` with the new EQDSK source
         family and an EQDSK LCFS example; do not duplicate the implemented
         `flux_surfaces` schema text elsewhere.
   - [ ] Add API-evolution notes for the schema change: observable behavior delta,
         known callers (`parse_boozer_render_artifact`, app JSON load path,
         session restore, converter/audit scripts), compatibility tests, and
         rollback path.
   - [ ] Generalize the `FluxSurfaceMesh` doc comment
         (`crates/core/src/render_artifact.rs:170`), which currently states the mesh
         is "sampled from a raw Simsopt `SurfaceXYZTensorFourier`". That is false for
         an EQDSK-origin surface and must be corrected when EQDSK boundaries flow
         through the type.
   - [ ] Add a core parser test proving a surface-only EQDSK-origin artifact is
         accepted with empty `coils` and one `flux_surfaces` entry.

2. EQDSK LCFS exporter
   - [ ] Add `tools/eqdsk_lcfs_to_viewer_artifact.py` as the converter entrypoint
         so the workflow matches the existing Python CAD helper tools and avoids a
         new Rust CLI surface in this phase.
   - [ ] Parse the EQDSK grid dimensions and explicit boundary-point count; reject
         files without explicit LCFS boundary points in this phase.
   - [ ] Extract the LCFS boundary as ordered `(R_m, Z_m)` points and close the
         polygon only for mesh construction if the file does not repeat the first
         point.
   - [ ] Revolve the boundary into a wrapped triangle mesh:
         `position(phi_i, boundary_j) = [R_j cos(phi_i), R_j sin(phi_i), Z_j]`.
   - [ ] Use a deterministic toroidal segment count, such as 192, and document it
         in converter metadata so visual resolution is reproducible.
   - [ ] Use only the Python standard library for the EQDSK parser; if a new
         dependency becomes necessary, record the dependency review and update the
         lock/install path before implementation is considered complete.
   - [ ] Compute and write validation metadata: source SHA-256, boundary point
         count, toroidal segment count, triangle count, R/Z extents, geometric
         major radius, minor-radius estimate, Pappus volume, and mesh signed volume.
   - [ ] Populate `flux_surfaces[0].volume_label` with the Pappus volume in cubic
         metres.

3. Viewer load integration
   - [ ] Confirm the generated artifact loads through the existing `.json` path,
         not through a new raw EQDSK path.
   - [ ] Confirm the spawned entity has `FluxSurfaceTag`, `LoadedDesignEntityTag`,
         `Visibility::Inherited`, and `ChildOf(MachineRoot)`.
   - [ ] Confirm design visibility and per-surface opacity controls work through
         `LoadedJsonDesigns::toggle_flux_surface_visible` and
         `set_flux_surface_opacity`.
   - [ ] Keep LCFS out of `MachineMeshes` and swept-solid contact targets; it is
         visual context, not hardware.
   - [ ] Make the LCFS visually distinguishable from Simsopt vacuum flux surfaces.
         Every flux surface currently spawns with the single shared material
         `flux_surface_material(0.34)` (`crates/app/src/csv_load.rs:1087`) — a fixed
         mint-green at alpha 0.34 — and `FluxSurfaceMesh`
         (`crates/core/src/render_artifact.rs:173`) carries no color or role field,
         so an EQDSK LCFS and a Simsopt nested-surface design loaded together render
         identically and the plasma boundary cannot be told from a vacuum surface by
         eye. Either parameterize the material with a per-surface color driven by
         source family or a new `FluxSurfaceMesh` role field, or record an explicit
         decision to defer differentiation. Do not assume the existing
         single-material path satisfies the visual plasma-volume-reasoning goal.

4. Documentation and operator workflow
   - [ ] Document the operator workflow:
         `EQDSK -> viewer artifact JSON -> Load design in hbt_clearance_viewer`.
   - [ ] Include the exact HBT file used for validation:
         `/Users/suhjungdae/Downloads/HBT_105995_06 (1).eqdsk`.
   - [ ] When the zip is used as the source handoff, verify
         `/Users/suhjungdae/Downloads/HBT_105995_5.0ms (1).zip` contains a matching
         `HBT_105995_06.eqdsk` member before trusting the standalone file.
   - [ ] Document that `R0/a` decisions should compare banana coils/CWS against
         this rendered LCFS and CAD hardware, but the render itself is not a
         contact oracle.
   - [ ] Note that direct `.eqdsk` drag/drop is intentionally deferred.

## Validation Plan

- [ ] Run core artifact validation tests:
      `cargo test -p hbt-clearance-core --test render_artifact`.
- [ ] Add and run converter tests against a tiny synthetic EQDSK fixture with a
      known circular LCFS and known analytic torus volume
      `V = 2*pi*pi*R0*a*a`.
- [ ] Run the exporter on
      `/Users/suhjungdae/Downloads/HBT_105995_06 (1).eqdsk` and verify the output
      JSON parses with `parse_boozer_render_artifact`.
- [ ] If using the zip handoff, compute SHA-256 for the standalone EQDSK and the
      zip member and require equality before treating them as the same equilibrium.
- [ ] Verify mesh topology: non-empty positions, index count divisible by 3, all
      indices in range, finite coordinates, consistent signed volume, and mesh
      volume within 0.5 percent of Pappus volume.
- [ ] Verify the dimensional check for Pappus volume: polygon area is `[m^2]`,
      centroid radius is `[m]`, and `2*pi*R_centroid*area` is `[m^3]`.
- [ ] Run app-side load/spawn tests for a surface-only artifact:
      `cargo test -p hbt-clearance-app flux_surface`.
- [ ] Manual viewer check: load the EQDSK-derived artifact, confirm a translucent
      toroidal LCFS appears inside the HBT hardware and responds to surface
      visibility/opacity controls.
- [ ] Manual frame check: compare one R-Z cut visually against the EQDSK boundary;
      the app should show the shell upright because `MachineRoot` owns the Z-up to
      Y-up display transform.

## Risks and Mitigations

- Risk: EQDSK provenance gets mislabeled as Simsopt/Boozer provenance.
  Mitigation: add an explicit EQDSK source family and a parser test that rejects
  unsupported families but accepts the new one.

- Risk: The LCFS is double-rotated or frame-shifted.
  Mitigation: keep converter output in physical `simsopt_xyz_m` coordinates and
  validate against `MachineRoot` rotation behavior rather than pre-rotating data.

- Risk: The EQDSK parser silently reads the wrong numeric block.
  Mitigation: test with a synthetic fixture, assert the expected boundary count,
  and reject missing or inconsistent boundary blocks loudly.

- Risk: The rendered LCFS is treated as a hardware clearance oracle.
  Mitigation: document and preserve the separation: LCFS is visual plasma context;
  hardware contact remains in the swept-solid CAD oracle.

- Risk: The LCFS renders in the same shared material as Simsopt vacuum flux
  surfaces and cannot be visually distinguished when both are loaded, so the
  provenance is honest in the HUD but the render is not.
  Mitigation: drive flux-surface color from source family or a `FluxSurfaceMesh`
  role field, or explicitly scope differentiation out of this phase; do not rely on
  the existing single-material spawn path to encode the plasma/vacuum distinction.

- Risk: The mesh is too dense for responsive loading.
  Mitigation: start with a fixed 192 toroidal segments and expose resolution only
  as a converter option, not as a viewer runtime knob.

## Completion Criteria

- [ ] A viewer artifact JSON generated from the HBT EQDSK loads in the Rust app and
      renders one translucent LCFS shell.
- [ ] The artifact carries honest EQDSK provenance and passes Rust artifact
      validation without using Simsopt/Boozer contract labels.
- [ ] Tests cover artifact validation, EQDSK boundary extraction, mesh construction,
      and app-side flux-surface spawning.
- [ ] Documentation tells an operator exactly how to regenerate and load the LCFS
      artifact.
- [ ] No fixed startup GLB or CAD asset path is required to see the plasma surface.

## Open Questions

- Should direct `.eqdsk` drag/drop be promoted into scope after the JSON artifact
  route is validated?
- Should the LCFS artifact store the limiter boundary from EQDSK as a second,
  differently colored reference surface, or keep this plan plasma-only?
- What volume tolerance should be required before using the rendered LCFS in
  R0/a recommendation discussions?
- Should the historical `hbt_clearance_boozer_render_artifact` wire name be renamed
  in a future schema version, or kept indefinitely for compatibility?
