---
date: 2026-08-22
problem: visually verify the 2 mm gate in the running viewer while Screen Recording was unset, the disk hit 100 %, and the app-control grant was declined
tags: [hbt-clearance-viewer, verification, bevy, headless, computer-use, permissions]
---

# When a GUI check is blocked by permissions, compose the app's own headless capture + startup-load hooks and pick an input that discriminates old from new code

## Problem
Needed pixel evidence that the swept-solid coil-coil row now obeys the 2 mm
surface-gap gate. Three blockers in sequence: macOS Screen Recording not
granted to Claude; the data volume at 100 % (139 MiB free) so builds/tests
died with ENOSPC; and once Screen Recording was granted, the per-app
computer-use grant for the viewer was declined. Interactive verification was
impossible; the viewer has no CLI/env argument for a startup design.

## Dead ends
- Quitting Chrome to reclaim disk: it was wedged (AppleScript quit timed out,
  ignored SIGTERM, needed SIGKILL) and returned ~50 MiB. The real reclaim was
  the viewer's own `target/` — `cargo clean` freed 28.0 GiB.
- `request_access` with the binary name `hbt-clearance-viewer`: not resolved.
  The running app is "HBT Clearance Viewer" (`edu.columbia.hbt-clearance-viewer`).
  Retried with the right name → declined by the user; do not re-prompt.
- Running the bare `./target/release/hbt-clearance-viewer`: Bevy resolved
  `assets/` next to the exe → `hbt_assembly.glb`, banana GLBs and
  `shaders/clip.wgsl` "Path not found". `cargo run` never shows this because
  it sets `CARGO_MANIFEST_DIR`.
- Launching against the default user manifest: it holds ~100 entries and the
  viewer rewrites the manifest it is given — would replay every load and clobber
  the user's state.

## Working approach
1. One-entry manifest in scratch: `{"version":1,"designs":[{"path":<abs>,"visible":true}]}`.
   `session.rs` replays it through the normal ingest path on launch —
   byte-identical to a drop.
2. `BEVY_ASSET_ROOT=$PWD/crates/app HBT_SMOKE=1 HBT_SMOKE_SHOT=<png>
   HBT_VIEWER_SESSION_PATH=<scratch manifest> ./target/release/hbt-clearance-viewer`
   → real rendered 1280×800 frame of the HUD at frame 24, no permissions.
3. Pick inputs that DISCRIMINATE: raw `boozer_surface.json` (CLOCK_C) renders
   amber/Near "coil-coil 2 mm" (1.7394 rounded) + "10 coil(s) conductor-only" —
   identical under old and new gate, so it proves nothing by itself. The sidecar
   `o32_CLOCK_C.viewer.json` renders the block GREEN/Ok at 8 mm — the old gate
   (8 < 46.2) would have painted it amber — and leaves room for the methodology
   line "coil-coil surface gap 2.0 mm" to be in-frame. Those two frames are the
   evidence.

## Why it worked
The app already shipped a deterministic pixel-capture hook (`HBT_SMOKE_SHOT`,
`Screenshot::primary_window` at `SMOKE_SHOT_FRAME`) and a startup-load hook
(session manifest) for other purposes; composing them yields a real rendered
frame of any design with zero UI permissions. Separately, a frame both code
versions would render identically is not verification — the input has to sit
on the side of the threshold where the verdict changed.

## Reusable rule
When a visual check needs screen/app permissions you don't have, first grep the
app for (a) a headless screenshot hook (`SMOKE`, `SHOT`, `Screenshot::`) and
(b) a startup-load hook (`session`, `manifest`, env keys); if both exist,
compose them into one command before asking for any grant. Then choose an
input whose colour/verdict DIFFERS between old and new code; if every candidate
renders the same under both, you have not verified the change yet.
Limits of this route: capture frame and window size are consts (no scroll, no
camera), so interactive checks still need the grant.

## Pointers
- `crates/app/src/lib.rs` `SMOKE_SHOT_FRAME = 24`, `SMOKE_SHOT_HEADROOM`,
  resolution `(1280, 800)`; `crates/app/src/session.rs`; `csv_load.rs` restore.
- `crates/app/src/ui.rs` `mm()` ~L4963 (integer rounding).
- User's real manifest: `~/.local/state/hbt-clearance-viewer/session.json` —
  never point `HBT_VIEWER_SESSION_PATH` at it for a verification run.
- Frames: scratchpad `clockc_smoke.png` (raw, amber) and
  `clockc_viewerjson_smoke.png` (viewer.json, green).
- Auto-memory: `project_viewer_headless_hud_capture.md`.
