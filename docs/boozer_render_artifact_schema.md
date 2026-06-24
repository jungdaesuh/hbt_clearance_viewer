# Boozer Render Artifact Schema

The clearance viewer loads CSV files and viewer render artifacts. The historical
wire name remains `hbt_clearance_boozer_render_artifact`, but schema version 1 can
carry coil centerlines, generated display meshes, and flux-surface meshes.

The app can also load raw Simsopt `SIMSON` / `BoozerSurface` / surface JSON. It
first tries the stable viewer artifact parser; when the input is raw Simsopt JSON
it decodes supported sources **in-process** into the same viewer-owned artifact
shape, which needs no filesystem and therefore works on both native and web
builds. The same-directory `<raw-stem>.viewer.json` converter sidecar is the
fallback, not the preferred path: it is consulted (and self-healed through the
converter when missing) only on native builds, for curve classes the in-process
decoder cannot handle.

## Artifact Contract

Top-level required fields:

- `artifact_type`: `hbt_clearance_boozer_render_artifact`
- `schema_version`: `1`
- `units`: `m`
- `coordinate_frame`: `simsopt_xyz_m`
- `source`: converter provenance and lineage verdicts
- `coils`: ordered centerline coils, each with `id`, optional `current_A`, and `points`
- `generated_meshes`: optional precomputed display meshes with `positions` and
  non-empty triangle `indices` for each included mesh
- `flux_surfaces`: optional precomputed flux-surface meshes with `id`, optional
  `volume_label`, `positions`, and non-empty triangle `indices`

At least one of `coils` or `flux_surfaces` must be non-empty. A surface-only
artifact is valid when `coils` is empty and `flux_surfaces` contains at least one
valid mesh.

Supported `source.contract_family` values:

- `simsopt_surrogate_vacuum`
- `simsopt_surrogate_finite_i`
- `baseline_original_vacuum`

Supported `source.conversion_mode` values:

- `centerline_only`
- `generated_solid`
- `centerline_with_flux_surfaces`
- `flux_surface_only`

The Rust parser rejects unsupported units/frames, duplicate coil ids, non-finite
coordinates, artifacts with neither coils nor flux surfaces, invalid generated
meshes, and invalid flux-surface meshes. A rejected load leaves the active scene
unchanged and reports the error in the viewer banner.

## Converter

The converter lives outside the Rust program:

```sh
cd /Users/suhjungdae/code/columbia/simsopt-surrogate
PYTHONNOUSERSITE=1 .conda-env/bin/python \
  examples/single_stage_optimization/banana_opt/viewer_export.py \
  --input /path/to/surf_opt_boozer_surface.json \
  --output /path/to/viewer_artifact.json \
  --contract-family auto \
  --conversion-mode generated_solid \
  --overwrite
```

Use `--contract-family baseline_original_vacuum` for plain upstream baseline
Boozer JSON, `--contract-family simsopt_surrogate_vacuum` for strict surrogate
vacuum JSON, and `--contract-family simsopt_surrogate_finite_i` for finite-I
surrogate JSON. `auto` classifies baseline paths containing `baseline-original`,
finite-I JSON with nonzero Boozer `I`, and strict surrogate vacuum JSON.

By default the converter renders only banana coils (`--coil-scope banana`), which
matches the clearance viewer. `--coil-scope all` is available for diagnostics.
Metadata-free inputs are accepted when their coil count maps to a unique or
count-equivalent TF/banana/proxy/VF partition. If no such profile exists, pass
`--finite-current-mode` so the converter can choose without guessing.

## Viewer Loading

Native viewer:

- Drag-drop a `.csv` or viewer artifact `.json` onto the window.
- Drag-drop a raw Simsopt `surf_*_boozer_surface.json`; supported sources decode
  in-process, and the `<raw-stem>.viewer.json` sidecar is used only as a fallback
  (self-healed via the converter) for curve classes the decoder cannot handle.
- Use the `Load design` button or `L` shortcut for the same file types.

Web viewer:

- Use `Load design` / `L`; browser drag-drop bytes still need explicit web glue.

Successful artifact loads update the HUD provenance block with source name,
contract family, object class, conversion mode, source SHA-256 prefix, lineage
flags, coil count, and mesh triangle count. That mesh count includes both
generated display meshes and flux-surface meshes. The loaded-design list row also
shows the flux-surface count when a design carries surfaces. A raw Simsopt JSON
without an in-process decode path or usable sidecar is rejected with a
sidecar/converter message and leaves the current scene unchanged.
