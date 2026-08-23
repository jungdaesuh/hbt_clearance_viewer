---
date: 2026-08-22
problem: viewer's TRUE-interference coil-coil row could never read Ok — every real design read Near, and the machine's 2 mm metal-to-metal spec was checked nowhere
tags: [hbt-clearance-viewer, clearance-gate, severity, params, root-cause]
---

# A limit constant is typed by the quantity it was derived from — a centerline limit cannot judge a surface gap, even though both are "mm"

## Problem
The swept-solid ("TRUE interference") block's coil-coil row was amber (Near) on
every real design, including ones the exact-BRep audit called compliant. The
symptom pointed at sweep/reconstruction accuracy; the shape audit (52.5676 ×
13.1319 mm vs STEP receipt, µm agreement) was clean and changed nothing about
the verdict. The cause was in the judge, not the geometry: `interference_severity`
compared `InterferenceReport::cc_min_mm` (swept-solid metal-to-metal gap, order
1–3 mm) against `Params::cc_limit_mm` = 46.2 mm — a CENTERLINE threshold sized
just above the 46.1772 mm Type KK pack so "the packs do not touch". Same unit,
two incompatible quantities, separated by a full pack width. No design could
ever read Ok; the actual 2 mm spec existed in no field.

## Dead ends
- Auditing the swept cross-section against the STEP receipt. Valid work (it
  proved the sweep is ~0.36 mm conservative), but orthogonal: no sweep accuracy
  can make 1–3 mm exceed 46 mm. A verdict that is *always* the same is a
  threshold bug, not a measurement bug.

## Working approach
1. Grep every consumer of `cc_limit_mm`. Two: `dot_severity` (analytic
   centerline `ClearanceReport::cc_min` — correct pairing) and
   `interference_severity` (swept-solid `cc_min_mm` — wrong pairing).
2. Add `Params::cc_surface_limit_mm` default 2.0, `#[serde(default)]` so
   existing params files load unchanged, CSV override `#cc_surface_limit_mm`.
3. Gate `interference_severity` on it; leave `cc_limit_mm` in `dot_severity`.
   Doc-comment both fields with the quantity they measure.
4. Tests pin real figures: 2.1125 → Ok, 1.7394 → Near, 2.0 → Ok, 1.999 → Near;
   retarget the old test that used `cc_limit_mm` as a surface threshold.
5. HUD methodology note names both: "coil-coil centerline 46.2 mm, coil-coil
   surface gap 2.0 mm".

## Why it worked
Centerline separation and surface gap differ by the pack width (~46 mm); a
threshold derived for one is meaningless for the other. The shared unit hid a
type mismatch the compiler can't see. Splitting the constant restores a
one-to-one mapping between each limit and the quantity it judges.

## Reusable rule
When one limit constant is read by more than one compare/severity function,
list each consumer with the exact quantity it compares. If two consumers'
quantities differ by a geometric offset (centerline vs surface, centre vs edge,
radius vs diameter, axis vs envelope), split the constant into two typed fields
AND add a test whose input would flip verdict under the wrong pairing.
Recognizable by: a severity that is identical for every real input.

## Pointers
- `crates/app/src/ui.rs` `interference_severity` (~L5477), `dot_severity`,
  methodology note (~L1151); `crates/core/src/params.rs` `cc_surface_limit_mm`.
- Commit `69e3a60` (viewer submodule).
- Caveat recorded in the commit: CLOCK_C reads 1.7394 mm (Near) in the viewer
  while the exact-BRep audit of the delivered sweep measures 2.103 mm
  (compliant) — reconstruction ~0.36 mm conservative; a viewer red flag is not
  a hardware verdict.
- Open UX gap: HUD `mm()` (ui.rs ~L4963) rounds to integer, so 1.7394 renders
  as "2 mm" while flagged Near against a 2 mm spec; the colour carries the
  verdict, the number does not.
