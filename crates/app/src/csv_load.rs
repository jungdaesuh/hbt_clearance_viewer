//! CSV drag-drop / file-dialog load + recompute. STUB — implemented in Wave 3.

use bevy::prelude::*;

/// Wave 3: read `FileDragAndDrop::DroppedFile` (native) and an `rfd` "Load CSV"
/// button (native + wasm) → `hbt_clearance_core::parse_coil_csv` →
/// `Params::apply_meta` → swap the `AppParams`/`Coils`/`Clearance` resources →
/// emit `CoilsChanged` (rebuild + refit). On `NoCoils`, raise the warning banner.
pub struct CsvPlugin;

impl Plugin for CsvPlugin {
    fn build(&self, _app: &mut App) {}
}
