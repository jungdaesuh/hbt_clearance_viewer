# Discovery: Can we reproduce the "programmable stellarator–tokamak hybrid" using NVIDIA's physical-AI stack?

**Status:** Discovery / feasibility (GPD `gpd-discover`). Not a commitment to build.
**Date:** 2026-06-06
**Target paper:** Yu, Nie, … J.-K. Park, C. Zhu, *A programmable stellarator–tokamak hybrid for
million-scale magnetic-configuration discovery*, PNAS 2026 (arXiv:2605.03599v2).
**Question:** Two-phase workflow — (1) **design** how many dipole magnets fit around the vessel
given clearance limits, (2) **simulate** magnetic-configuration discovery under those hardware
limits — can NVIDIA's "physical AI" libraries (Warp, PhysicsNeMo, Omniverse, cuPyNumeric, Isaac,
Cosmos) do it?

---

## TL;DR verdict

**Yes, feasible — but NVIDIA's stack is a *partial* fit, strongest at the edges, weakest at the
physics core.** Three components are genuinely useful; two are irrelevant; and the actual
load-bearing engine is the domain-specific JAX/GPU tooling (DESC, SIMSOPT), which *runs on* NVIDIA
GPUs and interoperates with Warp but is not "NVIDIA physical AI" branding.

| Need | Best NVIDIA fit | Honest status |
|---|---|---|
| (1) Dipole packing / clearance around the vessel | **Warp** (GPU SDF/mesh queries, differentiable) + **Omniverse/OpenUSD** (3D twin) | You already do this in Rust/parry3d (`crates/core/src/interference.rs`). Warp = GPU + differentiable version of the same query. |
| (2a) Coil → vacuum field (Biot–Savart) | **Warp** (differentiable kernel) | No off-the-shelf Biot–Savart in any NVIDIA lib; it's a ~30-line differentiable Warp kernel. |
| (2b) Fast confinement screening (the million-scale lever) | **PhysicsNeMo** (FNO/DeepONet/GNN surrogates) | Real precedent (QUASR, ConStellaration) but you build the magnetics surrogate yourself. |
| (2c) Equilibrium + optimization core | *(not NVIDIA)* **DESC / JAX** | DESC is the strongest GPU + autodiff replacement for VMEC+BOOZ_XFORM+SIMSOPT. NVIDIA stack complements it, doesn't replace it. |
| Numerics backbone (DE population, linear algebra) | **cuPyNumeric / CuPy / cuSOLVER** | Drop-in GPU NumPy; no autodiff (pair with JAX/Warp). |
| Robotics world-models | **Isaac Sim / Cosmos** | **Not applicable** — no EM/MHD. Exclude. |

**Macro signal (this is not hypothetical):** NVIDIA is a named partner in PPPL's **STELLAR-AI**
platform (2026, DOE "Genesis Mission"), which includes **StellFoundry** for AI-accelerated
stellarator design. Paper co-authors Zhu & Park sit squarely in that orbit. So the exact thing
you're proposing — GPU + AI accelerated stellarator configuration discovery — is an active,
funded research front, not a moonshot.

---

## Phase 1 — Design: "how many dipole magnets fit around the vessel"

This is a **geometric packing + clearance** problem, *not* a physics-AI problem. The paper's
device is 288 dipole-field (DF) coils on a **24 × 12 toroidal × poloidal grid** (only 6 unique
geometries by symmetry), HTS-tape wound, on a toroidal support of aspect ratio 2.

**You already have the engine.** `crates/core/src/interference.rs` uses parry3d BVH to compute
true swept-solid surface-to-surface gaps (mm) between coil U-channel envelopes and machine
structures — exactly the "does dipole *i* clear the vessel / its neighbors?" query. To answer
"how many fit," you:
1. Parameterize a candidate dipole footprint (winding pack + case + standoff) on the toroidal
   support surface.
2. Sweep grid resolution (N_tor × N_pol) and tile, rejecting any placement whose
   `gap_mm ≤ clearance_min` against the vessel, ports, TF coils, and neighbor dipoles.
3. Report the max feasible count + the binding constraint per cell (your engine already surfaces
   `outboard_fits = false` style flags).

**Where NVIDIA helps here (optional, not required):**
- **Warp** — the GPU + *differentiable* analog of your parry query: `wp.Mesh.mesh_query_point`
  (closest point + inside/outside sign → SDF), `mesh_query_ray`, `HashGrid` broad-phase. Because
  it's differentiable, you can get ∂(clearance)/∂(placement) and *optimize* dipole positions, not
  just check them. Useful if packing becomes a continuous layout-optimization rather than a fixed
  grid.
- **Omniverse + OpenUSD** — CAD-to-USD import + PhysX collision for an interactive 3D digital
  twin of the vessel + dipole array. Value is visualization / CAD interchange, not new math.

**Honest take:** for a *fixed* grid (the paper's choice), this phase is a clearance sweep you can
already run today in your Rust crate. Reach for Warp only if you want continuous, gradient-driven
placement optimization on GPU; reach for Omniverse only for the 3D twin.

---

## Phase 2 — Simulate: configuration discovery under hardware limits

### The pipeline (paper's stated methods)
SIMSOPT (orchestration) → free-boundary **VMEC** (3D MHD equilibrium) → **BOOZ_XFORM** (Boozer
coords) → **NEO** (effective ripple ε_eff^{3/2}) → **SIMPLE** (collisionless α-loss) for
stellarators; **TokaMaker** (free-boundary Grad–Shafranov) → **GPEC** (3D perturbed response) for
the tokamak side; **differential evolution** for the global current search.

| Step | Cost / call | GPU / autodiff alternative |
|---|---|---|
| Biot–Savart field | ms (and **linear in current** — see below) | Warp / JAX kernel, trivially differentiable |
| free-boundary VMEC | **minutes–hours** ← bottleneck | **DESC** (JAX/GPU/autodiff, ~10× faster at fixed force-error); VMEC++ (fast CPU) |
| BOOZ_XFORM | seconds | DESC computes Boozer metrics natively + differentiably |
| NEO (ε_eff) | seconds | DESC / near-axis differentiable proxies |
| SIMPLE (α-loss) | **minutes–hours** ← bottleneck | embarrassingly parallel → GPU candidate; no released GPU build |
| TokaMaker / GPEC | sub-s – minutes | CPU only |
| differential evolution | light optimizer; cost is *inside* the eval | population evals embarrassingly parallel (cuPyNumeric) |

### Why million-scale is even possible (the key insight)
With a **fixed** coil set, the vacuum field is **linear in the currents**:
`B(x) = Σ_k I_k · b_k(x)`, where `b_k` is the unit-current field of coil k, **precomputed once**
and reused. So evaluating any current program is a **matrix–vector product**, and the
normal-field error `B·n` on the target boundary is a **linear function of the current vector** —
essentially free. That is what lets differential evolution score *millions* of current vectors.
The expensive nonlinear physics (VMEC, NEO, SIMPLE) is then run only on the **representative /
winning** configs as a verification gate. (This tiered cheap-screen / expensive-verify split is
the standard pattern; the manuscript reports the result, not the trick explicitly.)

The screening objective (verbatim):
`f_total = ω_symm·f_symm + ω_ι·f_ι + ω_ap·f_ap + ω_Bnorm·f_Bnorm + ω_Imax·f_Imax`
= quasi-symmetry residual + ι target + aspect ratio + normal-field error (the *linear* term) +
max-current regularization.

### Where NVIDIA + AI realistically move the needle
1. **PhysicsNeMo surrogates replace the expensive physics in the screening loop.** Train
   NN/operator surrogates `current-vector / boundary → {QS residual, ε_eff, α-loss}` so the inner
   loop never calls VMEC/NEO/SIMPLE. This is the single highest-leverage move and is **already
   validated externally**:
   - **QUASR** (Landreman) — ~370k optimized QS stellarators *with coils* (training corpus).
   - **ConStellaration** (Proxima Fusion + HuggingFace, NeurIPS 2025) — ~158k QI boundaries with
     VMEC++ equilibria, *purpose-built* to train models that generate feasible configs "without
     querying expensive physics oracles."
   - Laia/Jorge/Abreu (2507.03776) — LightGBM + NN predicting QS/QI residuals + a
     solver-convergence classifier (a screening filter).
   - Padidar et al. (2511.20445) — diffusion model on QUASR for *generative inverse design*.
2. **Warp** — differentiable Biot–Savart and the fixed-basis `b_k` cache on GPU.
3. **cuPyNumeric / CuPy / cuSOLVER** — GPU linear algebra for the `B·n` least-squares and
   multi-GPU scaling of the DE population.
4. **DESC/JAX (not NVIDIA-branded)** — the differentiable equilibrium core; turns the verify gate
   into a gradient-based polish step. Interops with Warp via JAX zero-copy.

### Caveats (adversarial honesty)
- **No NVIDIA library ships Biot–Savart or coil/magnetostatic fields.** Warp's magnetostatics
  example is FEM-on-a-domain; PhysicsNeMo's EM example is *frequency-domain wave* Maxwell — neither
  is a filament coil field. You build the magnetics yourself (easy, but it's yours).
- **α-loss surrogates are the hard part.** QS/ε_eff regress well; collisionless α-confinement is
  noisier and is where a learned surrogate is most likely to mislead — keep SIMPLE as a final gate.
- **The paper itself used CPU codes + DE**, not NVIDIA tooling. "Reproduce with NVIDIA physical AI"
  means *re-architect for GPU/AI*, which is a research contribution in its own right (and is
  literally what StellFoundry/STELLAR-AI is chasing).
- **Isaac Sim / Cosmos are robotics/AV world-models** — no EM/MHD. Do not include them.

---

## Recommended architecture (if pursued)

A **hybrid**, not a pure-NVIDIA, stack:

```
Phase 1 (hardware):  your Rust/parry3d clearance engine  →  feasible (N_tor×N_pol, max count)
                     [optional GPU: Warp SDF; twin: Omniverse]
                                   │  exports fixed coil geometry + unit-current basis {b_k}
                                   ▼
Phase 2 (screen):    Warp/JAX Biot–Savart  →  PhysicsNeMo surrogate (QS/ε_eff/α)  →  DE (cuPyNumeric)
                                   │  millions of current vectors, GPU, seconds-scale
                                   ▼
Phase 2 (verify):    DESC (JAX/GPU) free-boundary equilibrium  →  NEO/SIMPLE gate on winners
```

The "physical AI" content is concentrated in the **PhysicsNeMo surrogate** (the discovery engine)
and the **differentiable Warp field/clearance kernels**; everything else is GPU numerics + the
existing domain codes.

---

## Suggested next steps (GPD phases, if promoted to a project)
1. **P1 — Clearance-driven dipole budget.** Extend `interference.rs` to a packing sweep:
   max feasible dipole count + binding constraint map for the HBT-EP / banana vessel. *(Pure
   in-repo; no NVIDIA dependency.)*
2. **P2 — Fixed-basis field cache.** Biot–Savart `b_k` for the feasible array (Warp or JAX);
   verify `B·n` linearity and benchmark GPU vs current CPU path.
3. **P3 — Surrogate spike.** Train a PhysicsNeMo (or plain JAX-MLP) surrogate on QUASR /
   ConStellaration for QS-residual + ε_eff; measure screening accuracy vs VMEC/NEO truth.
4. **P4 — Closed loop on a small array.** DE over currents using surrogate screen + DESC verify;
   reproduce a handful of QA/QH/QI configs to validate the architecture before scaling.

---

## Sources
NVIDIA: [Warp](https://github.com/NVIDIA/warp) ·
[Warp FEM examples](https://github.com/NVIDIA/warp/tree/main/warp/examples/fem) ·
[PhysicsNeMo](https://github.com/NVIDIA/physicsnemo) ·
[PhysicsNeMo EM example](https://docs.nvidia.com/physicsnemo/25.08/physicsnemo-sym/user_guide/intermediate/em.html) ·
[cuPyNumeric](https://github.com/nv-legate/cupynumeric) ·
[Omniverse](https://developer.nvidia.com/omniverse) ·
[Isaac Sim](https://developer.nvidia.com/isaac/sim) ·
[Cosmos](https://www.nvidia.com/en-us/ai/cosmos/)
Fusion/AI: [PPPL STELLAR-AI](https://www.pppl.gov/news/2026/pppl-launches-stellar-ai-platform-accelerate-fusion-energy-research) ·
[ConStellaration](https://arxiv.org/abs/2506.19583) ·
[QUASR](https://arxiv.org/abs/2409.04826) ·
[DESC](https://github.com/PlasmaControl/DESC) ·
[Diff. Programming for Plasma Physics review](https://arxiv.org/abs/2603.11231) ·
[TORAX](https://arxiv.org/abs/2406.06718) ·
[Geometry→confinement surrogates](https://arxiv.org/abs/2507.03776) ·
[Diffusion for Fusion](https://arxiv.org/abs/2511.20445)
Domain codes: [SIMSOPT](https://github.com/hiddenSymmetries/simsopt) ·
[VMEC++](https://github.com/proximafusion/vmecpp) ·
[FAMUS/MUSE PM lineage](https://arxiv.org/pdf/2005.05504)
