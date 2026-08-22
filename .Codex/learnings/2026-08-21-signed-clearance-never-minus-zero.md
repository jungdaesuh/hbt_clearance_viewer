---
date: 2026-08-21
problem: pair_audit_batch HEADLINE printed YES for overlapping coils whose penetration depth was unknown
tags: [clearance, ieee754, signed-gap, fail-closed]
---

# An overlap with no exact depth is not a millimetre, so it must not pass a numeric clearance gate

## Problem
`pair_audit_batch` folded `overlapping && deepest_mm() is None` to `-deepest_mm().unwrap_or(0.0)` → `-0.0`. HEADLINE then used `min_signed_mm >= 0`. IEEE 754 makes `-0.0 >= 0.0` true, so an unknown hit looked like first contact / clear.

## Dead ends
- Keep an `f32` and use `NEG_INFINITY` for unknown: fail-closed for `>= 0`, but CSV/plots still look like a number and lower bounds stay fake-exact.
- Drop inexact hits from the min, then gate on the remaining exact gaps: a clocking with a hit plus a 6 mm clear pair would YES.

## Working approach
1. Own the contract on `SignedClearance` (`exact_mm`, `meets_threshold`, `min_fail_closed`, `status_name`).
2. `PairContact::signed_clearance` never emits `ExactPenetration` (coil↔coil depth is always a lower bound).
3. HEADLINE calls `any_cross_clears` → `meets_threshold` (exact millimetres only).
4. `min_fail_closed` poisons exact separations with inexact hits, and keeps `LowerBoundOnly(max(bound, -exact_pen))` so a 50 mm hole is not dropped for a 1 mm lower bound.
5. CSV: write diagnostic `-depth` for lower bounds; leave unavailable empty; distinct status tokens.

## Why it worked
A clearance gate is a claim that every pair has an exact signed millimetre meeting the threshold. `-0.0` is a present float, so it can pass. An enum variant with `exact_mm() == None` cannot.

## Reusable rule
When a signed clearance gate is `value >= 0` (or any threshold), never produce that value with `unwrap_or(0.0)` on a missing depth. Represent unavailable/lower-bound penetration as a non-exact variant and test `meets_threshold` against the old fold: `exact_mm().unwrap_or(0.0) >= 0` must fail the regression.

## Pointers
- `crates/core/src/interference.rs` `SignedClearance`, `PairContact::signed_clearance`
- `crates/core/examples/pair_audit_batch.rs` `any_cross_clears`
- `crates/core/tests/interference.rs` `signed_clearance_probe`, `open_envelope_hit_claims_no_depth`
