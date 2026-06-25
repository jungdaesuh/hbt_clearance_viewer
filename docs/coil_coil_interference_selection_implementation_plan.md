# Coil↔Coil Interference for Selected Coils (Banana ↔ Umbilic) — Implementation Plan

## Purpose

Let a user see **how much selected coils collide with each other**, with first-class
attention to the **cross-family case**: banana coils (Boozer/CSV centerlines) versus
umbilic coils (supplied-frame `.txt`). The geometry already exists — every coil-coil
pair's as-built gap/overlap/witness is computed today — so this feature is about
**classifying pairs by family, scoping them to a user selection, and surfacing them**
in the egui panels and the 3D scene.

## Goals

1. **Family classification.** Tag every coil as *banana* or *umbilic* and every coil-coil
   pair as *same-type* (B×B, U×U) or *cross-type* (B×U).
2. **Always-on headline (A).** When both families are loaded, show a `Banana ↔ Umbilic`
   summary: closest as-built gap + counts of touching / near pairs + the worst pair.
3. **Selected-coil contacts (B).** Selecting one coil lists the other coils it contacts,
   cross-type promoted and lit, same-type dimmed-but-visible.
4. **Multi-select matrix (C).** Shift/Ctrl-click builds a coil set; an N×N matrix grid,
   family-ordered so its block structure encodes same-type (diagonal blocks) vs
   cross-type (off-diagonal blocks). Cells colored by severity; click → focus a pair.
5. **3D contact bridge (v1).** For the focused pair, draw a severity-colored bar between
   the witness points with family-marked ends, and ghost all non-pair coils.
6. **No new collision math.** Reuse `interference`'s per-pair result, which is already
   frame-correct for umbilic coils.

## Non-Goals

- No new geometry/penetration algorithm. The swept U-channel pairwise query is the SSOT.
- No coil-coil **hardware-keepout** changes — this is coil-to-coil only.
- No persistence of the selection set across sessions (transient UI state).
- No change to how clearance/interference numbers are computed for the existing HUD.
- No re-orientation of umbilic packs (the frame mapping is settled elsewhere).

## Current Context

**The collision data already exists and is family-correct.**

- `interference(coils, params, vessel, shell) -> InterferenceReport`
  — `crates/core/src/interference.rs:759`.
- `InterferenceReport.coil_coil: Vec<PairContact>` holds **all C(n,2) pairs**
  — struct `interference.rs:308`, field `:310` (built upper-triangle via `par_map` at `:785`).
- `PairContact { a: String, b: String, contact: Contact }` — `interference.rs:119`;
  `Contact { gap_mm: f32, witness: Option<Witness>, overlapping: bool }` — `:106`;
  `Witness { on_a: [f32;3], on_b: [f32;3] }` — `:97`. `gap_mm == 0` ⇒ packs touch.
- Pair envelopes come from `coil_trimeshes` → `u_channel_from_params_framed(c, params)`
  — `interference.rs:722`. **Umbilic coils participate identically** to bananas because
  they flow through the frame-aware sweep (this plan's prerequisite, already shipped).
- The report lives in the `Interference(Option<InterferenceReport>)` resource
  (`crates/app/src/state.rs`), recomputed on the async report path.

**Family discriminator (trivial).**

- `Coil.frames: Option<Vec<Frame>>` — struct `crates/core/src/coils.rs:23`, field `:26`.
  **`frames.is_some()` ⟺ umbilic**, `None` ⟺ banana. Exact: only the umbilic loader sets frames.
- Authoritative provenance for *labels* is on the design: `LoadedDesignInfo`
  `{ contract_family: "umbilic_coil", source_object_class: "UmbilicCoilFrameTable",
  conversion_mode: "supplied_frame" }` — `state.rs:218` (`:223`–`:225`); reachable from a scene
  id `json{N}:{coil}` via `scene_coil_id` (`state.rs:497`) / `design_id_of_scene_coil` (`:504`).

**Selection model (must be extended).**

- `Selected { None | Coil(String) | Hardware(&'static str) | Surface{..} }` is
  **single-select** — `crates/app/src/selection.rs:64`. Click flow `on_click` at `:286`.
- `FocusedViolation` / `ViolationCursor` (`[`/`]`) walk **hardware** violations, not coil
  pairs — `selection.rs:89`,`:112`. There is **no multi-coil set today**.

**UI surfaces to extend.**

- Right column = scrollable **tools panel** + **HUD** — `ui.rs:631`,`:1125`,`:920`.
- **Selection inspector** rows `[label] ···· [badge]`, worst-first, `▶` focus, clickable
  (`InspectorRowAction::SelectCoil`) — `ui.rs:1753`. Badge vocabulary
  `target_status_text`: Hit `✕ −N.N mm` / Near `△ N.N mm` / Clear `✓ >5 mm` — `:1904`.
- Interference HUD block `write_interference_block` (`ui.rs:4294`) shows `cc_min_mm`; severity
  `interference_severity` (`:4369`) thresholds the **swept** `cc_min_mm` against
  `params.cc_limit_mm` (default **46.2 mm** — a *distinct* constant from, though numerically
  close to, the 46.1772 mm `bracket_w_mm`; do not conflate them). `dot_severity` applies the
  same `cc_limit_mm` to the *analytic* `cc_min`.
- Severity palette: `OK` (green-blue) / `WARN` (orange) / `BAD` (red) — `ui.rs:339`–`341`;
  accent `ACCENT` `#2d6cff` — `:304`.

**3D overlays to extend.**

- `AidGizmos` read-through layer. `draw_callout` already draws the worst coil-pair white
  line + end spheres from `clearance.cc_loc` — `crates/app/src/coils.rs:412`.
- `ViolationMarker` — `scene.rs:655`; gap-ramp `gap_ramp_color` `:768` / `gap_marker_radius`
  `:758`.
- Coil coloring `ColorMode::Clearance` (R/A/G) / `ColorMode::Pair` — `coils.rs:317` (mode
  arms), `status_of` `:371`.

## Rationale

- **Reuse over rebuild.** `coil_coil` already enumerates every pair with the correct
  umbilic frame. Classifying + scoping + drawing is a *view* over existing data — near-zero
  marginal compute.
- **Family from `frames`** is the cheapest reliable signal and needs no string lookups;
  design metadata is consulted only for human-facing wording.
- **The matrix encodes the answer.** Ordering selected coils by family makes the grid split
  into B/U blocks, so "same-type vs cross-type" is structural, not a legend. This directly
  answers the user's "what is same type?" — same *family*, not same *file* (one design can
  hold several bananas; family clusters them, an optional design rule separates files).
- **Match the instrument, spend boldness once.** Reuse the existing severity badges, row
  grammar, and `AidGizmos`. The one new device is the **family crossing** (`▪ ⇄ ▫`) and its
  3D **contact bridge** — everything else stays quiet.

## Assumptions

1. `frames.is_some()` is a complete banana/umbilic discriminator (true today).
2. `PairContact.a/b` are scene coil ids, matching `Selected::Coil` and the `Coils` resource
   (both derive from `visible_coils`). To verify during Phase 0.
3. Curated selections are small (≤ ~16 coils), so an N×N matrix is legible; larger sets
   scroll and default to the cross-type blocks.
4. The coil-coil severity bands read the as-built **swept** gap directly: **Hit** `gap_mm ≤ 0`
   or `overlapping`, **Near** `0 < gap_mm ≤ COIL_COIL_NEAR_MM` (propose 5.0 mm, a tunable in
   `Params`), **Clear** otherwise. **Caveat:** a coil-coil limit `cc_limit_mm` (default
   46.2 mm) *already* drives the existing CoilCoil HUD dot — `interference_severity` compares
   the swept `cc_min_mm` to it (`ui.rs:4375`) and `dot_severity` compares the analytic
   `cc_min` to it. A new 5 mm band would mark far fewer pairs "Near" than the existing dot, so
   the two must be reconciled (Open Question 1) or the per-pair view and the HUD dot will
   contradict each other.

## Implementation Plan

### Phase 0 — Decouple coil-coil from the machine + family helpers (core)

The current `interference()` requires `vessel`/`shell` meshes, so coil-coil pairs are
unavailable until the machine GLB loads. The user's question ("do my bananas and umbilics
clash?") must not depend on the vessel.

- **Extract** `pub fn coil_pair_contacts(coils: &CoilSet, params: &Params) -> Vec<PairContact>`
  in `interference.rs` — the existing upper-triangle `par_map` (`:785`) lifted out of
  `interference()` (`:759`), which then calls it. Pure refactor, behavior-preserving; pin with
  the existing `coil_coil` golden expectations.
- **Add** `impl Coil { pub fn is_umbilic(&self) -> bool { self.frames.is_some() } }`
  (`coils.rs`) — the family SSOT.
- **Add** a small `CoilFamily { Banana, Umbilic }` enum + classifier on a pair. Keep it in
  core (pure, testable) since it's just `is_umbilic`.

### Phase 1 — Multi-select coil set (app/selection)

- **New resource** `SelectedCoils { ids: Vec<String> }` — an ordered, de-duplicated set of
  scene coil ids. Keep `Selected` for the single focused item; `SelectedCoils` is the set
  the matrix reads. Single-select stays the "1 of N" focus inside the set.
- **Interaction** (extend `selection.rs:286` click flow):
  - plain click on a coil → `SelectedCoils = [id]` and `Selected::Coil(id)` (unchanged feel);
  - **Shift/Ctrl+click** → toggle `id` in `SelectedCoils` (and set it focused);
  - empty-space click / `Esc` → clear both;
  - double-click dolly is preserved (modifier disambiguates).
- **Quick actions** (tools panel buttons): `All bananas`, `All umbilics`, `Both families`,
  `Clear` — populate `SelectedCoils` from the `Coils` resource by `is_umbilic`.

### Phase 2 — Scoped, classified pair model (app, SSOT for the views)

- **New system + resource** `CoilPairView` recomputed when `Interference`, `SelectedCoils`,
  or `Selected` change. For each `PairContact` in `coil_pair_contacts` (read from
  `Interference.0.coil_coil`, or computed directly via Phase 0 if the machine isn't loaded):
  - resolve `family_a`, `family_b` (via `Coils` + `is_umbilic`);
  - `cross_type = family_a != family_b`;
  - `severity` from gap (Phase 0 assumption 4);
  - keep `gap_mm`, `witness`, `overlapping`.
- Expose three filtered views off the same data (no recompute):
  `both_families_summary()` (A), `contacts_of(coil_id)` (B), `matrix(selected_ids)` (C).
- This is the single place pair classification lives — the panels and the 3D overlay all
  read it, so they never drift.

### Phase 3 — A: Banana ↔ Umbilic headline (HUD)

Add one block beside the existing CoilCoil/Wall/Shell dots (`write_interference_block`
neighborhood, `ui.rs:4294`). Shown only when both families are loaded.

```
 BANANA ▪ ⇄ ▫ UMBILIC
 ✕  −2.3 mm closest        3 touching · 5 near
 worst:  ▪ banana_003  ⇄  coil1 ▫     −2.3 mm   ▶
```

- One governing scalar (closest as-built gap) + counts; `▶` selects the pair + flies camera.
- Severity color from the worst cross-type pair; "computing…" until the report lands.

### Phase 4 — B: selected-coil contacts (Selection inspector)

Extend the inspector (`ui.rs:1753`) with a "touches other coils" section when
`Selected::Coil(id)`. Reuse `coil_target_rows` styling and `target_status_text` badges.

```
 ▫ coil1  (umbilic)
 ── touches other coils ───────────────────────
 ⇄ ▪ banana_003 ……………………………… ✕ −2.3 mm   ▶
 ⇄ ▪ banana_007 ……………………………… △  1.8 mm
 ── same family ───────────────────────────────
 – ▫ coil2 …………………………………………… ✓ >5 mm
```

- Cross-type rows promoted + lit; same-type below a divider, dimmed.
- Row click selects the other coil (mirror of the existing hardware-row→select wiring,
  `InspectorRowAction::SelectCoil`).

### Phase 5 — C: multi-select N×N matrix (tools panel)

New panel shown when `SelectedCoils.len() >= 2`. Coils ordered **by family** so the grid
splits into blocks; an optional thin rule separates designs (files) within a family.

```
            ▪b003 ▪b007 │ ▫coil1 ▫coil2
      ┌─────────────────┼───────────────
 ▪b003│   ·    ✓    │   ✕     △          off-diagonal block = CROSS-TYPE (lit)
 ▪b007│   ✓    ·    │   △     ✓
      ├─────────────┼───────────────
 ▫coil1│  ✕    △    │   ·     ✓          diagonal blocks = SAME-TYPE (dimmed)
 ▫coil2│  △    ✓    │   ✓     ·
```

- Cells: severity dot (`✕`/`△`/`✓`) + gap on hover; symmetric (upper triangle is the SSOT,
  mirror for reading); diagonal is inert (`·`).
- Cross-type quadrants rendered at full chroma; same-type quadrants desaturated.
- **Click a cell** → focus that pair (drives the 3D bridge + camera). **Hover a cell** →
  highlight the two coils in the scene.
- Cap: if a family block exceeds ~10, scroll; offer "cross-type only" toggle to collapse to
  the B×U block (default on).

### Phase 6 — 3D contact bridge (AidGizmos, v1)

Extend `draw_callout` (`coils.rs:412`) into a family-aware, selection-scoped overlay:

```
        ▪ banana_003
         \●━━━━●   ← severity bar between witness.on_a/on_b, B/U-capped ends
               \
                ▫ coil1            (non-pair coils ghosted)
```

- For the **focused pair** (from headline `▶`, inspector row, or matrix cell): bar between
  `witness.on_a`/`on_b`, colored by the gap-ramp (`gap_ramp_color`, `scene.rs:768`), endpoints
  capped by billboarded `▪`/`▫`. Cross-type = full bright bar; same-type = the existing thin line.
- **Ghost** all coils not in the focused pair (or not in `SelectedCoils`) — drop opacity via
  the coil material pass (`apply_color`, `coils.rs:255`), so the clash reads instantly.
- Read-through (negative depth bias) so it survives the translucent vessel, like the existing
  markers.

### Phase 7 — Tests

- **core:** `coil_pair_contacts` returns the same pairs as `interference().coil_coil`
  (refactor parity); `is_umbilic` true only for frame-carrying coils; severity bucketing at
  the band edges (gap = 0, = `COIL_COIL_NEAR_MM`, > it).
- **core:** a synthetic banana+umbilic 2-coil set → one cross-type pair correctly classified.
- **app:** Shift-click toggles `SelectedCoils` membership; plain click resets to single;
  clear empties it. `CoilPairView` scoping: `matrix(selected)` returns only intra-selection
  pairs; `contacts_of(id)` excludes self and orders cross-type first.
- **manual:** drop a banana design + coil1.txt/coil2.txt; confirm headline, inspector rows,
  matrix blocks, and the 3D bridge on a known overlapping pair.

## Validation Plan

- **Numeric parity:** assert the headline's "closest" equals the min over the cross-type
  subset of `coil_coil`, and that a forced-overlap fixture reports `✕` with `gap_mm == 0`.
- **Family correctness:** a coil set mixing both families yields exactly the expected
  cross-type pair count `n_banana * n_umbilic`.
- **Scope correctness:** with K coils selected, the matrix shows exactly `C(K,2)` cells
  populated (upper triangle), none outside the selection.
- **No regression:** existing geom/interference/parity golden suites stay green (Phase 0 is a
  behavior-preserving extract).

## Risks and Mitigations

- **Async report latency.** Coil-coil pairs need the swept report. *Mitigation:* Phase 0
  decouples coil-coil from vessel/shell so it can run as soon as coils load; show
  "computing…" otherwise. (A centerline preview is possible but only gives nearest-neighbor,
  not all-pairs, so not used for the matrix.)
- **Selection interaction collisions** (single vs multi vs double-click dolly). *Mitigation:*
  reserve Shift/Ctrl strictly for set-toggle; plain click keeps today's behavior.
- **Matrix blow-up** on large selections. *Mitigation:* family blocks + scroll + cross-type-
  only default; selections are user-curated and typically small.
- **`COIL_COIL_NEAR_MM` is a new knob.** *Mitigation:* derive a sensible default (5 mm, as
  hardware) and expose via `Params`/metadata; document it (not an unmade decision left to the
  reader).
- **Symmetric-data foot-gun:** `coil_coil` stores each pair once (i<j). *Mitigation:* the
  matrix mirrors for display from the single stored entry; no double counting in headlines.

## Completion Criteria

1. `coil_pair_contacts` extracted; `interference()` delegates; golden suites green.
2. `is_umbilic` + pair classification land with tests.
3. `SelectedCoils` multi-select with Shift/Ctrl toggle + quick-select actions.
4. Headline (A), selected-coil rows (B), and N×N matrix (C) render with the existing severity
   vocabulary; cross-type promoted, same-type visible.
5. 3D contact bridge draws for the focused pair with coil ghosting.
6. Manual drag-drop check on a banana+umbilic scene shows correct cross-type clashes.

## Open Questions

1. **Default near band** for coil-coil (`COIL_COIL_NEAR_MM`): 5 mm (hardware parity) vs a
   fraction of the bracket pitch — **and how it reconciles with the existing `cc_limit_mm`
   = 46.2 mm** that already drives the CoilCoil HUD dot (`interference_severity` /
   `dot_severity`). Three options: (a) reuse `cc_limit_mm` so the per-pair view matches the
   dot exactly (but 46 mm reads as a very loose "near" on the swept gap); (b) introduce the
   tighter 5 mm band for the per-pair view *and* retune the dot to match; (c) keep both with
   clearly distinct labels ("touching/near" per-pair vs the legacy dot). Proposing (b) so the
   instrument tells one story, pending confirmation.
2. **Matrix cell content:** severity dot only (compact) vs dot + inline mm (denser)? Proposing
   dot, mm on hover, mm always-on for the focused row/column.
3. **Same-design rule inside a family block:** show a thin separator between files, or ignore
   the file axis entirely? Proposing a faint separator, off by default.
4. **Should the bridge show all selected cross-type pairs at once**, or only the single
   focused pair? Proposing focused-only to avoid clutter, with the matrix as the overview.
