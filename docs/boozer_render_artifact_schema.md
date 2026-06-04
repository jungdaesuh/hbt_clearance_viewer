# Boozer Render Artifact Schema

The clearance viewer loads CSV files and preconverted Boozer render artifacts.
It does not interpret raw Simsopt `SIMSON` / `BoozerSurface` JSON directly. On
native builds, dropping a raw Simsopt JSON will load a same-directory
`<raw-stem>.viewer.json` sidecar if present.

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

Supported `source.contract_family` values:

- `simsopt_surrogate_vacuum`
- `simsopt_surrogate_finite_i`
- `baseline_original_vacuum`

Supported `source.conversion_mode` values:

- `centerline_only`
- `generated_solid`

The Rust parser rejects raw Simsopt JSON, unsupported units/frames, duplicate
coil ids, non-finite coordinates, empty coils, and invalid or empty generated
meshes. A rejected load leaves the active scene unchanged and reports the error
in the viewer banner.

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
- Drag-drop a raw Simsopt `surf_*_boozer_surface.json` when its converted
  `<raw-stem>.viewer.json` sidecar is next to it.
- Use the `Load design` button or `L` shortcut for the same file types.

Web viewer:

- Use `Load design` / `L`; browser drag-drop bytes still need explicit web glue.

Successful artifact loads update the HUD with source name, contract family,
object class, conversion mode, source SHA-256 prefix, lineage flags, coil count,
and generated mesh triangle count. A raw Simsopt JSON without its sidecar is
rejected with a converter-sidecar message and leaves the current scene unchanged.
