//! Coil tube + as-built U-channel rendering. STUB — implemented in Wave 3.

use bevy::prelude::*;

/// Wave 3: spawn one `CoilTag{Tube}` + one `CoilTag{Frame}` entity per coil from
/// `hbt_clearance_core::geom::{tube, u_channel}`, parented under `MachineRoot`;
/// recolour by `ColorMode` (±pair / clearance) on `CoilsChanged`; show frames only
/// in `ViewMode::AsBuilt`; rebuild the worst-pair callout from `report.cc_loc`.
pub struct CoilsPlugin;

impl Plugin for CoilsPlugin {
    fn build(&self, _app: &mut App) {}
}
