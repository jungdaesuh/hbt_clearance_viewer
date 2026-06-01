//! Cutaway clip plane (off / toroidal / equatorial). STUB — implemented in Wave 3.

use bevy::prelude::*;

/// Wave 3: an `ExtendedMaterial<StandardMaterial, ClipExt>` carrying a `plane: Vec4`
/// uniform; a WGSL fragment that imports the PBR fragment and `discard`s on the
/// cull side; one system writes the plane from `CutawayState` (mode + position),
/// mirroring the HTML `updateClip`. WebGL2-safe (plain fragment discard, no compute).
pub struct CutawayPlugin;

impl Plugin for CutawayPlugin {
    fn build(&self, _app: &mut App) {}
}
