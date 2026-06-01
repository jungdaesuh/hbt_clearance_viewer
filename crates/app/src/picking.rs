//! Hover picking → part / per-coil tooltip. STUB — implemented in Wave 3.

use bevy::prelude::*;

/// Wave 3: attach `Pickable` to machine + coil entities and an `On<Pointer<Over>>`
/// observer that reads the entity's `PartLabel` / `CoilTag` (+ per-coil `cc` /
/// as-built) and writes a cursor-tracking `bevy_ui` tooltip, replacing the HTML
/// `THREE.Raycaster` hover.
pub struct PickingPlugin;

impl Plugin for PickingPlugin {
    fn build(&self, _app: &mut App) {}
}
