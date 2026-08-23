---
date: 2026-08-23
problem: the viewer repainted every coil material and re-ran audits/panel rebuilds on clicks and slider frames that changed nothing
tags: [bevy, change-detection, resmut, derefmut, hbt-clearance-viewer]
---

# Bevy `ResMut` marks a resource changed the instant any `&mut` path touches it — so every no-op write site is a real cost, and guards must compare in the post-transform domain

## Problem
Idle-feeling interactions (re-clicking a focused pair, holding a slider past its
end, toggling an already-active segmented button) triggered full material
repaints, panel despawn/respawn storms, seam re-derivation, and even audit
reschedules. No single site was "the bug": it was a family.

## Dead ends
- Guarding only the sites named in a finding (`clear()`/`set_many()`) while the
  sibling setters (`set`, `set_single`) in the same statement blocks stayed
  unguarded — the introducing test doc claimed the symmetric policy it didn't
  have (Mistake Book Pattern 105, second occurrence).
- Comparing the RAW slider value against the STORED clamped value: the guard
  never converges on [0,0.02)∪(0.95,1] — the ordinary drag-past-the-end gesture
  (Pattern 124).
- Passing `&mut resmut_field` into a helper taking `&mut T`: the coercion
  DerefMuts before the helper's internal guard can run.

## Working approach
1. One guarded helper per setter shape, built on `set_if_neq` (verified against
   bevy_ecs 0.18 source: reads via `bypass_change_detection`, dirties only on
   real difference): `clear_if_set`, `set_many_if_changed`,
   `set_pair_if_changed` — all taking `&mut ResMut<..>`-style params so the
   guard runs BEFORE any deref.
2. Guards compare in the post-transform domain: the clamp got a single owner
   (`state::clamped_flux_opacity`) and the caller compares transformed-vs-stored.
3. Run conditions on noisy resources (`LoadedJsonDesigns::is_changed()`) get a
   content key (`parting_seam_key`) so a DerefMut touch without content change
   is free.
4. Every fix carries a revert-verified fail-on-old test counting change ticks.

## Why it worked
Change detection is a write-side contract: the tick is set by the deref, not by
the mutation. So "did anything change" must be decided before any `&mut` access
— by an equality check in the same domain the store uses — and helpers must
accept the `ResMut` wrapper, never the inner `&mut T`.

## Reusable rule
For every `x.set*/clear*/(*x = v)` on a Bevy resource reachable from a per-frame
or per-click path: (a) route it through a `set_if_neq`-based helper that takes
the `ResMut` itself; (b) if the write path transforms the value (clamp,
normalize), compare transformed-vs-stored, with the transform in one owner;
(c) if a run condition uses `is_changed()` of a coarse resource, add a content
key. Test by counting change ticks across a no-op interaction — expect zero.

## Pointers
- coil_pairs.rs `clear_if_set`/`set_many_if_changed`/`set_pair_if_changed`;
  ui.rs `set_slider` FluxSurfaceOpacity arm; state.rs `clamped_flux_opacity`;
  coils.rs `parting_seam_key`.
- bevy_ecs-0.18.1 change_detection/traits.rs:180-192.
- Mistake Book Patterns 105 (2nd occurrence), 124.
