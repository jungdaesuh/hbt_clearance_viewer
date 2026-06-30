# STEP CAD Display Verification — HBT Clearance Viewer

**Question answered:** *Are all CAD STEP files properly displayed in the Rust program — dimensions, thickness, width, length, curvatures, etc.?*

**Date:** 2026-06-13
**Scope:** all STEP files feeding the three viewer GLBs (`hbt_assembly.glb`, `bananas_from_step.glb`, `bananas_generated.glb`), the STEP→GLB→Bevy unit/coordinate pipeline, and the in-app display gate.
**Discipline:** fail-closed. A single FAIL or an unrefuted refutation downgrades the overall verdict. A matching bounding box is **not** proof of correct shape — that limitation is stated honestly throughout.

## 0a. Update (2026-06-30) — umbilic model replaced by approved as-built STL

The fixed viewer `umbilic` model is no longer built from
`step_umbilic_circle_2026_05_20_v4.stp`. It is built from
`assets/source_models/umbilic_sweep.stl`, copied from the supplied
`/Users/suhjungdae/Downloads/umbilic_sweep.stl` and pinned by SHA-256
`5341915571d06a0d146f38cd12834f7669f940de09472367e8af82dd40f36186`.

`tools/build_hbt_assembly.py` now verifies that STL's hash, watertightness, span
`1878.3235 x 1860.5296 x 325.6928 mm`, and center
`157.3832 x 0.0021 x 0.0 mm`, scales it mm->m, and writes it under the existing
GLB node name `umbilic`. The node remains render-only and excluded from
`STATIC_HARDWARE`; this changes the displayed context model, not the swept-solid
hardware-contact target set.

The historical June 13 "all STEP files are displayed" statements below should be
read with this update: the old umbilic STEP is intentionally superseded for display,
while the remaining 18 displayed STEP sources and one approved STL source remain
covered by the source-to-GLB comparison tooling.

---

## 0. Resolution (2026-06-13) — Fusion-free reproducible rebuild

The WARN flags below were **fixed at the root cause**: the opaque, out-of-repo Autodesk
Fusion conversion that built `hbt_assembly.glb` (and silently dropped solids) was replaced
by an in-repo, deterministic **build123d/OpenCASCADE** rebuild. New tooling:

- `tools/build_hbt_assembly.py` — tessellates all **16 STEP-sourced** machine nodes (full solid
  coverage, mm→m, fail-closed: imported solid-count == STEP **and** span == full STEP bbox),
  inserts the approved **1 STL-sourced** render-only `umbilic` model, and carries over the
  **10** non-STEP context nodes byte-for-byte.
- `tools/build_bananas_from_step.py` — rebuilds the as-drawn `bananas_from_step.glb` from
  STEP, preserving the `banana_coil_N`↔solid identity (centroid-matched, 0.00 mm shift).
- Persistent guard `crates/core/tests/interference.rs::assembly_nodes_cover_full_step_extent`
  fails if any node under-covers its STEP source (the dropped-solid regression class).

**Post-rebuild results** (re-measured): every STEP-sourced node now matches its STEP bbox to
**≤0.06%** (was: `sensors_TA` 1.06%, `sample_HFS_angled` 1.47%, `remc_mid_chamber` 1.87%) and
chord error collapses (`vessel_large_ports` **8.40 → 0.18 mm**, `shells` **6.40 → 0.36 mm**).
`sensors_TA` now reaches the full ±751/±744 mm (all 40 solids, mounting tabs present).
The GLB is **6.4 MB (was 9.7 MB)** and contains **no Fusion dependency**. As of
2026-06-30 it intentionally includes one pinned STL dependency for the render-only
umbilic model. All tests
green (`cargo test`); smoke logs `27 assembly + 10 CAD + 10 generated nodes`.

**One reviewed side-effect:** the parry under-report characterization test
(`reliable_engine_…`) was updated — the accurate build123d vessel surface removed the Fusion
port-lip chord error that *caused* parry's composite query to drop shallow crossings, so on the
golden set the composite query now matches the per-triangle engine. The durable
no-under-report invariant and "flags every golden vessel binder" are retained; the engine is
kept as defense-in-depth.

The sections below are the original 2026-06-12 audit (point-in-time), preserved for history.

---

## 1. Headline verdict

### Historical 2026-06-12 Verdict: **WARN** (superseded by §0 and §0a)

This section is the original point-in-time audit verdict. Current source coverage is the
2026-06-30 contract in §0a: 18 active displayed STEP sources plus the approved
`assets/source_models/umbilic_sweep.stl` source for `umbilic`. The old umbilic STEP is
intentionally superseded for display.

Historically, every one of the **19 STEP files** (18 in `STEP_files_exported_from_VW`
and 1 in `STEP_files_generated_from_simsopt`) was reported as displayed in the viewer
(the display gate was verified in source, not assumed), at the **correct 1:1 metre
scale** (mm→m = 0.001 applied exactly once), with the **correct handedness and
placement** (no mirror flip, no axis swap, rotation-only render transform). Per-axis
bounding-box span error was **below the 2 % gate on all 37 compared nodes**, and
chord/curvature deviation was sub-millimetre on every part that had a fine-surface
ground truth except two large vessel/shell parts whose multi-mm error was an isolated
coarse-facet tail on an otherwise sub-mm body. The historical verdict was **WARN
rather than clean PASS** because two real, independently-reproduced geometry gaps
survived scrutiny: (a) **`sensors_TA`** was displayed without its 30 mounting-tab
solids (52.5 % of part volume; 8 mm/side X and 7 mm/side Y missing), and (b)
**`sample_HFS_angled`** had a genuine ~1.1 mm Fusion export geometry loss on its Y
extent. Neither was a unit, mirror, or coverage defect; both were sub-2 % on the span
gate but mattered for sub-cm clearance near those parts.

---

## 2. Method

### 2.1 The STEP → GLB → Bevy pipeline

```
Vectorworks / Fusion / build123d  →  *.stp (mm, CAD authoring units)
        │  (exporter applies mm→m = ×0.001, or cm→m = ×0.01 for Fusion API path)
        ▼
*.glb  (glTF 2.0; vertex POSITION in METRES per glTF §3.4)
        │  Bevy 0.18 GltfLoader: NO implicit unit scale (1 glTF unit = 1 Bevy unit)
        ▼
Bevy world space (metres)  →  rendered + used for parry3d contact/clearance
        │  scene.rs root_transform = Quat::from_rotation_x(-π/2)  (Z-up→Y-up, rotation only)
```

Three GLBs are loaded (`scene.rs:101-103`): `hbt_assembly.glb` (staged by `build.rs`, identical sha256 to the CAD source), `bananas_from_step.glb`, `bananas_generated.glb`.

### 2.2 The mm→m = 1000 convention, grounded in official docs

- **glTF 2.0 spec §3.4** (Khronos, verified verbatim): *"The unit for all linear distances is the meter."* glTF carries **no embedded unit field**, so a viewer that treats GLB geometry as physical metres is correct **only if the STEP→GLB exporter wrote metres**. This is the single highest-risk pipeline item and cannot be detected from the GLB alone — it must be validated against the STEP ground truth (a known-size feature must measure ×0.001 of its mm value). That is exactly what `comparison.json` does: `STEP-bbox-mm / 1000` vs `GLB-node-bbox-m`.
- **Bevy 0.18 GltfLoader** (docs.rs, verified): applies **no implicit unit scaling**; `GltfLoaderSettings`/`GltfPlugin` expose **no scale/unit field**; the only orientation mechanism (`GltfConvertCoordinates`) is experimental, opt-in, and **rotation-only — it never scales**. Therefore any scale discrepancy must originate **upstream in the exporter**, never in the loader. glTF and Bevy are **both right-handed, +Y-up**, so a correct loader needs **no handedness flip**; the viewer's `root_transform` is a pure −90° X rotation (Z-up physical → Y-up render), consistent with this.
- **build123d 0.10 / OpenCASCADE** (source-verified): `import_step()` honors the STEP header length unit and normalizes to mm with **no scale override**, so build123d coordinates are the **mm ground truth**. `bounding_box()` defaults to `optimal=True` (tight AABB), so the reference spans are not loose/inflated. Planar faces exported as trimmed B-splines report `GeomType.BSPLINE` (expected, not a defect); sheet/shell bodies (the `sample_*` parts) return **0 solids**, so their bbox is measured from faces, not `.solids()[0]`.

Adversarially, every per-axis `GLB_m/STEP_mm` factor was checked to be **1000 ±<0.05 %** — ruling out a 10× (≈100), a missing scale (×1), or an inch error (×25.4) on every axis of every part.

### 2.3 Deterministic tooling

| Artifact | Role |
|---|---|
| `tools/verify_step_display/out/step_inventory.json` | per-file + per-solid bbox (mm), volume, face/edge counts, face geom-type histogram (build123d ground truth) |
| `tools/verify_step_display/out/glb_inventory.json` | per-node **world** AABB (metres), triangle/vertex counts for the 3 GLBs |
| `tools/verify_step_display/out/comparison.json` | deterministic `STEP-bbox/1000` vs `GLB-node-bbox`; **37 rows**; gate `pass_pct=2.0`, `warn_pct=5.0` (**treated as under test**) |
| `tools/verify_step_display/out/curvature.json` | chord-error probe — Method A (coarse-vs-fine build123d, same OCC frame) and Method B (displayed GLB mesh vs fine build123d surface = the real registration test) |
| `tools/verify_step_display/correspondence.json` | SSOT STEP↔node↔group map, unit conventions, coverage notes (the assignment **under test**) |

### 2.4 The display gate (verified in source, not assumed)

`crates/core/src/hardware_targets.rs::HardwareGroup::from_node_name` (lines 138-148) maps a GLB node name to a group: `banana_coil_*` → `CadCoil`, `generated_coil_*` → `GeneratedCoil`, everything else by **exact match** against `exact_node_names()` (lines 105-128). `crates/app/src/scene.rs::spawn_gltf_nodes` (lines 244-257): no-mesh nodes (e.g. the exporter's `world` frame) are **silently skipped**; a mesh node whose name maps to **no group is WARN+skipped (NOT displayed)**; every mapped mesh node **is spawned**. So **"displayed" ⇔ (geometry present in a loaded GLB) AND (node name maps to a group)** — and this was confirmed for all 19 STEP-sourced nodes plus the 10 no-STEP context nodes.

### 2.5 Adversarial audit

Each unit received an audit verdict plus an **independent second opinion** that recomputed every load-bearing number from the raw inventories (not copied), reproduced the bijection, re-checked the unit factor against 10×/×1/×25.4, checked handedness via signed corners + centroids, and probed for hidden rigid rotation. All 11 second opinions **agreed** with the audit; two units (`sensors`, `sample`) are sustained **WARN with `refuted:true`**. One over-reach was caught and recorded honestly (see §6, remc).

---

## 3. Per-STEP-file results

All spans are **W × L × H** = X × Y × Z. STEP span in **mm**, GLB span in **m**. "max %err" = worst per-axis span error vs `STEP-mm/1000` (gate: PASS ≤ 2 %). "chord err" = curvature max deviation (mm) where a fine-surface probe exists.

| STEP file | Disp? | Node (group) | STEP span mm (W×L×H) | GLB span m | max %err | chord err mm | Verdict |
|---|:--:|---|---|---|--:|--:|:--:|
| step_chamber_large_ports.stp | ✅ | vessel_large_ports (Vessel) | 2450.0 × 2234.1 × 635.0 | 2.4462 × 2.2271 × 0.6350 | 0.31 | **8.396**ᴮ | PASS* |
| step_chamber_small_ports.stp | ✅ | vessel_small_ports (Vessel) | 2450.0 × 2529.7 × 589.9 | 2.4495 × 2.5297 × 0.5899 | 0.02 | — | PASS |
| step_shells_inserted.stp | ✅ | shells (Shells) | 2169.4 × 2168.8 × 329.5 | 2.1691 × 2.1687 × 0.3295 | 0.01 | **6.396**ᴮ | PASS* |
| step_PA_sensor_shields_rough.stp | ✅ | sensors_PA (Sensors) | 1650.1 × 1440.0 × 320.6 | 1.6501 × 1.4400 × 0.3206 | 0.00 | — | PASS |
| step_TA_frames_and_sensors.stp | ✅ | sensors_TA (Sensors) | 1501.9 × 1488.1 × 57.2 | 1.4859 × 1.4741 × 0.0572 | 1.06 | 0.116ᴮ | **WARN** |
| step_HFS_SOL_mounts_low_detail.stp | ✅ | mounts_HFS_sol (Solenoid) | 1608.0 × 1596.0 × 344.6 | 1.6080 × 1.5960 × 0.3446 | 0.00 | — | PASS |
| step_LFS_sol_thinner.stp | ✅ | mounts_LFS_sol (Solenoid) | 2108.9 × 2014.3 × 369.1 | 2.1089 × 2.0143 × 0.3691 | 0.00 | — | PASS |
| step_remc_end_flange_mounts.stp | ✅ | remc_end_flange (Remc) | 2355.1 × 2428.7 × 482.6 | 2.3549 × 2.4285 × 0.4823 | 0.05 | — | PASS |
| step_remc_hfs_mid_chamber_mounts.stp | ✅ | remc_mid_chamber (Remc) | 1696.1 × 1617.0 × 391.2 | 1.6644 × 1.6170 × 0.3912 | 1.87 | 0.529ᴮ | PASS† |
| step_remc_hfs_shaft_collars.stp | ✅ | remc_shaft_collars (Remc) | 1708.5 × 1703.2 × 362.2 | 1.7085 × 1.7032 × 0.3622 | 0.00 | — | PASS |
| step_one_HFS_angled_attachment.stp | ✅ | sample_HFS_angled (Sample) | 63.5 × 76.2 × 29.4 | 0.0635 × 0.0751 × 0.0294 | 1.47 | — | **WARN** |
| step_one_HFS_flat_attachment.stp | ✅ | sample_HFS_flat (Sample) | 69.9 × 36.8 × 6.4 | 0.0699 × 0.0368 × 0.0064 | 0.00 | — | PASS |
| step_one_LFS_angled_attachment.stp | ✅ | sample_LFS_angled (Sample) | 63.5 × 94.0 × 29.4 | 0.0635 × 0.0940 × 0.0294 | 0.00 | — | PASS |
| step_spools_limiter_sections.stp | ✅ | limiter_sections (LimiterSections) | 2005.4 × 1492.1 × 609.6 | 2.0054 × 1.4920 × 0.6096 | 0.01 | 0.072ᴬ | PASS |
| step_spools_generic_even_at_quartz.stp | ✅ | quartz_spools_generic (QuartzSpoolsGeneric) | 2393.6 × 2479.5 × 533.4 | 2.3933 × 2.4795 × 0.5334 | 0.02 | 0.194ᴬ | PASS |
| step_thick_quartz_spools.stp | ✅ | quartz_spools_thick (QuartzSpoolsThick) | 2393.6 × 274.1 × 533.4 | 2.3933 × 0.2741 × 0.5334 | 0.02 | 0.194ᴬ | PASS |
| assets/source_models/umbilic_sweep.stl | ✅ | umbilic (Umbilic) | 1878.3 × 1860.5 × 325.7 | 1.8783 × 1.8605 × 0.3257 | 0.00 | —ˢᵗˡ | PASS |
| step_bananas_flat_2026-05-25.stp | ✅ | banana_coil_1..10 (CadCoil) | 10 solids; per-coil (e.g. 716.9 × 285.7 × 355.7) | per-coil | 0.01 | 0.274ᴮ | PASS |
| step_bananas_generated_row02_confON_m12n12.stp | ✅ | generated_coil_1..10 (GeneratedCoil) | 10 solids; per-coil (e.g. 860.3 × 170.9 × 369.1) | per-coil | 0.16 | 0.21ᴬ | PASS |

**Legend:** ᴬ Method A (coarse-vs-fine build123d, same OCC frame — a faceting bound, no rotation possible). ᴮ Method B (displayed GLB mesh vs fine build123d surface — the real registration test). ˢᵗˡ umbilic mesh came from an externally-tessellated STL, not a direct STEP tessellation; no chord probe.

- **PASS\*** (vessel_large_ports, shells): span error is tiny (0.31 % / 0.01 %) and the part passes the gate, but the Method-B chord tail reaches 8.4 mm / 6.4 mm on isolated coarse facets (port lip / shell edge). Body is sub-mm (vessel mean 1.66/p99 3.96; shells mean 0.11/p99 0.37). Display-acceptable; **caveat for sub-cm clearance** (see §6).
- **PASS†** (remc_mid_chamber): the 1.87 % X span error is a real **bounding-box artifact** — two small B-spline end-cap solids (idx 5/15) lose ~15.8 mm/side of rounded tip in tessellation. Under the gate, but the audit's "Method B 0.53 mm proves no loss" claim is logically unsound (one-directional probe is blind to a missing apex). The 16 mm under-representation of a decorative mount tip does not flip a per-axis 2 % gate (see §6).

**Gate summary:** 37/37 compared nodes are **under the 2 % PASS gate**; none exceed the 5 % warn threshold. The WARN verdicts on `sensors_TA` and `sample_HFS_angled` come from **shape/coverage evidence beyond the span gate**, not from the gate itself — which is precisely why "matching bbox ≠ correct shape."

---

## 4. Coverage

### 4.1 All STEP files are displayed

- **18 active displayed STEP files** (17 originally displayed machine/banana STEP sources minus the superseded umbilic STEP, plus 1 generated simsopt STEP) and **1 approved STL source** map to displayed GLB nodes. `step_umbilic_circle_2026_05_20_v4.stp` is intentionally superseded by `assets/source_models/umbilic_sweep.stl`.
- Every active source appears in `comparison.json` (37 rows: 16 single-node STEP files + 1 STL source + 2 files of 10 banana solids each), all with verdict PASS when regenerated.

### 4.2 The 10 displayed nodes that have NO STEP source

These render correctly but originate from the **original HTML/trimesh MANIFEST port** (tray frame + legacy banana frame context geometry), not from any STEP file in the VW folder — so they have no STEP ground truth to dimension-check against. This is a **coverage note, not a failure**:

- `frame_piece_bend`, `frame_piece_body1..6`, `frame_piece_end` → group **FramePieces**
- `banana_frame_channel`, `banana_collars` → group **Banana**

These 10 match set-for-set between `comparison.json::no_step_source_displayed_nodes` and `correspondence.json`. `frame_pieces_watertight = false` (expected for open tessellated context geometry). Because they have **no fine-surface ground truth**, a hypothetical mirror/rotation/feature-loss defect on these specific meshes is **genuinely undetectable here** — honestly flagged.

### 4.3 Documentation defect (cosmetic, does not affect the verdict)

`correspondence.json` originally reported `step_files_total = 20` and `step_files_displayed = 20`. The historical actual count was 19 (18 VW + 1 generated). As of 2026-06-30, `step_files_total` remains 19, `step_files_displayed` is 18, and one approved mesh source is displayed because the umbilic STEP was intentionally superseded.

---

## 5. Limitations & honest caveats

1. **A matching bounding box is NOT proof of correct shape.** This is the central caveat. `sensors_TA` is the proof case: its GLB bbox span passes (1.06 %), yet **30 of 40 solids (52.5 % of volume) are missing** — the mounting tabs sit *Z-inside* the main plates, so a span check contributes 0 % on Z and **cannot see them**. The span gate alone would have wrongly PASSed it; only solid-level volume and per-axis-extent analysis caught it.
2. **Fusion-vs-build123d tessellation.** The `comparison.json` GLB extents come from Fusion/trimesh exports; the chord ground truth comes from build123d/OpenCASCADE fine tessellation. These are different tessellators, so multi-mm chord tails (vessel 8.4 mm, shells 6.4 mm) are **coarse-facet artifacts of the older Fusion cm→m export**, not body-wide offsets — confirmed by sub-mm means and Z-only-clean centroid shifts (no rotation).
3. **STL provenance for umbilic.** As of 2026-06-30 `umbilic` is intentionally sourced from the approved `assets/source_models/umbilic_sweep.stl`, not from the prior STEP. The builder pins SHA-256, watertightness, span, and center, but the audit still has **no curvature.json key** for this STL. Umbilic is **render-only** (absent from `STATIC_HARDWARE`), so this does not affect any contact verdict, but its STL surface fidelity remains bounded only by the supplied mesh.
4. **As-drawn vs generated banana ~93 mm difference is INTENTIONAL.** `bananas_from_step.glb` (CadCoil, as-drawn) and `bananas_generated.glb` (GeneratedCoil, from simsopt SSOT) are **two different design overlays**. The documented ~93 mm deviation is the **CAD-vs-simsopt registration difference**, not a display defect — and it appears in **no** STEP↔GLB metric here (each file matches its own STEP source to ≤0.16 %). The stale `frame_contract.json` deviation block reflects this intended overlay gap.
5. **Non-watertight meshes → no volume cross-check.** Several GLB meshes (vessel, solenoid mounts, frame pieces) are non-watertight (`volume_m3 = null`), expected after STEP→GLB tessellation of open shells. Per trimesh's contract, volume is "garbage" unless watertight, so volume was **not** used as a pass criterion for those parts.
6. **parry3d contact under-report (known project caveat).** This audit certifies **display + unit + placement correctness**, NOT the near/clear collision verdicts. parry 0.28 trimesh queries are known to miss real hits on large meshes (vessel `deepest_mm` artifact). Geometric/unit correctness of the GLB is **necessary but not sufficient** for trustworthy clearance verdicts.
7. **bbox + centroid are blind to interior feature-level mirroring / sub-envelope rotation.** A symmetric part (e.g. `mounts_HFS_sol`) could in principle carry an undetectable internal flip; the audit flagged this honestly rather than overclaiming. The rotation probe (per-axis spans match, Z-centroid shift = 0, deviation concentrated in a small tail) rules out a *rigid* rotation but not a hypothetical same-bbox in-plane twist of an interior feature.

---

## 6. Findings & flags for a human's eye

### Flag 1 — `sensors_TA` is missing its 30 mounting-tab solids (WARN, `refuted:true`)
The displayed GLB matches the **10 main plate solids alone** to 0.0003 %, but the **30 mounting-tab solids (4,800 mm³ each)** are absent from the mesh: 52.5 % of part volume, protruding 8.0 mm/side in X and 7.0 mm/side in Y — exactly the 16 mm / 14 mm span gap (the source of the 1.06 % "pass"). The tabs sit Z-inside the plates, so the span gate is blind to them, and `curvature.json` validates only main-plate fidelity against a reference that *also* excludes the tabs. **Clearance near the TA-sensor mounting tabs is unconservative — the viewer shows the part smaller than it is there.**

> **Independent confirmation (post-synthesis, by the orchestrator):** the displayed `sensors_TA` AABB equals the **plates-only** envelope to **0.0 mm on every axis** (±743.0 / ±737.0 / [−45.8, 11.4] mm), whereas the full 40-solid CAD reaches ±751.0 / ±744.1 mm. Since the outermost tabs lie *outside* the plate X/Y footprint, those tabs are **definitively not represented**; combined with the 52.5 %-of-volume tab set and the named-after "frames_and_sensors", the displayed node is the **frame plates only**. This is reproduced, not merely inferred from the span error.
- **Next step:** re-export `step_TA_frames_and_sensors.stp` so all 40 solids tessellate into the GLB node, or split the tabs into their own node; re-run the inventory/compare to confirm full-volume recovery.

### Flag 2 — `sample_HFS_angled` has a real ~1.1 mm Fusion export geometry loss (WARN, `refuted:true`)
Independent re-tessellation of `step_one_HFS_angled_attachment.stp` via build123d at six linear tolerances (2.0→0.01 mm) **always recovers the full Y extent 76.176 mm**; the GLB is short by 1.118 mm (1.47 %). So this is **not** a chord/curvature artifact — it is a genuine **Fusion STEP→GLB export loss** on a degenerate open sheet body (0 solids, empty face histogram) that the size-tolerant PASS does not diagnose.
- **Next step:** re-export this one sheet body through the build123d path (which preserves the extent) rather than the Fusion path, or accept the 1.1 mm loss as documented for this small attachment.

### Flag 3 — `vessel_large_ports` 8.4 mm chord error (PASS for display, CAVEAT for clearance)
Worst chord tail in the whole assembly: max 8.4 mm (mean 1.66, p99 3.96) on a coarse port-lip facet of the older Fusion cm→m export (70k tris over a large multi-port chamber). At 0.34 % of the 2.45 m span this is **invisible for display**, and the rotation check is clean (per-axis spans match <0.31 %, Z-span identical, centroid shift in XY only with Z=0). **But the vessel is a contact target and the viewer reports clearances in mm**, so a ~1.7 mm mean / 8.4 mm worst-case surface error is the same order as a tight near/clear margin and **compounds the known parry3d vessel under-report**.
- **Next step:** **do not trust the vessel for sub-cm clearance verdicts** without a finer re-tessellation (raise the export triangle budget for the port lips and re-probe).

### Flag 4 — `remc_mid_chamber` 1.87 % X bbox artifact (PASS, NOTE)
Two small 8-B-spline rounded end-cap solids (idx 5/15) lose ~15.8 mm/side of rounded tip apex in tessellation (GLB X-reach 832.21 mm vs STEP 848.05 mm). It is **under the 2 % gate** and is **not** a unit/mirror/coverage error (bbox-symmetric, centroids at origin). **Honesty note:** the audit's claim that the 0.53 mm Method-B chord error "categorically rules out" a 15.8 mm loss is **logically unsound** — a one-directional nearest-distance probe *from* a truncated mesh is blind to a missing apex. Whether the residual is benign chord flattening or a real localized tip truncation, **it does not flip a per-axis 2 % gate**; worth a NOTE for a clearance viewer.
- **Next step:** if the REMC mid-chamber tips are clearance-relevant, re-tessellate the two end-cap solids at finer tolerance; otherwise document as a known 16 mm tip under-representation.

### Flag 5 — `correspondence.json` count off-by-one (cosmetic) — **FIXED**
`step_files_total = 20` and `step_files_displayed = 20` were both off-by-one; the historical true count was **19** (18 in `STEP_files_exported_from_VW` + 1 in `STEP_files_generated_from_simsopt`). After the 2026-06-30 umbilic replacement, `correspondence.json` reports `step_files_total = 19`, `step_files_displayed = 18`, `mesh_sources_displayed = 1`, and lists the umbilic STEP under `step_files_intentionally_superseded`.

---

### Historical bottom line
This is the original point-in-time bottom line, superseded for current source coverage
by §0a. The current active display sources are 18 STEP files plus the approved
`assets/source_models/umbilic_sweep.stl` umbilic mesh.

Historically, the Rust viewer **displayed all 19 STEP files at correct metre scale,
handedness, and placement**, with bbox span error under 2 % everywhere and sub-mm
curvature on every part that had a ground truth except two large coarse-facet
vessel/shell tails. The pipeline's unit/coordinate handling was **spec-correct**
(glTF metres, Bevy no-scale loader, rotation-only render transform). The two
substantive flags (`sensors_TA` missing 52.5 % of solids; `sample_HFS_angled` 1.1 mm
export loss) were **localized fidelity gaps**, not pipeline failures — but they were
real, they survived adversarial scrutiny, and the `sensors_TA` and `vessel` cases
meant **clearance verdicts near those parts should not be trusted at sub-cm
precision** until re-tessellated.
