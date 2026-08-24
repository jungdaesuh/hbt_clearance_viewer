# Moving work off the schedule needs a "settled" signal, not just a task pool

**Date:** 2026-08-24
**Where:** `crates/app/src/coils.rs` (`CoilBuildQueue`), `camera.rs`, `lib.rs` (smoke clock)

## What happened

The per-coil display sweep was moved from an inline `ComputeTaskPool::scope` (which
still blocks the frame — `scope` waits for every task) onto `AsyncComputeTaskPool`,
with results committed by a later run of the same system. The system's own cost went
from ~170 ms to **0.11 ms** on the frame that commits ten coils.

The pool was the easy half. The half that actually took the work was everything that
had been silently relying on *"after `rebuild_coils` runs, the coil entities are the
whole scene"*:

- **The camera's one-shot fit.** `update_camera_fit` latches `framed` the first time
  it can compute bounds. With progressive spawning it would frame whatever prefix of
  the machine existed that frame and never re-fit — a permanently mis-framed view
  from a change that looks purely internal.
- **The headless smoke clock.** Both the boot check's exit and the screenshot capture
  counted raw frames. Frame 24 was no longer a settled scene, so the PNG I use to
  verify my own work could show a half-built machine, and the boot check could pass
  on a scene whose coils had not been built.
- **Every test that said `app.update(); app.update();`.** A fixed frame count stopped
  meaning anything.

## The rule

When you move work off the schedule, the queue's **emptiness becomes a public
signal**. Publish it (`is_idle()`) and go find every consumer that was implicitly
reading "the work is done" from "the system ran". They will not announce themselves:
a one-shot latch, a frame-number constant, and a test's update count are all the same
bug wearing different clothes.

Corollary for tests: a headless `App::update()` costs microseconds and a real sweep
costs ~100 ms, so a **frame budget cannot be a wait** — it expires before the first
build can land. Wait on the clock with a generous deadline, and require several
consecutive idle frames, because the load, the change message and the enqueue need
not land in the same frame.

## The failure mode this converts: thrash becomes hang

A loop that re-does work every time it is poked is expensive but visible, and it
still renders. Convert it to "re-do work until the result matches what is wanted"
and the same defect becomes a **hang**: nothing ever matches, nothing ever commits,
and every consumer gated on `is_idle()` waits forever.

The tripwire is **non-reflexive equality**. This pipeline decides what to commit by
comparing the inputs a mesh was built from against the inputs now wanted — so any
value where `x != x` is fatal, and `f64::NAN` is exactly that. `Params::apply_meta`
took `value.trim().parse()` with no finiteness test, and `"nan"` parses fine, so one
`#bracket_width_mm: nan` in a CSV header (an exporter writing a missing value) meant
no coil ever drew, the camera never framed, and a headless run never exited. The
same file already guarded centerline coordinates for finiteness; the params path had
been missed. Fixed at the root, not in the pipeline.

Two rules fall out:

1. Before keying control flow on `A == B`, ask whether the type can hold a value
   that is not equal to itself. Float-bearing structs derive `PartialEq` happily.
2. A "wait until settled" signal must be **satisfiable by construction**, or it must
   have a second bound. The headless smoke check now exits on settled-frames OR on a
   raw-frame ceiling, loudly and with a failing exit code — a verification harness
   whose termination depends on the thing it verifies can hang instead of reporting.

A related instance of the same shape: the enqueue read a coil's inputs from the
`wanted` vector while the commit test read them from the id-keyed map. Identical
unless `wanted` repeats an id — and then a build carries inputs its own commit could
never match. One lookup, one answer to "what is this coil", and the class is gone.

## What did NOT need doing

**Cancelling a superseded build.** `build_coil_geometry` has no await points, so a
task that has started runs to completion whether or not its `Task` handle still
exists — dropping the handle only loses the ability to observe that it finished.
Keeping the handle, discarding the result, and re-enqueueing is strictly better.

The consequence that DOES need care is the follow-up: discarding a result without
re-enqueueing leaves the coil with no meshes and no surviving `CoilsChanged` to ever
correct it, because the change that superseded the build has already been consumed.
That is the mutation the regression test pins.

## Cost that is real and was measured, not assumed

Total wall time to a settled scene is **unchanged** (1.53 s vs 1.53 s over three runs
each). Lever 2 does not make loading faster — the same CPU work happens either way.
It moves it off the frame loop. Claiming a speedup here would have been false; the
claim is responsiveness, and the evidence for it is the system's own 170 ms → 0.11 ms,
not the wall clock.

Related: [[2026-08-23-measure-the-real-input-not-a-synthetic-one]],
[[2026-08-23-resmut-derefmut-change-detection-family]]
