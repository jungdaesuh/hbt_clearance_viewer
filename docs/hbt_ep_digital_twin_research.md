# Research: What's needed to make the clearance viewer into an HBT-EP digital twin?

**Status:** Discovery / scoping research (GPD `gpd-discover` style; used `gpd-arxiv` + web). Not a build commitment.
**Date:** 2026-06-15
**Subject:** Growing `CAD/banana_coils/hbt_clearance_viewer` (Rust/Bevy) from a geometric clearance
viewer into a *digital twin* of Columbia's HBT-EP tokamak (and its banana-coil hybrid upgrade).
**Method:** codebase audit (Explore) + literature on the real HBT-EP machine + survey of the
fusion digital-twin / physics-code state of the art. Facts are cited; synthesis is flagged.

---

## TL;DR verdict

**The viewer today is a Tier 0–1 *geometric* twin: an accurate as-built 3D model of HBT-EP with a
true surface-to-surface clearance/interference engine — and zero physics.** It has no magnetic
field, no current (the `current_A`/`tf_ka` fields are stored but never used), no plasma, no
equilibrium, no time axis, and no connection to machine data. The sensor arrays it renders
(`sensors_PA`, `sensors_TA`) are *geometry*, not measurement channels.

**A "digital twin" is defined by the one thing the viewer most lacks: a live, two-way link to the
physical machine** — it ingests real shot data, reconstructs the plasma/field state to match what
the machine actually did, predicts, and (at the top tier) feeds control back. Everything between
"pretty CAD model" and "digital twin" is the physics-and-data stack.

**So "what's needed" decomposes into five layers** that bolt onto the existing core/app split:

1. **Magnetics (field) layer** — Biot–Savart from all coils (TF/VF/OH + control + banana) → vacuum
   `B(x)`, field-line tracing, sensor *response* models. *(New `crates/core` module; pure Rust.)*
2. **Equilibrium layer** — reconstruct the plasma from the magnetic sensors. Axisymmetric
   (EFIT / FreeGSNKE / TokaMaker) for the tokamak; 3D (VMEC/DESC + V3FIT) for the hybrid.
3. **Stability / 3D-response layer** — RWM, external kink, plasma response to 3D fields
   (**VALEN**, **GPEC**/DCON/STRIDE, MARS). *This is HBT-EP's scientific specialty.*
4. **Control / operational layer** — a real-time-capable reduced model + closed-loop feedback
   design (HBT-EP already runs a production GPU MIMO controller).
5. **Data-assimilation / "living" layer** — MDSplus shot data → IMAS/OMAS → reconstruct each shot,
   compare model-vs-measurement, surrogate-accelerate. *This is the layer that earns the word
   "twin."*

Plus three cross-cutting viewer changes: a **time axis** (everything today is a static snapshot),
a **data-ingest path** beyond CSV/JSON file-drops, and an in-app **validation/overlay harness**.

**Biggest leverage (the shortcut):** Columbia *already owns most of the physics codes* — VALEN
(Bialek/Boozer/Mauel/Navratil, written for HBT-EP), GPEC (maintainer N.C. Logan is in the Columbia
fusion group), the simsopt/DESC banana-coil optimizer already in this repo, a production GPU
real-time control system, and an MDSplus shot database. The hard, novel work is not writing new
physics — it's **wiring those codes to live data and to this 3D twin**.

**Recommendation:** don't try to leap to Tier 5. Climb the ladder. The highest-value, lowest-risk
first rung is **Tier 1.5: a magnetics + 3D-field-line layer driven by real coil currents**, because
(a) it's pure Rust in the existing `core` crate, (b) it makes the banana-coil hybrid program
*visual* (flux surfaces, Poincaré, |B| on the wall), and (c) it's the substrate every higher tier
needs. See the phased roadmap (§8) and the scoping fork (§9).

---

## 1. What "digital twin" means for a tokamak (the tier ladder)

A *simulation* is a one-way forward prediction. A *digital twin* is continuously synchronized with
the physical asset: it ingests diagnostics, updates its state to match the real machine, runs
forward/what-if, and (top tier) closes a control loop. The community discussed exactly this at the
APS-DPP *Digital Twins for Fusion* mini-conference (Phys. Plasmas 32, 050601, 2025). A practical
maturity ladder (synthesis from that literature — *not* a single cited standard):

| Tier | Name | Defining capability | Viewer status |
|---|---|---|---|
| 0 | CAD model | static as-built geometry | ✅ have (GLB assembly) |
| 1 | + engineering analysis | clearance, interference, fit checks | ✅ have (parry3d + `tri_geom`) |
| 1.5 | + magnetics | vacuum `B(x)` from real currents, field lines, sensor response | ❌ |
| 2 | interpretive reconstruction | infer plasma state from diagnostics, **offline** (EFIT/V3FIT) | ❌ |
| 3 | real-time virtual sensor | reconstruct at machine cadence; can drive control | ⚠️ HBT-EP has this *on-machine*, not in the twin |
| 4 | predictive twin | forecast a shot / branch what-ifs | ❌ |
| 5 | living twin | bidirectional: prediction ⇄ actuation, validation, anomaly detection | ❌ |

The viewer is a strong **Tier 0–1**. "Digital twin" colloquially means **Tier 2+ with a live data
link** (Tier 5 is the full vision). The fusion exemplars: CFS/NVIDIA/Siemens **SPARC** twin (Omniverse,
2026), Tokamak Energy **SOPHIA** (ST40, 2024), Princeton/NVIDIA **DIII-D** twin (arXiv:2409.03112),
EUROfusion **E-TASC** (ASDEX-U/GENE). Most are CAD+physics visualizers climbing toward live sync —
i.e. the same trajectory proposed here, several using a USD/Omniverse renderer where this project
uses Rust/Bevy.

---

## 2. What the viewer is today (audited)

**Architecture:** two crates, no networking, no time-stepping.
- `crates/core` (~2.1k LoC; `serde`, `glam`, `parry3d`) — pure geometry. Owns the data model and
  every physics/geometry claim, golden-pinned.
- `crates/app` (~7.2k LoC; Bevy 0.18, `bevy_editor_cam`, `rfd`) — render/UI/input only.

**Data model** (`crates/core/src/params.rs`, `coils.rs`, `clearance.rs`, `interference.rs`,
`render_artifact.rs`):
- `CoilSet{ Vec<Coil{ id, points:Vec<[f64;3]> }> }` — coil centerlines in **metres, Z-up**.
- `Params` — purely *geometric* machine constants: `vessel_r0=0.976`, `vessel_a=0.222`,
  `shell_r0=0.92`, `shell_a=0.15`, `winding_r0=0.903`, `winding_a=0.142` (m); bracket/cable sizes
  and clearance contracts (mm); `tf_ka` (Option) and per-coil `current_A` **stored but never used
  in any computation** (`tf_ka` only triggers a >80 kA HUD warning).
- `ClearanceReport` (analytic torus model, mm) and `InterferenceReport` (swept-solid, mm) — both
  geometric. `HardwareGroup` enum (`hardware_targets.rs`) is the SSOT for the 10 contact targets
  (vessel, shells, sensors, solenoid, remc, frame, sample, limiter, 2× quartz spools).

**What it computes / renders:** analytic clearance (torus model), true swept-solid interference via
parry3d BVH + in-house exact-f64 triangle predicates (`tri_geom.rs`), CAD-vs-simsopt deviation, and
a Bevy scene with cutaway, picking, selection inspector, CSV/JSON drag-drop.

**What is categorically absent (confirmed in the audit):** magnetic field, coil current as a
physical quantity, plasma, equilibrium, flux surfaces, **a time axis**, sensor signals (sensors are
collision meshes), networking, file-watching, simulation loop. The `BiotSavart`/`BoozerSurface`
nodes in the SIMSON JSON are walked only to extract *geometry* and a lineage flag — the field and
the Boozer harmonics are never evaluated.

**Coordinate convention:** physics frame is Z-up metres; the only display transform is the
`MachineRoot` `rotation_x(-π/2)` Z-up→Y-up at `scene.rs`. New physics layers compute in Z-up metres
and convert at render via `zup_to_render`.

---

## 3. The real HBT-EP (the referent the twin must match)

So the geometry already in the GLB has physical meaning:

- **Machine:** R₀ ≈ 0.92 m, a ≈ 0.15 m, B_T ≈ 0.33–0.35 T, I_p ≈ 10–30 kA, pulse ≈ 6–10 ms, ohmic,
  T_e ≈ 50–150 eV, n_e ≈ 1–3×10¹⁹ m⁻³, low-β. TF set inherited from CLEO. (Columbia FRC; Li et al.,
  *Nucl. Fusion* 64, 046013, 2024.) **The viewer's `shell_r0=0.92` matches the real device.**
- **Adjustable conducting wall — HBT-EP's signature:** 20 movable segments (10 Al, nickel-plated,
  τ_w ≈ 400 µs; 10 stainless), retractable to vary the wall-plasma gap b/a, for resistive-wall-mode
  and external-kink wall-stabilization physics. Vessel has quartz breaks for fast field
  penetration. → these are the GLB `shells` and `quartz_spools_*` nodes. (Maurer et al., *PPCF* 53,
  074016, 2011.)
- **Magnetic diagnostics:** ~216–336 magnetic sensors; two ~32-sensor **poloidal arrays** + a 4×10
  **feedback/toroidal array**; resolve m=1–3, n=0–3 (target: 3/1 kink, n=1 RWM). Plus soft X-ray
  tomography, ME-EUV/SXR, interferometer. → **GLB `sensors_PA` = poloidal array, `sensors_TA` =
  toroidal array.** (Li et al. 2024; Maurer et al. 2011.)
- **Control:** 120 in-vessel saddle coils (~1.5 G/A at a=15 cm); **production GPU MIMO feedback**
  (Rath et al., *PPCF* 55, 084003, 2013 — GTX 580, ~4 µs cycle / ~16 µs latency, 40 channels,
  adaptive); applies RWM feedback, rotating RMPs, error-field correction.
- **Data:** MDSplus shot database (`sites.apam.columbia.edu/HBT-EP/...`). A shot ≈ 6–10 ms of
  magnetics + coil currents + SXR/EUV + machine waveforms at ≥250 kHz.
- **In-house physics codes:** **VALEN** (3D EM/RWM, Bialek/Boozer/Mauel/Navratil, *Phys. Plasmas* 8,
  2170, 2001 — written around HBT-EP) and **GPEC** (maintainer N.C. Logan, Columbia fusion group).
- **The hybrid upgrade (why "banana coils"):** the non-axisymmetric coil program this repo
  optimizes. Concept lineage: Henneberg & Plunk "banana coils" (arXiv:2406.02353); HBT-EP-based
  dipole-array hybrid (Halpern et al., arXiv:2606.13326, R₀=1.0 m); HBT-EP-based **umbilic** coil
  (Gaur et al., arXiv:2505.04211) — note the GLB `umbilic` node. A twin makes this program's output
  (reachable QA/QH/QI configurations, ι, β) *visible and checkable against hardware*.

> ⚠️ **Correction carried from verification:** the often-quoted "5 µs cycle / 96-in / 64-out / <10 µs
> latency" describes HBT-EP's GPU *feedback control* loop; **P-EFIT** (GPU equilibrium
> reconstruction, 65×65 grid, ~300 µs/iter) is an **EAST**-lineage code. HBT-EP has a production
> real-time *mode-control* loop; live full equilibrium reconstruction on HBT-EP is **not**
> established and would be new work (or a P-EFIT port).

---

## 4. Gap analysis: viewer → twin

| Capability | Today | Needed for a twin |
|---|---|---|
| As-built geometry | ✅ GLB + parry3d | keep |
| Clearance / interference | ✅ swept-solid, mm | keep (engineering twin) |
| Coil current as physics | ⚠️ stored, unused | **drive Biot–Savart** |
| Vacuum magnetic field `B(x)` | ❌ | **Layer 1** (Rust Biot–Savart) |
| Field lines / flux surfaces / Poincaré | ❌ | **Layer 1–2** |
| Sensor *signals* (synthetic diagnostics) | ❌ (geometry only) | **Layer 1**: per-sensor response/Green's fn |
| Plasma equilibrium | ❌ | **Layer 2** (EFIT/FreeGSNKE/VMEC) |
| MHD stability / 3D response | ❌ | **Layer 3** (VALEN/GPEC) |
| Time axis / shot playback | ❌ static snapshot | **cross-cutting** |
| Real machine data ingest | ❌ CSV/JSON drops | **Layer 5** (MDSplus→IMAS/OMAS) |
| Model-vs-measurement validation | ❌ | **Layer 5** + in-app overlay |
| Real-time / control loop | ❌ (HBT-EP has it on-machine) | **Layer 4** |

---

## 5. What's needed, layer by layer

### Layer 1 — Magnetics (the keystone; pure Rust, in `core`)
- New `core` module `field.rs`: Biot–Savart `B(x)=Σ_k I_k b_k(x)` from coil polylines (TF/VF/OH +
  120 saddle + banana). The unit-current basis `b_k` is **precomputed once** → any current program
  is a mat-vec (this linearity is exactly what the existing `nvidia_physical_ai_dipole_discovery.md`
  notes makes million-scale screening possible). Inputs already exist: `Coil.points`, `current_A`,
  `tf_ka`.
- Field-line / Poincaré tracer (RK4); |B| sampled on the winding surface / wall.
- **Synthetic diagnostics:** for each `sensors_PA`/`sensors_TA` element, a response model (mutual
  inductance / Green's function from each coil + a plasma current model) → a *predicted* sensor
  signal. This turns rendered sensors into the bridge to real data.
- Optional GPU: a differentiable Warp/JAX kernel mirrors the Rust path (lets you take
  ∂clearance/∂placement and ∂B/∂I) — but not required for Tier 1.5.

### Layer 2 — Equilibrium (mostly Python sidecar, results into the artifact)
- Axisymmetric tokamak: **FreeGSNKE** (pip, LGPL, free-boundary GS, evolutive) or **TokaMaker**
  (free-boundary GS, FEM) for scenario design; **EFIT**/P-EFIT-style reconstruction from the
  magnetic arrays for interpretation.
- 3D hybrid: **DESC** (JAX/GPU; already adjacent to this repo's simsopt work) or **VMEC++** for
  forward equilibria; **V3FIT** for 3D reconstruction from the 336-sensor array.
- Output flux surfaces / Poincaré / |B| meshes via the **existing render-artifact path** (§6).

### Layer 3 — Stability / 3D response (in-house codes; the HBT-EP science)
- **VALEN** — conducting-wall eddy currents + RWM stabilization for the segmented wall; the natural
  model of the `shells`. **GPEC**/DCON/STRIDE — kink/RWM growth rates and 3D plasma response
  (STRIDE is ~100 ms real-time-capable on DIII-D). Logan @ Columbia = direct access.
- Twin role: overlay growth rate / perturbed-field / wall-eddy-current patterns on the 3D scene; tie
  to the wall-segment positions the viewer already models.

### Layer 4 — Control / operational
- Reduced state-space (plasma+wall+sensors+coils) for closed-loop feedback design; HBT-EP's GPU MIMO
  controller is the deployment target. Likely a later rung; needs Layers 1–3.

### Layer 5 — Data assimilation / "living" twin (earns the word "twin")
- **MDSplus → IMAS/OMAS** ingest (Python). Per-shot: replay measured currents through Layer 1,
  reconstruct via Layer 2, compare synthetic vs measured sensor signals, score the match.
- ML surrogates (EFIT-AI / EFITNN-style, or TCV's <100 µs PINN reconstruction surrogate,
  arXiv:2606.09487) for between-shot and real-time use, trained on the HBT-EP shot database.

### Cross-cutting viewer changes
- **Time axis:** a `Shot`/`TimeSeries` resource + a scrubber; recolor/animate field & sensor
  overlays per frame. Today everything is one static snapshot.
- **Data-ingest path:** beyond file-drop — a local sidecar/service or MDSplus client (native), with
  the artifact schema as the contract.
- **Validation harness:** in-app model-vs-measurement panel (the existing CAD-deviation HUD is the
  template).

---

## 6. How it maps onto the existing codebase (extension points)

The architecture is unusually twin-ready:

- **Render-artifact JSON (`render_artifact.rs`) is the physics entry point.** It already carries
  `tf_current_ka`, per-coil `current_A`, `generated_meshes`, and `validation` metrics. **Add fields**
  (`flux_surfaces`, `field_lines`, `sensor_signals`, `equilibrium_meta`) and the whole app pipeline
  (`csv_load` → `LoadedJsonDesigns` → scene) carries them through. Python physics codes write this
  JSON; Rust stays the renderer/validator. This is the cleanest seam: **physics in Python sidecars,
  twin in Rust, contract = the artifact schema.**
- **Core/app split:** new physics that *must* be Rust (Biot–Savart, field-line tracing, synthetic
  sensor response) → new `pub mod` in `core`, golden-pinned like everything else. Heavy/established
  physics (EFIT, VALEN, GPEC, DESC) stays in its native language as a sidecar.
- **ECS resource/system pattern:** follow `Clearance`/`Interference`/`CadDeviation` — a
  `MagneticField`/`Equilibrium`/`ShotState` resource, computed on an `AsyncComputeTaskPool`, read by
  `ui::update_hud`. New overlays = new `GroupTag` layers (field lines, flux surfaces) alongside the
  existing coil/hardware groups.
- **Boozer decode (`boozer_decode.rs`)** already evaluates `SurfaceRZFourier` → reuse to render flux
  surfaces; the ignored Boozer harmonics (`bmnc`, `Bmod`) are the |B| data a field layer wants.
- **HardwareGroup enum** — add the TF/VF/OH coils and feedback-coil banks as first-class current
  sources (today only the banana coils carry current; the machine coils aren't modeled electrically).

---

## 7. In-house leverage — why this is more tractable than it looks

| Need | Off-the-shelf | **Columbia already has** |
|---|---|---|
| RWM / wall stabilization | MARS-F/K | **VALEN** (written for HBT-EP) |
| 3D plasma response | — | **GPEC** (Logan, Columbia group) |
| Real-time control | build it | **production GPU MIMO controller** |
| 3D hybrid equilibrium/opt | DESC/VMEC++ | **simsopt/DESC pipeline in this repo** |
| Shot data | — | **MDSplus database** |
| As-built 3D + clearance | build it | **this viewer** |
| Synthetic-diagnostic geometry | model it | **sensor arrays already in the GLB** |

The novel work is integration and the data loop, not green-field physics.

---

## 8. Phased roadmap (GPD-style; each phase ships a usable rung)

- **P1 — Magnetics in core (Tier 1.5).** `field.rs`: Biot–Savart unit-current basis + superposition;
  field-line/Poincaré tracer; |B| on winding surface. Golden-pin against an independent
  Biot–Savart (simsopt). Drive it from `current_A`/`tf_ka` already in the data model. *Pure Rust,
  no new heavy deps.*
- **P2 — Field overlays + machine coils.** Render field lines / flux-surface meshes as new
  `GroupTag` layers; add TF/VF/OH + saddle-coil current sources to `HardwareGroup`/`Params`. Extend
  the render-artifact schema with `field_lines`/`flux_surfaces`.
- **P3 — Synthetic diagnostics.** Per-sensor response model → predicted `sensors_PA`/`sensors_TA`
  signals; HUD panel. (No real data yet — this is the bridge.)
- **P4 — Time axis + shot playback.** `Shot`/`TimeSeries` resource + scrubber; animate currents →
  field → sensor overlays. Load a synthetic or exported shot from JSON first.
- **P5 — Equilibrium sidecar (Tier 2).** Wire FreeGSNKE/TokaMaker (axisym) and/or DESC/VMEC (3D) as
  Python sidecars that emit the artifact; render reconstructed flux surfaces.
- **P6 — Real data link (Tier 2→3).** MDSplus → IMAS/OMAS ingest; replay a real shot's measured
  currents; compare synthetic vs measured signals (validation harness). **This is the rung that
  makes it a "twin."**
- **P7 — Stability overlay (Tier 3).** VALEN / GPEC results (growth rates, perturbed field, wall
  eddy currents) overlaid on the wall segments.
- **P8 — Surrogates / predictive (Tier 4) and control-loop coupling (Tier 5).** ML reconstruction
  surrogate trained on the shot DB; reduced model toward the GPU controller.

P1–P4 are in-repo Rust and independently valuable (they make the banana-coil program *visual*).
P5+ require collaboration with the HBT-EP/physics-code owners and data access.

---

## 9. Scoping fork (the decision that gates everything) + open questions

"Digital twin" can mean four quite different end-states. **This choice changes the whole plan:**

- **(A) Engineering / as-built twin** — extend the geometric twin (metrology, assembly,
  field-on-geometry, clearance under load). *Closest to today; mostly Rust; ~P1–P3.* **Recommended
  first target.**
- **(B) Physics / reconstruction twin** — feed real shot data, reconstruct equilibrium/3D state,
  validate model-vs-machine. *The "real" twin; needs P5–P6 + physics-code owners + MDSplus access.*
- **(C) Control / operational twin** — real-time reduced model coupled to the GPU controller.
  *Highest effort; needs B first.*
- **(D) Visualization twin** — keep it a viewer but overlay precomputed physics (flux surfaces,
  VALEN/GPEC results) from sidecars. *Cheapest path to "looks like a twin"; P2 + P7 without the
  live loop.*

**Open questions for the user / HBT-EP group:**
1. Which end-state (A/B/C/D) — i.e., is the goal an *engineering* twin, a *physics* twin, or a
   *demo/visualization* twin? (Recommendation: start A→D, treat B as the milestone that earns "twin.")
2. Tokamak twin, banana-coil-hybrid twin, or both? (The hybrid is where this repo's optimizer lives;
   the tokamak is where the data and the RWM science live.)
3. Is there access to the MDSplus shot database and to VALEN/GPEC source / runs?
4. Keep physics as Python sidecars emitting the render-artifact (recommended — preserves the clean
   core/app split), or push more physics into Rust `core`?
5. Real-time a requirement, or is between-shot/offline fidelity enough for now?

---

## 10. Chosen target (2026-06-15): **control/operational twin, both machines** — critical path

User decision: aim for a **Tier 4–5 control/operational twin** covering **both** the baseline
tokamak and the banana-coil hybrid. Implication: this is the top of the stack, so it is reached
*through* the layers in §5 — and "both machines" is actually **two distinct control problems sharing
one magnetics/equilibrium foundation**:

- **Tokamak → fast (µs) feedback control** of the n=1 RWM / external kink via the 120 saddle coils.
  The control-oriented model is essentially the **VALEN state-space** {plasma-mode circuit + wall
  eddy currents + sensors + control coils}, which already produces the matrices used for LQG design;
  the deployment target is HBT-EP's existing GPU MIMO controller.
- **Hybrid → quasi-static configuration control** by current-programming the banana/dipole coils to
  reach target QA/QH/QI configurations. The model is Biot–Savart + (3D) equilibrium — i.e. the
  simsopt/DESC pipeline already in this repo, run as a control plant.

Both rest on the same Layer-1 magnetics core. So the build order is foundation-first; the control
work is the *destination*, not the starting point.

**Critical path (dependency-ordered):**

*Foundation — in-repo Rust, no external gates (start now):*
- **F1 Magnetics core** (`core/field.rs`): Biot–Savart unit-current basis for **all** coil sets
  (TF/VF/OH + 120 saddle + banana/dipole); superposition; field-line/Poincaré tracer; |B| on
  wall/winding surface. Golden-pin vs simsopt. *(= P1.)*
- **F2 Synthetic diagnostics**: per-`sensors_PA`/`sensors_TA` response model → predicted signals.
  This is the model's *output* — required to compare against real sensors and to close any loop.
  *(= P3.)*
- **F3 Time axis + shot playback**: `Shot`/`TimeSeries` resource + scrubber in the Bevy app — the
  software-in-the-loop (SIL) test-bench substrate. *(= P4.)*

*State / reconstruction — Rust + Python sidecars:*
- **S1 Equilibrium**: FreeGSNKE/TokaMaker (tokamak) and DESC/VMEC + V3FIT (hybrid), emitting the
  render-artifact JSON. *(= P5.)*
- **S2 Validation harness**: replay measured shot currents → synthetic vs measured sensor signals →
  match score, in-app overlay. **Gate: MDSplus shot-DB access.** *(= P6.)*

*Control models — the Tier-4/5 target:*
- **C1 Tokamak reduced model**: VALEN/GPEC-derived LTI/LPV state-space {mode + wall + sensors +
  coils}. **Gate: VALEN/GPEC source or run access (Logan/Columbia group).** *(= P7.)*
- **C2 Hybrid configuration-control model**: banana-coil current → target configuration, via
  magnetics + DESC.
- **C3 SIL closed loop**: run C1/C2 in closed loop with a controller *inside* the Rust twin;
  visualize mode amplitude / config error vs time.
- **C4 HIL / controller coupling**: interface the twin to the GPU MIMO controller (or its model) for
  controller design/test. **Gates: controller interface spec + a defined real-time budget (cadence,
  SIL vs HIL).** *(= P8.)*

**Three collaboration gates to open in parallel with F1–F3:** (1) MDSplus shot-data access, (2)
VALEN/GPEC source or run access, (3) the GPU-controller interface spec + real-time budget. None of
these block the foundation work, but all three block the control destination.

## Sources

Machine & physics:
- [HBT-EP — Columbia Fusion Research Center](https://fusion.columbia.edu/facilities/hbt-ep-tokamak) ·
- [Li et al., *Nucl. Fusion* 64, 046013 (2024)](https://iopscience.iop.org/article/10.1088/1741-4326/ad2b2e) ·
- [Maurer et al., *PPCF* 53, 074016 (2011)](https://iopscience.iop.org/article/10.1088/0741-3335/53/7/074016) ·
- [Rath et al., *PPCF* 55, 084003 (2013) — GPU MIMO control](https://iopscience.iop.org/article/10.1088/0741-3335/55/8/084003) ·
- [Mauel et al., *Nucl. Fusion* 45, 285 (2005)](https://iopscience.iop.org/article/10.1088/0029-5515/45/4/010) ·
- [N.C. Logan — Columbia Fusion Research Center](https://fusion.columbia.edu/people/nikolas-c-logan) ·
- VALEN: Bialek, Boozer, Mauel, Navratil, *Phys. Plasmas* 8, 2170 (2001)

Hybrid / banana-coil program:
- [Henneberg & Plunk, "banana coils," arXiv:2406.02353](https://arxiv.org/abs/2406.02353) ·
- [Halpern et al., HBT-EP dipole-array hybrid, arXiv:2606.13326](https://arxiv.org/html/2606.13326) ·
- [Gaur et al., umbilic stellarator on HBT-EP, arXiv:2505.04211](https://arxiv.org/abs/2505.04211) ·
- [Yu, Park, Zhu et al., programmable hybrid, arXiv:2605.03599](https://arxiv.org/abs/2605.03599)

Digital twins & physics-code stack:
- [Digital Twins for Fusion mini-conf, Phys. Plasmas 32, 050601 (2025)](https://pubs.aip.org/aip/pop/article/32/5/050601/3347082) ·
- [CFS+NVIDIA+Siemens SPARC twin (2026)](https://cfs.energy/news-and-media/commonwealth-fusion-systems-accelerates-commercial-fusion-with-siemens-and-nvidia-leveraging-ai-powered-digital-twins/) ·
- [Princeton/NVIDIA DIII-D twin, arXiv:2409.03112](https://arxiv.org/abs/2409.03112) ·
- [FreeGSNKE, Phys. Plasmas 31, 042517 (2024)](https://pubs.aip.org/aip/pop/article/31/4/042517) · [GitHub](https://github.com/FusionComputingLab/freegsnke) ·
- [TokaMaker, arXiv:2311.07719](https://arxiv.org/abs/2311.07719) ·
- [DESC](https://desc-docs.readthedocs.io) · [VMEC++](https://github.com/proximafusion/vmecpp) ·
- [V3FIT, *Nucl. Fusion* 49, 075031 (2009)](https://iopscience.iop.org/article/10.1088/0029-5515/49/7/075031) ·
- [GPEC suite (Princeton/Logan)](https://github.com/PrincetonUniversity/GPEC) ·
- [TORAX, arXiv:2406.06718](https://arxiv.org/abs/2406.06718) ·
- [TCV PINN equilibrium surrogate <100µs, arXiv:2606.09487](https://arxiv.org/pdf/2606.09487) ·
- [Degrave et al., RL magnetic control, *Nature* 602 (2022)](https://www.nature.com/articles/s41586-021-04301-9) ·
- [P-EFIT GPU reconstruction (EAST lineage)](https://www.sciencedirect.com/science/article/abs/pii/S0920379612002542) ·
- [MDSplus](http://mdsplus.org) · [IMAS Data Dictionary](https://github.com/iterorganization/IMAS-Data-Dictionary) · [OMAS](https://gafusion.github.io/omas)
