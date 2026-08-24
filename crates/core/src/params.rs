use serde::Deserialize;

/// Which cross-section shape a banana coil is swept and audited at.
///
/// Size and shape are separate decisions. `bracket_w_mm`/`bracket_d_mm` say how
/// big the section is; this says what it looks like. Keeping them apart is what
/// lets an artifact declare a section the viewer has never measured (and get an
/// honest rectangle at that size) without the viewer quietly dressing it in a
/// shape that belongs to a different piece of hardware.
///
/// Deserialized through [`SectionShape::parse`] rather than by deriving
/// `Deserialize`, so there is exactly one accepted vocabulary. The derive would
/// have introduced a second: serde renames the measured variant
/// `measured_step52mm`, while every hand-written path — CSV metadata and
/// [`crate::render_artifact::RenderHardwareContract::section_shape`], which
/// [`crate::render_artifact::step_52mm_hardware_contract`] emits — spells it
/// `measured_step_52mm`. The two spellings were disjoint, so a `Params` JSON
/// written with the spelling the contract path emits failed to deserialize.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SectionShape {
    /// The parametric outline: a `bracket_w_mm × bracket_d_mm` rectangle, hollowed
    /// to a U-channel for the clearance envelope. Carries no information beyond
    /// its two dimensions, and is therefore the honest choice for any section
    /// whose real outline is unknown.
    #[default]
    Parametric,
    /// The section measured from the corrected 52 mm customer sweep: the stepped
    /// U-channel outline with its fillets, varying by arc length so the outboard
    /// boss appears where it was measured. See [`crate::step_shape`].
    ///
    /// Meaningful only at the size it was measured at; the shape is not rescaled
    /// to a different `bracket_w_mm`/`bracket_d_mm`, because a scaled fillet or a
    /// scaled boss is an invention, not a measurement.
    MeasuredStep52mm,
}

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
    /// Radial displacement of the section centre from the centerline, mm,
    /// positive outboard. `0.0` (the default) is a section centred on the
    /// centerline and reproduces the historical symmetric sweep bit-for-bit.
    ///
    /// Exists because a real customer sweep need not be centred: the corrected
    /// 52 mm STEP carries a one-sided radially-outboard boss. This displaces the
    /// swept solid; it does NOT change `bracket_d_mm`, which stays the single
    /// source of truth for total radial depth and for the analytic scalars in
    /// `clearance.rs`.
    #[serde(default)]
    pub bracket_d_offset_mm: f64,
    /// The outline a banana coil is swept and audited at.
    ///
    /// Defaults to [`SectionShape::Parametric`] so every historical `Params`
    /// (Type KK, and any artifact that states its own bracket size) keeps the
    /// rectangle it has always had. The contract-less raw-Boozer path opts into
    /// the measured shape through [`crate::render_artifact::step_52mm_hardware_contract`].
    #[serde(default)]
    pub section_shape: SectionShape,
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
    /// Coil↔coil minimum-**centerline**-distance contract, mm.
    ///
    /// Compared against the analytic `ClearanceReport::cc_min`, which measures
    /// centerline-to-centerline. Its magnitude is therefore of order the
    /// bracket width (the canonical 46.2 sits just above the 46.1772 mm Type KK
    /// pack, i.e. "the packs do not touch"). It is NOT a surface gap and must
    /// never be compared against one — see [`Params::cc_surface_limit_mm`].
    pub cc_limit_mm: f64,
    /// Coil↔coil minimum **metal-to-metal surface gap** contract, mm.
    ///
    /// The machine's real clearance spec, compared against the swept-solid
    /// `InterferenceReport::cc_min_mm`. Distinct from [`Params::cc_limit_mm`]
    /// because the two measure different things: centerline distance is ~46 mm
    /// while the surface gap it implies is ~2 mm. Judging the surface gap by
    /// the centerline threshold made every real design read "near" and no
    /// design able to read "ok" — the spec was effectively unchecked.
    ///
    /// Defaults to the 2 mm the HBT-EP banana campaign is repaired against
    /// (`o32_a0p142_52mm_2mm_clearance_repair`). `serde(default)` so params
    /// files written before this field existed load unchanged.
    #[serde(default = "default_cc_surface_limit_mm")]
    pub cc_surface_limit_mm: f64,
    /// Coil↔plasma minimum-gap contract, mm.
    pub coil_plasma_limit_mm: f64,

    /// TF coil current, kA, when supplied by CSV metadata (`#tf_current_kA`).
    /// `None` for the canonical default. The >80 kA hardware-limit warning is a
    /// presentation concern and belongs to the app layer, not here.
    #[serde(rename = "tf_kA", default)]
    pub tf_ka: Option<f64>,
}

/// The machine's coil↔coil metal-to-metal clearance spec, mm — the figure the
/// 52 mm campaign repairs against, and the default for
/// [`Params::cc_surface_limit_mm`].
pub const DEFAULT_CC_SURFACE_LIMIT_MM: f64 = 2.0;

fn default_cc_surface_limit_mm() -> f64 {
    DEFAULT_CC_SURFACE_LIMIT_MM
}

/// Run-of-path tangential width of the corrected 52 mm customer sweep, mm.
///
/// Measured from `smoothed_id_r00p906_a0p145_trunc32_surfsearch_b6_s3_r0p9060_\
/// a0p145__909_910_coil1_sweep.step` (sha256 `c9794e82…`) at 775 stations:
/// constant across 723 of them with std 0.0057 mm. The same procedure recovers
/// the known 46.1772 x 16.256 mm calibration sweep to <6e-11 mm, so the
/// instrument is calibrated, not assumed.
///
/// Receipt: autoresearch `campaigns/o32_a0p142_52mm_2mm_clearance_repair_2026-08-21/`
/// `phi_edit/envelope/ENVELOPE_TRUTH.json`, key `ANSWER.run_of_path_pair_width_x_depth_mm`.
pub const STEP_52MM_WIDTH_MM: f64 = 52.5564;

/// Run-of-path radial depth of that same sweep, mm (std 0.0017 mm over 723
/// stations; section centre on the centerline to 0.001 mm rms, hence no offset).
///
/// NOT represented by this constant: the one-sided radially-outboard boss at
/// stations 767–831, where depth reaches 18.161 mm (envelope v_max +11.6205 mm).
/// A constant section cannot carry a feature that exists on 52 of 775 stations;
/// modelling it needs a station-dependent profile.
pub const STEP_52MM_DEPTH_MM: f64 = 13.0821;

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
            bracket_d_offset_mm: 0.0,
            section_shape: SectionShape::Parametric,
            umb_jacket_w_mm: None,
            umb_jacket_d_mm: None,
            cable_d_mm: 10.0,
            cc_limit_mm: 46.2,
            cc_surface_limit_mm: DEFAULT_CC_SURFACE_LIMIT_MM,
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
    /// as a FINITE number is left unchanged — unlike the viewer, which would
    /// overwrite the field with the raw string; silently corrupting a length is
    /// never the intended outcome of a malformed header.
    ///
    /// `"nan"` and `"inf"` parse successfully as `f64`, so the finiteness test is
    /// what actually enforces that policy — the same rule
    /// [`crate::parse_coil_csv`] already applies to centerline coordinates. A NaN
    /// length is not merely a wrong number: it makes `Params` compare unequal to
    /// itself, and the viewer's display pipeline decides what to re-sweep by
    /// comparing the params a mesh was built from against the ones now asked for.
    pub fn apply_meta<'a, I>(&mut self, meta: I)
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        fn set_num(target: &mut f64, value: &str) {
            if let Ok(n) = value.trim().parse::<f64>() {
                if n.is_finite() {
                    *target = n;
                }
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
                "bracket_depth_offset_mm" => set_num(&mut self.bracket_d_offset_mm, value),
                "cc_surface_limit_mm" => set_num(&mut self.cc_surface_limit_mm, value),
                "section_shape" => {
                    if let Some(shape) = SectionShape::parse(value) {
                        self.section_shape = shape;
                    }
                }
                "tf_current_ka" => self.tf_ka = value.trim().parse().ok(),
                "run_id" => self.run_id = value.trim().to_string(),
                _ => {}
            }
        }
    }
}

impl SectionShape {
    /// The single accepted vocabulary, case-insensitive. `None` for an
    /// unrecognised value, which callers treat as "leave unchanged" rather than
    /// silently falling back to a shape the file did not ask for.
    ///
    /// Every path that turns a string into a `SectionShape` goes through here,
    /// including `Deserialize` — see the note on the enum for why the derive was
    /// removed.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "parametric" | "rect" | "rectangle" => Some(Self::Parametric),
            "measured_step_52mm" | "measured_step52mm" | "measured" | "step52mm" => {
                Some(Self::MeasuredStep52mm)
            }
            _ => None,
        }
    }

    /// The canonical spelling, and the one written back out by
    /// [`crate::render_artifact::step_52mm_hardware_contract`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Parametric => "parametric",
            Self::MeasuredStep52mm => "measured_step_52mm",
        }
    }
}

impl<'de> Deserialize<'de> for SectionShape {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "unknown section shape {raw:?}; expected \"parametric\" or \"measured_step_52mm\""
            ))
        })
    }
}
