---
date: 2026-08-23
problem: removing a HIDDEN design left its coil meshes in the scene and flipped them visible, with no UI control left to remove them
tags: [hbt-clearance-viewer, cross-agent-seam, change-detection, fail-open, crucible]
---

# A null-edit guard's equality key must cover every consumer of the signal it suppresses — and unknown-id fallbacks must fail closed for ids the registry once owned

## Problem
Two individually sound changes composed into a leak. Change A: a no-op guard in
`apply_visible_dataset` comparing (active params, visible coil set) before
emitting `CoilsChanged`. Change B: the display keeps ALL loaded designs' coil
entities (hidden ones too), with `rebuild_coils` — driven solely by
`CoilsChanged` — as the only despawner, and a fail-open rule for unknown design
ids ("shown"). Removing a hidden design changed neither compared quantity → no
message → orphans never despawned → the fail-open rule turned them VISIBLE.
Execution-proven (Crucible score 100); no single agent's tests could see it.

## Dead ends
- Reviewing each change against its own scope: both were correct in isolation
  and each carried fail-on-old tests. Only a seam-focused lens (and a
  prior-review lens reading the doc comment the guard rewrote) caught it.

## Working approach
1. Split the apply path by notification policy: `recompute_visible_dataset`
   (shared body, returns "moved?"), `apply_visible_dataset` (guarded emit),
   `apply_dataset_after_design_removal` (ALWAYS emits — a removal is always
   observable to the display).
2. Flip the unknown-id rule to fail closed for ids that PARSE as design-owned
   (`is_some_and(visible)`), keeping prefix-less (CSV) ids shown — the sibling
   projector `sync_design_entity_visibility` already used that convention.
3. Tests assert on real entities through the real plugin, not on the message.

## Why it worked
The guard's job is "suppress the signal when NO consumer would act"; that is a
property of the consumers' input sets, not of the producer's convenience. When
a later change widens what consumers read (display set ⊃ visible set), the key
is silently stale. And a projection's fallback for "id I can't resolve" must
distinguish "never owned" (open) from "owned but gone" (closed).

## Reusable rule
When adding or auditing an early-return equality guard in front of a
notification: list every consumer of that notification and check the guard's
key covers the union of their inputs; re-run that check whenever a NEW consumer
appears. For id-resolution fallbacks: an id that matches the registry's naming
scheme but resolves to nothing fails CLOSED; only ids outside the scheme stay
open.

## Pointers
- csv_load.rs `recompute_visible_dataset` / `apply_dataset_after_design_removal`;
  state.rs `coil_source_shown` + the `Coils` writer-obligation note (state.rs:136).
- Fail-on-old: `removing_a_hidden_design_despawns_its_coils` (csv_load.rs).
- Mistake Book Pattern 123. See [[2026-08-23-resmut-derefmut-change-detection-family]].
