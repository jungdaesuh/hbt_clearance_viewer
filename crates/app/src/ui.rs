//! `bevy_ui` chrome: legend, HUD, cutaway panel, tool buttons. STUB — Wave 3.

use bevy::prelude::*;

/// Wave 3: a hand-rolled dark-glass widget kit (`checkbox_row`, `segmented`,
/// `slider`, `dropdown`, `tooltip`) driving the per-group toggles, vessel-α
/// slider, Filament/As-built + ±pair/Clearance segmented controls, cutaway
/// dropdown + slider, spin/reset buttons, and a HUD bound to `Clearance` with
/// red/amber/green status dots (plus the TF>80 kA and stale-run banners).
pub struct UiPlugin;

impl Plugin for UiPlugin {
    fn build(&self, _app: &mut App) {}
}
