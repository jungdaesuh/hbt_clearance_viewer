# Hardware Contact Audit + Candidate Vessel-Clearance Sweep

**Date:** 2026-06-15 · **Branch:** `feat/hbt-clearance-viewer-port` · **Engine:** `hbt-clearance-core`
(in-house `tri_geom` Möller/Ericson kernel over a parry-0.28 BVH, exact f64).

**Scope.** (0) Verify the viewer's red "× hit" marks are correct — no false positives.
(1) Tabulate the as-built hardware interference for the current/screenshot design.
(2) Sweep the candidate designs to ask whether any clears the vacuum-vessel wall.

**Designs.** Raw SIMSON `BoozerSurface` JSON under
`/Users/suhjungdae/code/columbia/banana_drivers-main/candidates/`. The current/screenshot
design is `KiLnQcN7_reduced_curvature_proxy0d0kA_o4_stage2opt.KiLnQcN7_m12_n12_presolved.boozersurface_cw100d0_volSurface.vers0.json`.
Static hardware = `hbt_assembly.glb` (vessel, sensors, quartz spools generic/thick, limiter,
solenoid mounts), the same groups the GUI harvests.

**Reproduce** (mirrors the GUI's contact path: `decode_boozer_surface_json` → `MachineShapes::machine_report` at the 5 mm near band):

```sh
cargo run --release -p hbt-clearance-core --example raw_boozer_contact_audit -- \
  <raw-boozer.vers0.json> <centerline-out-dir>   # prints one JSON object: per coil, per target
                                                  # {gap_mm, overlapping, severity, regions[deepest_mm]}
```

---

## 0. Audit verdict — the marks are correct (no false hits)

The on-screen result looks alarming — **all 10 coils flag "× hit" on the vacuum vessel** — but
it is faithful, not a bug. Four independent read-only audits (mesh construction, the
triangle-intersection kernel, severity/aggregation, UI rendering) each came back clean:

- `overlapping=true` requires an **exact triangle-triangle intersection**; the AABB/BVH is a
  prune only. Degenerate/sliver/coplanar triangles correctly return *no* intersection. Units are
  consistent (metres in, mm out).
- A per-target overlap maps to **Hit**; a within-5 mm non-overlap maps to **Near** (gap shown);
  ≥5 mm is dropped to Clear. The selection panel labels each row **per (coil, selected target)**,
  not per overall-coil severity — so a `Near` never paints as "hit".
- **Why all 10 vessel hits are real:** every coil's inboard leg is geometrically coincident with
  the inner vessel wall (closest mesh vertex 0.03–0.05 mm, at R ≈ 0.757 m, Z ≈ ±0.043 m). By the
  machine's symmetry all 10 coils do the same thing.
- **Control that rules out a stuck "always-hit" engine:** the golden-champion fixture
  `surf_opt_boozer_surface` (winding R₀ = 0.976 m), run through the *same* engine, reports only
  **2/10** coils overlapping the vessel and a clean **+2.41 mm** clearance on the other 8. A
  broken detector would have stamped "hit" there too; it did not.

Conclusion: trust the red marks. They are reporting a **real design interference**, not a viewer
defect. (Vessel penetration *depth* is intentionally suppressed because the vessel mesh is an open,
non-watertight surface; this affects only the depth number, not the hit flag.)

---

## 1. Hardware Interference Table — KiLnQcN7 reduced_curvature (m12_n12_presolved)

**Design:** KiLnQcN7 reduced_curvature, m12_n12_presolved · **Winding R₀ = 0.903 m** · **Bracket ≈ 46.18 mm wide × 16.26 mm deep** · **TF = −80 kA** · **10/10 coils contact static hardware.**

Cell key: **✕** = hit on open target (vessel, depth N/A) · **✕ d.dd** = hit on closed target, max penetration (mm) · **g.g** = near-miss surface clearance (mm, within 5 mm band) · **·** = clear (>5 mm). Worst = coil's overall severity.

| Coil | Vacuum vessel | Quartz (generic) | Quartz (thick) | Limiter | Sensor arrays | Solenoid mounts | worst |
|------|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| banana_001 | ✕ | ✕ 1.63 | · | · | 3.3 | · | **HIT** |
| banana_002 | ✕ | · | · | ✕ 1.63 | 0.2 | · | **HIT** |
| banana_003 | ✕ | ✕ 1.63 | · | · | 0.1 | 2.2 | **HIT** |
| banana_004 | ✕ | ✕ 1.63 | · | · | 4.5 | · | **HIT** |
| banana_005 | ✕ | ✕ 1.63 | ✕ 4.78 | · | 3.3 | · | **HIT** |
| banana_006 | ✕ | · | · | ✕ 1.63 | 1.6 | 2.2 | **HIT** |
| banana_007 | ✕ | ✕ 1.63 | · | · | 3.3 | 3.1 | **HIT** |
| banana_008 | ✕ | ✕ 1.63 | · | · | 4.5 | · | **HIT** |
| banana_009 | ✕ | ✕ 1.63 | ✕ 4.78 | · | 0.3 | · | **HIT** |
| banana_010 | ✕ | ✕ 1.63 | · | · | 4.5 | 3.1 | **HIT** |
| **summary** | H:10 N:0 | H:8 N:0 · max 1.63 | H:2 N:0 · max 4.78 | H:2 N:0 · max 1.63 | H:0 N:10 | H:0 N:4 | **10 HIT** |

### Physicist readout

Contact is dominated by two mechanisms acting on every coil. (1) **Vessel grazing — all 10 coils:** each inboard leg is geometrically coincident with the inner vacuum-vessel wall (closest channel vertex 0.03–0.05 mm; R ≈ 0.757 m, Z ≈ ±0.043 m); the vessel mesh is an open, non-watertight surface, so penetration depth is intentionally suppressed — this is a true grazing intersection, not a missing measurement. (2) **Quartz-spool penetration:** 8 coils bite into the generic spools at a uniform ≈1.63 mm; the two coils nearest the spool stack (banana_005, banana_009) additionally pierce the **thick** quartz, and the **deepest real penetration is 4.78 mm into the thick quartz spool by banana_005** (matched by banana_009). The limiter sections register the same ≈1.63 mm hit on the two coils that face them (banana_002, banana_006). **Sensor arrays (all 10 coils) and solenoid mounts (4 coils) are only near-misses** — clearances run 0.1–4.5 mm (sensors) and 2.2–3.1 mm (solenoid), so they constrain assembly tolerance but are not yet struck.

### Lay analogy

Every coil sits flush against the inner vacuum-vessel wall like a ring of fingers pressed flat on a tabletop, and where they meet the quartz spools they bite a millimetre or two in — with two of them digging nearly 5 mm deep — while the sensors and solenoid mounts are still a hair's breadth clear.

---

## 2. Candidate Sweep — does any design clear the vacuum-vessel wall?

**Question:** Across the available candidate designs, does any one have its coils CLEAR the
vacuum vessel, and what would it take?

**Short answer: No.** Every decodable candidate puts **all 10/10 coils through the inner
vessel wall**. The init/presolved, m10/m12, and reduced-curvature differences only retune the
Boozer-harmonic / curvature fit of the winding *surface shape* — they do **not** move the
winding surface radially. All four sit at the same winding radius **R₀ = 0.903 m**, so the
inboard coil legs land on the inner wall in every case.

| Design | R₀ (m) | coil-hits/10 | vessel-overlap/10 | Quartz-gen hits | Quartz-thick hits | Limiter hits | Sensors near | Solenoid near | deepest pen (mm) |
|---|---|---|---|---|---|---|---|---|---|
| **A** — base, m12_n12, init | 0.903 | 10 | 10 | 8 | 2 | 2 | 10 | 2 | 4.10 |
| **B** — base, m12_n12, presolved | 0.903 | 10 | 10 | 8 | 2 | 2 | 10 | 4 | 4.80 |
| **C** — reduced-curv, m10_n10, init | 0.903 | 10 | 10 | 8 | 2 | 2 | 10 | 2 | 4.36 |
| **D** — reduced-curv, m12_n12, presolved **(CURRENT/screenshot)** | 0.903 | 10 | 10 | 8 | 2 | 2 | 10 | 4 | 4.78 |
| *Reference* — golden champion `surf_opt_boozer_surface` | **0.976** | 2 | **2** | — | — | — | — | — | — |
| E — finitebuild, m12_n12, init | — | — | — | — | — | — | — | — | undecodable — CurveFilament |
| F — finitebuild, m12_n12, presolved | — | — | — | — | — | — | — | — | undecodable — CurveFilament |
| G — finitebuild, reduced-curv, m10_n10, init | — | — | — | — | — | — | — | — | undecodable — CurveFilament |

Notes:
- "vessel-overlap/10" counts coils whose `vessel` target has `overlapping=true`. For all four
  candidates that is every coil.
- "coil-hits/10" counts coils with any overlapping target; all four are 10/10.
- "Quartz-gen / -thick / Limiter hits" count coils whose respective target is `overlapping=true`.
  "Sensors / Solenoid near" count coils where that target is present but `overlapping=false`
  (a >0 mm clearance flagged as Near, not a hit).
- "deepest pen" = max `regions[].deepest_mm` over all coils/targets in that design (this is the
  Quartz-thick spool penetration in every case — the deepest secondary contact).
- Reference row uses the verified control datapoint; only R₀ and vessel-overlap are quoted.

### Findings

1. **None clears the vessel.** All 4 decodable candidates (A/B/C/D) report 10/10 coils
   overlapping the inner vacuum-vessel wall — verified directly from each design's `vessel`
   targets. The current/screenshot design (D) is no exception.

2. **The interference is intrinsic to this winding surface, not to the fit.** A/B/C/D all share
   **winding R₀ = 0.903 m**. Switching init→presolved, m10→m12 harmonics, or adding
   reduced-curvature changes the Boozer-harmonic / curvature shaping of the surface, but leaves
   the radial placement fixed — so the inboard legs always touch the inner wall. The secondary
   profile is essentially identical across all four (Quartz-generic 8/10, Quartz-thick 2/10,
   Limiter 2/10, all 10 coils Near a sensor array).

3. **Least-bad ranking** (vessel is a wash at 10/10 for all, so ranked on solenoid-near count +
   deepest penetration): **A (best) > C > D > B (worst)**. A is least bad (deepest 4.10 mm, only
   2 solenoid-near); B is worst (deepest 4.80 mm, 4 solenoid-near). D, the current design, is
   third — marginally better than B, worse than A and C.

4. **Recommendation: move the winding surface outboard (larger R₀).** Clearing the inner wall is
   a radial-placement problem, not a fit problem. The control fixture `surf_opt_boozer_surface`
   at **R₀ = 0.976 m**, run through the *same* contact engine, drops vessel overlap to **2/10**
   (the other 8 coils read a clean +2.41 mm clearance). So a winding surface ~7 cm further out is
   what begins to clear the inner wall; no amount of harmonic / curvature retuning at R₀ = 0.903 m
   will.

5. **Tooling gap (3 of 7 designs unevaluated).** The three finitebuild designs (E/F/G) failed to
   decode — the raw-Boozer contact auditor reports `unsupported curve class 'CurveFilament'`.
   These are filamentary finite-build coil representations the BoozerSurface decoder has no
   geometry path for. They are **not** "clear" and **not** "hit" — they are simply unevaluated.
   Adding a CurveFilament path to the contact engine is required to judge the finite-build
   candidates.
