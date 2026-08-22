//! Severity palette + glyphs — the ONE source of truth for clearance/hardware
//! severity colour and its redundant (non-colour) channel.
//!
//! Before this module the severity colours were defined three independent times
//! (`coils.rs` `STATUS_*`, `ui.rs` `OK/WARN/BAD`, `scene.rs`
//! `hardware_hit/near_color`) and severity was signalled by colour ALONE — a
//! colourblind reader could not tell OK from Hit. This consolidates to one
//! [`Severity`] enum carrying both a **colourblind-safe Okabe-Ito colour** and a
//! **glyph** (`✓`/`△`/`✕`), so every consumer renders the same colour AND a shape
//! cue. Colours are the canonical Okabe-Ito set (Okabe & Ito 2008), the de-facto
//! colourblind-safe qualitative palette:
//!
//! - OK   = bluish green `#009E73`
//! - Near = orange       `#E69F00`
//! - Hit  = vermillion   `#D55E00`
//!
//! Consumers pick whichever representation they need: `coils.rs` wants a packed
//! `0xRRGGBB` (it threads hex through the HTML-derived recolour path), `ui.rs` and
//! `scene.rs` want a `bevy::Color`. All three derive from the single hex constants
//! here, so a colour change is one edit.

/// A clearance / hardware-contact severity, with its colourblind-safe colour and
/// redundant glyph. The discriminant order is the worsening order (OK → Hit), so
/// it doubles as a severity rank where a numeric rank is convenient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Clear of any limit (green check).
    Ok,
    /// Within the near-miss band — caution (amber triangle).
    Near,
    /// Actual limit breach / overlap (vermillion cross).
    Hit,
}

/// Okabe-Ito bluish green — the OK colour. Packed `0xRRGGBB`.
const OK_HEX: u32 = 0x009E73;
/// Okabe-Ito orange — the Near colour. Packed `0xRRGGBB`.
const NEAR_HEX: u32 = 0xE69F00;
/// Okabe-Ito vermillion — the Hit colour. Packed `0xRRGGBB`.
const HIT_HEX: u32 = 0xD55E00;

/// Okabe-Ito sky blue — annotation seams (the `half1`/`half2` parting joint).
///
/// Deliberately *not* a [`Severity`] variant: a manufacturing seam is not a
/// clearance verdict, and giving it a rank in that enum would let it be compared
/// against — or mistaken for — one. It is also chosen well away from the three
/// severity colours so a seam can never read as a near-miss.
pub const SEAM_HEX: u32 = 0x56B4E9;

/// [`SEAM_HEX`] as a `bevy::Color`.
pub const fn seam_color() -> bevy::color::Color {
    bevy::color::Color::srgb_u8(
        ((SEAM_HEX >> 16) & 0xff) as u8,
        ((SEAM_HEX >> 8) & 0xff) as u8,
        (SEAM_HEX & 0xff) as u8,
    )
}

impl Severity {
    /// The severity colour as a packed `0xRRGGBB` sRGB hex (for `coils.rs`, which
    /// threads hex through the HTML-derived recolour path).
    pub const fn hex(self) -> u32 {
        match self {
            Severity::Ok => OK_HEX,
            Severity::Near => NEAR_HEX,
            Severity::Hit => HIT_HEX,
        }
    }

    /// The severity colour as a `bevy::Color` (for `ui.rs` / `scene.rs`). `const` so
    /// `ui.rs` can keep its `OK`/`WARN`/`BAD` as `const` items delegating here.
    pub const fn color(self) -> bevy::color::Color {
        let hex = self.hex();
        bevy::color::Color::srgb_u8(
            ((hex >> 16) & 0xff) as u8,
            ((hex >> 8) & 0xff) as u8,
            (hex & 0xff) as u8,
        )
    }

    /// The redundant (non-colour) channel: a glyph a colourblind reader can read.
    /// `✓` (OK), `△` (Near), `✕` (Hit). Placed beside HUD status dots and design
    /// badges so colour is never the sole severity signal.
    pub const fn glyph(self) -> &'static str {
        match self {
            Severity::Ok => "✓",
            Severity::Near => "△",
            Severity::Hit => "✕",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_distinguishes_every_severity() {
        // Each severity must map to a DISTINCT glyph — the whole point of the
        // redundant channel is that the three states are tellable apart without
        // colour. Assert pairwise inequality, not specific strings.
        assert_ne!(Severity::Ok.glyph(), Severity::Near.glyph());
        assert_ne!(Severity::Near.glyph(), Severity::Hit.glyph());
        assert_ne!(Severity::Ok.glyph(), Severity::Hit.glyph());
    }

    #[test]
    fn glyph_is_stable_per_severity() {
        // The mapping is fixed: OK→check, Near→triangle, Hit→cross. Pins the
        // contract the HUD/badges rely on so a reorder can't silently swap them.
        assert_eq!(Severity::Ok.glyph(), "✓");
        assert_eq!(Severity::Near.glyph(), "△");
        assert_eq!(Severity::Hit.glyph(), "✕");
    }

    #[test]
    fn hex_and_color_agree() {
        // `color()` must be exactly the `hex()` channels unpacked — the two
        // representations cannot drift, since consumers mix them on the same scene.
        for severity in [Severity::Ok, Severity::Near, Severity::Hit] {
            let hex = severity.hex();
            assert_eq!(
                severity.color(),
                bevy::color::Color::srgb_u8(
                    ((hex >> 16) & 0xff) as u8,
                    ((hex >> 8) & 0xff) as u8,
                    (hex & 0xff) as u8,
                )
            );
        }
    }

    #[test]
    fn severity_orders_ok_to_hit() {
        // The discriminant order is the worsening order, so `Ord` ranks severities.
        assert!(Severity::Ok < Severity::Near);
        assert!(Severity::Near < Severity::Hit);
    }

    #[test]
    fn okabe_ito_colors_are_the_canonical_set() {
        // Pin the Okabe-Ito hexes so a future tweak is a deliberate, reviewed edit
        // (these are slide-facing — see the module note + the report's Prof-Paul flag).
        assert_eq!(Severity::Ok.hex(), 0x009E73);
        assert_eq!(Severity::Near.hex(), 0xE69F00);
        assert_eq!(Severity::Hit.hex(), 0xD55E00);
    }
}
