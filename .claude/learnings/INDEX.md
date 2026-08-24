# Learnings index

- [One constant, two quantities: a centerline limit cannot judge a surface gap](2026-08-22-one-constant-two-quantities-gate.md) — `cc_limit_mm` 46.2 mm gated the 1–3 mm swept gap; split into `cc_surface_limit_mm` 2.0; rule: split any limit read by consumers comparing geometrically offset quantities
- [Headless HUD capture beats screen control](2026-08-22-headless-hud-capture-beats-screen-control.md) — session manifest + BEVY_ASSET_ROOT + HBT_SMOKE_SHOT gives rendered frames with no permissions; verify with an input whose verdict differs old-vs-new
- [ResMut DerefMut change-detection family](2026-08-23-resmut-derefmut-change-detection-family.md) — the tick is set by the deref, not the mutation: guarded helpers take the ResMut, guards compare post-transform, noisy run-conditions get content keys
- [Null-edit guard vs consumer inputs](2026-08-23-null-edit-guard-vs-consumer-inputs.md) — a guard suppressing a signal must key on the union of its consumers inputs; owned-but-gone ids fail closed
- [Measure the real input, not a synthetic one](2026-08-23-measure-the-real-input-not-a-synthetic-one.md) — a 1024-station probe justified an LOD; real coils are 256 and below the 361-station measurement table, so the ceiling was the data, not the tolerance
- [Off-schedule work needs a settled signal](2026-08-24-off-schedule-work-needs-a-settled-signal.md) — the pool is the easy half; publish `is_idle()` and hunt every consumer that read "the work is done" from "the system ran" (one-shot latches, frame-number constants, `update(); update();`)
