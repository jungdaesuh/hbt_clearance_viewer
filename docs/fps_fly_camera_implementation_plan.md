# FPS fly-camera mode — implementation plan

> Status: APPROVED (JD, 2026-06-11) — scheme: **C-toggle + pointer lock**, plan + implement in one session.
> Follows the conventions of `viewer_navigation_ux_implementation_plan.md` (decision log, phases, gates).

## Goal

A toggleable first-person fly mode for inspecting the machine from inside: press
`C` to lock the pointer and fly (mouse = look, `WASD` + `Q`/`E` move, `Shift`
sprint, wheel = speed), `Esc`/`C` exits back to the CAD camera (`bevy_editor_cam`)
exactly where you left it. The CAD camera remains the default and is untouched in
behavior when fly mode is off.

## Decision log

| # | Decision | Rationale |
|---|----------|-----------|
| 1 | **Activation: `C` toggle + pointer lock; `Esc`/`C` exit; `R` exits AND resets** | User-chosen (vs hold-RMB). True FPS feel; `R` stays the universal escape hatch. |
| 2 | **All fly code lives in `camera.rs`** (no new module) | `camera.rs` is the one module allowed to know `EditorCam`; the mode handoff must write `current_motion`/`last_anchor_depth`. A separate `fly.rs` would leak that knowledge across a module boundary for zero gain (~250 lines added). |
| 3 | **Mode SSOT: `CameraMode { Cad, Fly }` resource** (pub(crate), in `camera.rs`) | One flag consumed by the gate, the CAD input system, the key handler, spin, and the UI badge. No second copy of the state anywhere. |
| 4 | **Look is transform-derived (stateless)**: each frame read yaw/pitch from the camera `Transform`, add mouse delta, clamp pitch ±88°, rebuild with roll = 0 | No shadow yaw/pitch resource to drift out of sync; external teleports (`F` focus, `[`/`]` violation stepping) compose for free; horizon can never roll. |
| 5 | **Speed scales with the machine**: `FlySpeed` defaults to `CameraFit.radius` m/s; wheel multiplies ×1.15 per notch, clamped to `[0.01, 20] × radius`; `Shift` = ×4 | Absolute m/s constants would be wrong for any other model; the fit radius is already the live size SSOT. |
| 6 | **Cursor: `CursorOptions` component on the primary window** — enter: `grab_mode = Locked`, `visible = false`; exit: `None`, `true` | Bevy 0.18 API (verified in bevy_window 0.18.1 source). macOS supports `Locked`; X11 auto-falls-back to `Confined`. |
| 7 | **Window focus loss exits fly mode** | A locked, hidden cursor with no way to click is a trap if the app loses focus while flying (cmd-tab). Auto-exit is correct behavior, not defensive coding. |
| 8 | **EditorCam handoff**: enter = `current_motion = Stationary` (kill momentum) + spin off; exit = reseat `last_anchor_depth = -(distance to CameraFocus)` + `Stationary` | Same reseat contract `place_camera` already uses, so the first orbit after exiting pivots sensibly. |
| 9 | **`Space`(spin) and `L`(load dialog) inert during fly; `F`, `[`, `]`, and `H`(help) stay live** | Spin fighting fly translation is nonsense; a native file dialog over a locked cursor is a trap. Focus-teleports compose with stateless look (#4) and are useful while flying; the help overlay is exactly where a lost user finds "Esc exits". |
| 10 | **UI: "FLY (Esc to exit)" badge + Controls-overlay section; no extra button** | Pointer is locked, so in-fly UI is unreachable anyway; the `?` overlay documents the key. KISS. |

## Non-goals (YAGNI)

- No collision with geometry (inspection tool — flying through parts is the point).
- No gamepad, no momentum/inertia on fly movement, no FOV change while sprinting.
- No hold-RMB momentary fly (user picked toggle mode).

## Phases

### Phase 1 — mode core (camera.rs)
- [x] `CameraMode { #[default] Cad, Fly }` resource + `FlySpeed(f32)` resource.
- [x] `fly_mode_toggle` system (Update, before motion): `C` toggles; `Esc` exits;
      window-focus-lost exits. Enter: lock+hide cursor, stop EditorCam momentum,
      spin off, seed `FlySpeed` from `CameraFit` if unset. Exit: release cursor,
      reseat `last_anchor_depth`, `Stationary`.
- [x] `R` in fly mode: exit fly, then send `CameraCommand::Reset` (one frame, no
      double-handling — `camera_key_input` is Cad-only, the fly handler owns `R`
      while flying).

### Phase 2 — fly motion (camera.rs)
- [x] `fly_look`: `AccumulatedMouseMotion` → yaw/pitch delta (≈0.0025 rad/px),
      derive-clamp-rebuild per decision #4.
- [x] `fly_move`: `WASD` planar (camera-relative, projected to the horizontal by
      using the camera's yaw frame), `Q`/`E` world down/up, `Shift` ×4,
      time-based (`delta_secs`).
- [x] `fly_speed_wheel`: wheel notches scale `FlySpeed` (decision #5).

### Phase 3 — mode-aware gating (camera.rs)
- [x] `gate_camera_over_ui`: `enabled = !over_ui && mode == Cad` (EditorCam fully
      off while flying).
- [x] `viewer_camera_inputs` + `camera_key_input` + `apply_spin`: early-return
      unless `Cad`.

### Phase 4 — UI (ui.rs)
- [x] Top-center "FLY — Esc to exit" badge, visible iff `CameraMode::Fly`
      (change-gated, consistent with the HUD gating work).
- [x] Controls overlay: fly-mode key section.

### Phase 5 — tests + gates
- [x] Pure tests: yaw/pitch roundtrip + pitch clamp; key-set → local direction
      mapping; speed-wheel clamp.
- [x] App tests: `C` toggles mode + locks/hides cursor + disables EditorCam
      motion; `Esc` restores everything; WASD translates along look direction in
      fly and not in Cad; focus-loss exits.
- [x] Gates: `cargo fmt --check`, `clippy --workspace --all-targets -- -D warnings`,
      `cargo test --workspace`, headless smoke boot.

## Open items for manual QA (only humans can judge)

- Mouselook sensitivity + speed defaults feel on macOS trackpad vs mouse.
- Entry-frame look jump: mouse travel accumulated in the toggle frame (before the
  OS applies the pointer lock) feeds the first `fly_look`. Accepted as OS-timing
  behavior (typically sub-pixel); revisit only if it's visible in practice.
- wasm: browser pointer-lock requires a user gesture — verify a keydown qualifies
  (Chrome: yes per spec engagement rules); gated until the wasm harness exists.
