//! The app's clip-capable machine/coil material.
//!
//! Every machine structure and (Wave-3) coil mesh is rendered with [`ClipMaterial`]
//! — a `StandardMaterial` extended by [`ClipExt`], which adds one world-space cut
//! plane the cutaway feature toggles. When the plane is disabled the look is
//! byte-for-byte the base `StandardMaterial` (the WGSL only `discard`s when the
//! `enabled` flag is set), so the default scene is unchanged. The cut math is
//! written into the asset by [`crate::cutaway`]; the discard happens in
//! `assets/shaders/clip.wgsl`, grounded in Bevy 0.18's own `pbr.wgsl` forward
//! fragment so lit shading + alpha are preserved exactly.

use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;

/// World-space cut plane carried by every [`ClipMaterial`].
///
/// `ClipUniform` is a clean std140 `ShaderType` (two `Vec4`s, 32 bytes, no implicit
/// padding) so it maps 1:1 to the WGSL `ClipUniform` struct and is WebGL2-safe.
/// A fragment is culled when `params.x > 0.5` and it lies on the positive side of
/// the plane, i.e. `dot(world_pos, plane.xyz) + plane.w > 0`.
#[derive(ShaderType, Debug, Clone, Copy, Default)]
pub struct ClipUniform {
    /// `xyz` = world-space cut-plane normal; `w` = plane constant (the signed
    /// offset, so the plane is `dot(p, normal) + w = 0`).
    pub plane: Vec4,
    /// `x` = enabled (0 = off, 1 = on); `yzw` reserved/padding (keeps the struct a
    /// single 16-byte-aligned block for WebGL2).
    pub params: Vec4,
}

/// `StandardMaterial` extension adding one toggleable world-space cut plane.
///
/// Binding index 100 leaves slots 0–99 to `StandardMaterial` (no clash), matching
/// the Bevy 0.18 `extended_material` example convention.
#[derive(Asset, AsBindGroup, TypePath, Clone, Default)]
pub struct ClipExt {
    #[uniform(100)]
    pub clip: ClipUniform,
}

impl MaterialExtension for ClipExt {
    /// Forward fragment only — the cutaway clip lives in the lit forward pass, not in
    /// the shadow/prepass. KNOWN LIMIT (accepted, not a bug): since Phase-4 enabled
    /// key-light shadows (`lib.rs:setup_lighting`), clipped (cutaway) geometry still
    /// casts its FULL, un-clipped shadow — the depth/shadow prepass never runs this
    /// discard. A prepass clip variant would fix it but is out of scope (stretch);
    /// the artifact is tolerable because the cutaway is an inspection aid, not a
    /// render-accurate section. If it ever dominates, override the prepass fragment
    /// here too.
    fn fragment_shader() -> ShaderRef {
        "shaders/clip.wgsl".into()
    }
}

/// The app-wide machine/coil material: a `StandardMaterial` with the clip plane.
pub type ClipMaterial = ExtendedMaterial<StandardMaterial, ClipExt>;

/// Wrap a `StandardMaterial` in a [`ClipMaterial`] with the clip plane disabled,
/// so the rendered look is identical to the bare base until the cutaway turns it on.
pub fn clip_material(base: StandardMaterial) -> ClipMaterial {
    ClipMaterial {
        base,
        extension: ClipExt::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_material_defaults_disabled() {
        // A wrapped material must start with the plane off (enabled == 0), so the
        // scene looks exactly like the base StandardMaterial until the cutaway runs.
        let mat = clip_material(StandardMaterial::default());
        assert_eq!(mat.extension.clip.params.x, 0.0);
    }

    #[test]
    fn clip_material_preserves_base_color() {
        let base = StandardMaterial {
            base_color: Color::srgb(0.1, 0.2, 0.3),
            ..default()
        };
        let mat = clip_material(base.clone());
        assert_eq!(mat.base.base_color, base.base_color);
    }
}
