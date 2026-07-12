use serde::Deserialize;

/// Physical parameters of the machine and the coil hardware contract.
///
/// Field names mirror the viewer's `PARAMS` keys. Lengths `*_r0` / `*_a` are in
/// metres; bracket, cable, and limit sizes are in millimetres. The `_R0`
/// capitalisation in the JSON contract is preserved via `serde(rename)` so the
/// Rust fields stay idiomatic snake_case.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Params {
    /// Length unit tag carried by the data (always `"m"` in practice).
    pub units: String,
    /// Free-text run identifier shown in the HUD; used by no computation.
    pub run_id: String,

    /// Vacuum-vessel torus major radius, m.
    #[serde(rename = "vessel_R0")]
    pub vessel_r0: f64,
    /// Vacuum-vessel torus minor radius, m.
    pub vessel_a: f64,
    /// Conducting-shell torus major radius, m.
    #[serde(rename = "shell_R0")]
    pub shell_r0: f64,
    /// Conducting-shell torus minor radius, m (circular-plasma proxy).
    pub shell_a: f64,
    /// Coil winding-surface major radius, m.
    #[serde(rename = "winding_R0")]
    pub winding_r0: f64,
    /// Coil winding-surface minor radius, m.
    pub winding_a: f64,

    /// U-channel frame outer width (tangential), mm; subtracted in the worst-case
    /// as-built coil↔coil gap.
    pub bracket_w_mm: f64,
    /// U-channel frame outer depth (radial), mm; compared against coil↔wall room.
    pub bracket_d_mm: f64,
    /// Optional override of the umbilic jacket outer width (tangential), mm.
    /// `None` = the as-built Type KK jacket width (1.086 in / 27.5844 mm). Set
    /// only by what-if audits (e.g. a re-laid slim jacket); the clearance engine
    /// resolves the umbilic envelope through this in `coil_outer_half_extents`.
    #[serde(default)]
    pub umb_jacket_w_mm: Option<f64>,
    /// Optional override of the umbilic jacket outer depth (radial), mm.
    /// `None` = the as-built Type KK jacket depth (0.640 in / 16.256 mm).
    #[serde(default)]
    pub umb_jacket_d_mm: Option<f64>,
    /// Conductor cable diameter, mm.
    pub cable_d_mm: f64,
    /// Coil↔coil minimum-gap contract, mm.
    pub cc_limit_mm: f64,
    /// Coil↔plasma minimum-gap contract, mm.
    pub coil_plasma_limit_mm: f64,

    /// TF coil current, kA, when supplied by CSV metadata (`#tf_current_kA`).
    /// `None` for the canonical default. The >80 kA hardware-limit warning is a
    /// presentation concern and belongs to the app layer, not here.
    #[serde(rename = "tf_kA", default)]
    pub tf_ka: Option<f64>,
}

impl Default for Params {
    /// The canonical Type KK HBT-EP banana-coil contract values. CSV metadata
    /// overlays these via [`Params::apply_meta`].
    fn default() -> Self {
        Self {
            units: "m".to_string(),
            run_id: "default".to_string(),
            vessel_r0: 0.976,
            vessel_a: 0.222,
            shell_r0: 0.92,
            shell_a: 0.15,
            winding_r0: 0.903,
            winding_a: 0.142,
            bracket_w_mm: 46.1772,
            bracket_d_mm: 16.256,
            umb_jacket_w_mm: None,
            umb_jacket_d_mm: None,
            cable_d_mm: 10.0,
            cc_limit_mm: 46.2,
            coil_plasma_limit_mm: 10.0,
            tf_ka: None,
        }
    }
}

impl Params {
    /// Overlay CSV `#key: value` metadata onto these params, mirroring the
    /// viewer's `applyMeta` key map (keys matched case-insensitively).
    ///
    /// Unknown keys are ignored. A numeric parameter whose value does not parse
    /// as a number is left unchanged — unlike the viewer, which would overwrite
    /// the field with the raw string; silently corrupting a length is never the
    /// intended outcome of a malformed header.
    pub fn apply_meta<'a, I>(&mut self, meta: I)
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        fn set_num(target: &mut f64, value: &str) {
            if let Ok(n) = value.trim().parse() {
                *target = n;
            }
        }
        for (key, value) in meta {
            match key.trim().to_ascii_lowercase().as_str() {
                "winding_surface_a_m" => set_num(&mut self.winding_a, value),
                "winding_surface_r0_m" => set_num(&mut self.winding_r0, value),
                "vessel_a_m" => set_num(&mut self.vessel_a, value),
                "vessel_r0_m" => set_num(&mut self.vessel_r0, value),
                "shell_a_m" => set_num(&mut self.shell_a, value),
                "shell_r0_m" => set_num(&mut self.shell_r0, value),
                "bracket_width_mm" => set_num(&mut self.bracket_w_mm, value),
                "bracket_depth_mm" => set_num(&mut self.bracket_d_mm, value),
                "tf_current_ka" => self.tf_ka = value.trim().parse().ok(),
                "run_id" => self.run_id = value.trim().to_string(),
                _ => {}
            }
        }
    }
}
