---
date: 2026-08-23
problem: built a display-fidelity LOD to cut a 406k-triangle-per-coil render cost that no real design actually has
tags: [measurement, premise-checking, hbt-clearance-viewer, yagni, lod]
---

# A measurement taken on a synthetic input is not a measurement of the system — check the real input's parameters before optimizing for them

## Problem
"Why is the measured section slow to render?" I measured
`coil_assembly_mesh_with_verdict` and reported 203,209 verts / 406,414 tris /
15.8 ms per coil, then designed a sweep-axis LOD around it. Two agents built it
correctly — bounded, fail-closed, 17 tests, byte-identical audited solid — and
it delivers exactly **1.00x** on every design that can be loaded.

## Dead ends
- **The 1024-station probe.** My timing harness generated its own centerline
  (`n = 1024`). Real delivered coils are `CurveCWSFourierCPP` at **256
  quadpoints**; `cws_gamma` emits one point per quadpoint, no resampling. The
  real cost is 100,864 tris/coil, 4x smaller. I never opened the design file.
- **Decimating the ring.** Would have erased the stepped features the user was
  actively inspecting; `ddf140b` had already reduced 256 -> 197 with its own
  fail-closed check.
- **Centerline-curvature decimation.** Fails OPEN on this geometry: the steps
  live in the *sweep* axis (`section_at(s)` interpolates a 361-station table),
  so dropping 2 stations = 0.017 mm centerline sagitta but **3.10 mm** outline
  flattening. Caught by the implementing agent, not by me.
- **"The app crate is at opt-level 1."** Plausible arithmetic (4 ms core + 43 ms
  app), refuted by direct A/B: 2.36 s vs 2.30 s, audit 0.604 s vs 0.609 s. The
  residual is `cached_clash_verdict` — **core**, on a cold cache, because
  `rebuild_coils` reaches it before the audit job does.

## Working approach
1. Read the real input: `python3 -c "json.load(...)"` on the actual design file
   -> `points len 256`. One command; it would have ended the task at the start.
2. Compare against the data's own resolution: the measurement table has 361
   stations. A 256-station coil is BELOW it, so every station carries scanned
   information and nothing is droppable. The ceiling was never the tolerance.
3. Shelve the work with `git stash` rather than delete it (both files must move
   as one unit — the app half references core symbols that only exist there).

## Why it worked
Optimization targets are properties of the *input*, not of the code. The code's
cost curve was measured correctly; it was evaluated at a point the system never
occupies. And when the data has an intrinsic resolution (a measurement table),
that resolution — not the error tolerance — sets the floor on what any
decimation can achieve.

## Reusable rule
Before optimizing a per-item cost, print the real item's size from the real
input file and put that number in the plan. If the harness constructs its own
input, the measurement is of the harness. Then ask what the data's intrinsic
resolution is: if the consumer already samples at or below it, no decimation
exists to be found, and the correct outcome is to not build it.

## Pointers
- Shelved: `git stash list` -> "LOD display-fidelity sweep decimation".
- Real density: `o32_CLOCK_C.viewer.json` -> `coils[0].points` len 256.
- Profile table: `crates/core/assets/step_shape_profile.json` -> 361 stations, 197 verts.
- Refuted opt-level A/B: scratchpad `prof/o1_*.log` vs `prof/o3_*.log`.
- Next real lever (unbuilt): `cached_clash_verdict` runs the ~30-165 ms/coil
  clash check synchronously on the main thread when the display path reaches a
  cold cache first (`coils.rs rebuild_coils` vs `scene.rs start_report_job`).
