//! Viewer-owned render artifact for preconverted surface/design outputs.
//!
//! The clearance viewer intentionally keeps domain-specific formats behind a
//! stable JSON boundary. Raw BoozerSurface files are domain artifacts with
//! Python-side contracts, compatibility loaders, and lineage rules; EQDSK files
//! are equilibrium artifacts with a separate LCFS extraction contract. This
//! module accepts only the small viewer-owned shape emitted by converters:
//! metre-frame centerlines, optional display meshes, optional flux-surface
//! meshes, and source provenance.

use crate::params::{SectionShape, STEP_52MM_DEPTH_MM, STEP_52MM_WIDTH_MM};
use crate::{Coil, CoilSet, Frame, Mesh, Params, Point, UmbilicSection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;

/// Stable artifact type marker required at the JSON top level.
pub const ARTIFACT_TYPE: &str = "hbt_clearance_boozer_render_artifact";
/// Current viewer artifact schema version.
pub const SCHEMA_VERSION: u32 = 1;
/// Only metre-frame Simsopt XYZ coordinates are accepted.
pub const COORDINATE_FRAME: &str = "simsopt_xyz_m";
const EQDSK_CONTRACT_FAMILY: &str = "hbt_ep_eqdsk_equilibrium";
const EQDSK_SOURCE_OBJECT_CLASS: &str = "EQDSKLCFS";
const EQDSK_CONVERSION_MODE: &str = "flux_surface_only";

/// Parsed, validated viewer render artifact.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct BoozerRenderArtifact {
    pub artifact_type: String,
    pub schema_version: u32,
    pub source: BoozerRenderSource,
    pub units: String,
    pub coordinate_frame: String,
    #[serde(default)]
    pub winding_surface: Option<WindingSurface>,
    #[serde(default)]
    pub hardware_contract: Option<RenderHardwareContract>,
    #[serde(rename = "tf_current_kA", default)]
    pub tf_current_ka: Option<f64>,
    pub coils: Vec<RenderedCoil>,
    #[serde(default)]
    pub generated_meshes: Vec<RenderedMesh>,
    #[serde(default)]
    pub flux_surfaces: Vec<FluxSurfaceMesh>,
    #[serde(default)]
    pub validation: Option<RenderValidationMetrics>,
}

impl BoozerRenderArtifact {
    /// Convert validated centerlines into the clearance engine's coil set.
    pub fn to_coil_set(&self) -> CoilSet {
        CoilSet::from_coils(
            self.coils
                .iter()
                .map(|coil| Coil {
                    id: coil.id.clone(),
                    points: coil.points.clone(),
                    frames: coil.frames.clone(),
                    section: coil.section,
                })
                .collect(),
        )
    }

    /// Build params for this artifact by overlaying artifact-owned metadata on
    /// the canonical defaults. CSV metadata loading keeps its historical
    /// incremental behavior; artifacts are self-contained and do not inherit a
    /// prior file's winding/current metadata.
    pub fn to_params(&self) -> Params {
        let mut params = Params {
            units: self.units.clone(),
            run_id: self.source.display_name.clone(),
            ..Params::default()
        };
        if let Some(winding) = &self.winding_surface {
            params.winding_r0 = winding.r0_m;
            params.winding_a = winding.a_m;
        }
        if let Some(contract) = &self.hardware_contract {
            params.bracket_w_mm = contract.bracket_width_mm;
            params.bracket_d_mm = contract.bracket_depth_mm;
            params.bracket_d_offset_mm = contract.bracket_depth_offset_mm;
            params.section_shape = contract.resolved_section_shape();
        }
        params.tf_ka = self.tf_current_ka;
        params
    }

    pub fn mesh_triangle_count(&self) -> usize {
        self.generated_meshes
            .iter()
            .map(|mesh| mesh.indices.len() / 3)
            .sum()
    }

    pub fn flux_surface_triangle_count(&self) -> usize {
        self.flux_surfaces
            .iter()
            .map(|mesh| mesh.indices.len() / 3)
            .sum()
    }
}

/// Provenance and contract summary from the producer/converter.
// `PartialEq` only (not `Eq`): `retention_worst` is an `f64`, matching the
// `PartialEq`-only convention of every other f64-bearing struct here (e.g.
// `RenderValidationMetrics`) and the containing `BoozerRenderArtifact`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct BoozerRenderSource {
    pub display_name: String,
    pub source_sha256: String,
    pub contract_family: String,
    pub source_object_class: String,
    pub conversion_mode: String,
    /// Optional typed capability for render-only mounting geometry.
    #[serde(default)]
    pub mounting_layout: Option<String>,
    /// Worst-directed mounting-tolerance confinement-retention fraction (0..=1;
    /// 1.0 = fully retained across the certified perturbation battery). A
    /// precomputed static physics metric bundled by the producer — NOT a live or
    /// clearance-responsive quantity. `None` when the producer emits no retention.
    #[serde(default)]
    pub retention_worst: Option<f64>,
    /// Per-coil vacuum-only net electromagnetic loads, one entry per banana coil,
    /// bundled by the force-map producer for the mounting-examination overlay. A
    /// precomputed static physics quantity — NOT live or clearance-responsive.
    /// `None` when the producer emits no force map.
    #[serde(default)]
    pub forces: Option<Vec<CoilForce>>,
    #[serde(default)]
    pub source_commit: Option<String>,
    #[serde(default)]
    pub source_repo: Option<String>,
    #[serde(default)]
    pub vacuum_lineage_ok: bool,
    #[serde(default)]
    pub finite_current_lineage_ok: bool,
    #[serde(default)]
    pub promotion_eligible: bool,
}

/// Contract value proving that a producer emitted the canonical ten-banana
/// tip-mounting topology consumed by the viewer's mounting overlay.
pub const BANANA_TIP_MOUNTING_LAYOUT: &str = "hbt_ep_banana_tip_v1";
pub const BANANA_TIP_MOUNTING_LAYOUT_META_KEY: &str = "mounting_layout";

/// The number of banana coils the tip-mounting topology (and its bundled force
/// map) is defined for — the single source of truth shared by the core schema
/// validation and the viewer's mounting-strut and force-arrow overlays.
pub const BANANA_TIP_MOUNTING_COIL_COUNT: usize = 10;

/// One banana coil's net electromagnetic load, bundled by the force-map producer.
/// `net_force_n` is the vacuum-only net force in newtons, in the same Z-up metre
/// frame as the coil centerlines ([`RenderedCoil`]/`Coil::points`).
///
/// CONTRACT — `coil` is the canonical 0-based banana index (`trailing_number - 1`):
/// the viewer pairs each entry to geometry by that index. [`validate_forces`]
/// checks only that the indices are a bijection onto `0..COUNT`; it CANNOT verify
/// that entry `i` is geometrically `banana_{i+1}` (the disambiguating tip
/// coordinates are not carried here). The PRODUCER (the converter) is therefore
/// responsible for emitting `coil` in canonical order and MUST enforce it at emit
/// time — e.g. assert each entry's force-map tip matches the geometry of
/// `banana_{coil+1}`. A permuted-but-bijective map would pass validation yet
/// silently misattach every arrow.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct CoilForce {
    pub coil: u32,
    pub net_force_n: [f64; 3],
}

/// Coil winding-surface dimensions in metres.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct WindingSurface {
    #[serde(rename = "R0_m")]
    pub r0_m: f64,
    pub a_m: f64,
}

/// Swept hardware envelope dimensions carried by the converter.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RenderHardwareContract {
    pub contract_id: String,
    pub bracket_width_mm: f64,
    pub bracket_depth_mm: f64,
    /// Radial displacement of the section centre from the centerline, mm,
    /// positive outboard. Absent in every artifact written before this field
    /// existed, which `serde(default)` reads as the centred section they meant.
    #[serde(default)]
    pub bracket_depth_offset_mm: f64,
    #[serde(default)]
    pub orientation: Option<String>,
    /// Which outline to sweep this section at: `"parametric"` (the default, and
    /// what every artifact written before this field existed meant) or
    /// `"measured_step_52mm"`. Separate from the width/depth above because size
    /// and shape are separate claims — see [`crate::params::SectionShape`].
    #[serde(default)]
    pub section_shape: Option<String>,
}

/// How close a contract's dimensions must be to the measured section's own
/// run-of-path size, in mm, to be recognised as describing that same section.
///
/// The measurement is quoted to 0.1 µm and its instrument is calibrated to
/// ±0.05 mm, so a contract agreeing to 10 µm is restating the same section
/// rather than describing a different one that happens to be nearby.
const SECTION_IDENTITY_TOL_MM: f64 = 0.01;

impl RenderHardwareContract {
    /// The outline this contract asks for.
    ///
    /// An explicit `section_shape` always wins. Failing that, a contract whose
    /// dimensions *are* the measured 52 mm section's is describing that very
    /// section, so it gets the measured outline — this is what makes a delivered
    /// viewer JSON render the real shape without needing to be rewritten. Any
    /// other size falls back to [`SectionShape::Parametric`]: the measured
    /// fillets and boss belong to one specific piece of hardware, and stretching
    /// them over a section of a different size would be invention, not
    /// measurement.
    ///
    /// An unrecognised `section_shape` spelling is also parametric rather than a
    /// guess — silently moving a receipt's clearance numbers is worse than
    /// ignoring a typo.
    pub fn resolved_section_shape(&self) -> SectionShape {
        if let Some(named) = self.section_shape.as_deref() {
            return SectionShape::parse(named).unwrap_or_default();
        }
        let matches_measured = (self.bracket_width_mm - STEP_52MM_WIDTH_MM).abs()
            <= SECTION_IDENTITY_TOL_MM
            && (self.bracket_depth_mm - STEP_52MM_DEPTH_MM).abs() <= SECTION_IDENTITY_TOL_MM;
        if matches_measured {
            SectionShape::MeasuredStep52mm
        } else {
            SectionShape::Parametric
        }
    }
}

/// The measured run-of-path section of the corrected 52 mm customer sweep, as a
/// hardware contract. Used as the fallback for a raw Boozer-surface JSON, which
/// carries no hardware information of its own and would otherwise be rendered
/// and audited at the Type KK 46.1772 x 16.256 mm default — a section this
/// machine no longer uses. See [`STEP_52MM_WIDTH_MM`] for provenance and for what
/// the constant section deliberately omits.
pub fn step_52mm_hardware_contract() -> RenderHardwareContract {
    RenderHardwareContract {
        contract_id: "step_52mm_run_of_path_c9794e82".to_string(),
        bracket_width_mm: STEP_52MM_WIDTH_MM,
        bracket_depth_mm: STEP_52MM_DEPTH_MM,
        // Measured on the centerline to 0.001 mm rms: the run-of-path section is
        // centred. The boss is the only asymmetry and it is not modelled here.
        bracket_depth_offset_mm: 0.0,
        orientation: None,
        // The boss *is* modelled by the measured outline, at the arc-length
        // fraction it was cut at. This is the whole reason the contract-less
        // path defaults to the measured shape rather than the rectangle.
        section_shape: Some(SectionShape::MeasuredStep52mm.as_str().to_string()),
    }
}

/// One rendered coil centerline.
///
/// `frames` and `section` carry an umbilic coil's supplied design data (a per-point
/// frame and its cross-section); banana Boozer coils have neither. Both are in-memory
/// only — `#[serde(skip)]` — because the viewer JSON artifact never encodes them:
/// banana artifacts have none, and umbilic artifacts are decoded in-process from the
/// source `.txt` (and on session restore re-decoded from that same source), so
/// neither needs to round-trip through this struct's JSON form.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RenderedCoil {
    pub id: String,
    #[serde(rename = "current_A", default)]
    pub current_a: Option<f64>,
    pub points: Vec<Point>,
    #[serde(skip)]
    pub frames: Option<Vec<Frame>>,
    #[serde(skip)]
    pub section: Option<UmbilicSection>,
}

/// Optional precomputed display mesh, already in the viewer frame/units.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RenderedMesh {
    pub id: String,
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

impl RenderedMesh {
    pub fn to_geom_mesh(&self) -> Mesh {
        Mesh {
            positions: self.positions.clone(),
            indices: self.indices.clone(),
        }
    }
}

/// Tessellated flux surface in metre-frame coordinates.
///
/// The producer may be a raw Simsopt tensor-Fourier surface, a Boozer wrapper, or
/// an EQDSK LCFS converter. The mesh contract is intentionally only positions,
/// triangle indices, and an optional volume label.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct FluxSurfaceMesh {
    pub id: String,
    #[serde(default)]
    pub volume_label: Option<f64>,
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

impl FluxSurfaceMesh {
    pub fn to_geom_mesh(&self) -> Mesh {
        Mesh {
            positions: self.positions.clone(),
            indices: self.indices.clone(),
        }
    }
}

/// Converter-side validation metrics shown as provenance, not recomputed here.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct RenderValidationMetrics {
    #[serde(default)]
    pub mean_surface_offset_mm: Option<f64>,
    #[serde(default)]
    pub max_surface_offset_mm: Option<f64>,
    #[serde(default)]
    pub generated_mesh_triangles: Option<usize>,
}

/// A JSON parse/contract failure at the external file boundary.
#[derive(Debug)]
pub enum RenderArtifactError {
    Json(serde_json::Error),
    RawSimsoptJson,
    UnsupportedJson,
    UnsupportedArtifactType(String),
    UnsupportedSchema(u32),
    UnsupportedUnits(String),
    UnsupportedCoordinateFrame(String),
    EmptyCoils,
    DuplicateCoilId(String),
    EmptyCoil(String),
    NonFinitePoint(String),
    InvalidSource(String),
    InvalidWindingSurface,
    InvalidHardwareContract,
    InvalidCurrent(String),
    InvalidMesh(String),
    InvalidFluxSurface(String),
}

impl fmt::Display for RenderArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(err) => write!(f, "invalid JSON: {err}"),
            Self::RawSimsoptJson => write!(
                f,
                "raw Simsopt/SIMSON BoozerSurface JSON is not a viewer render artifact"
            ),
            Self::UnsupportedJson => write!(
                f,
                "JSON is neither a viewer render artifact nor a supported coil CSV"
            ),
            Self::UnsupportedArtifactType(kind) => {
                write!(f, "unsupported render artifact type '{kind}'")
            }
            Self::UnsupportedSchema(schema) => {
                write!(f, "unsupported render artifact schema_version {schema}")
            }
            Self::UnsupportedUnits(units) => write!(f, "unsupported artifact units '{units}'"),
            Self::UnsupportedCoordinateFrame(frame) => {
                write!(f, "unsupported artifact coordinate_frame '{frame}'")
            }
            Self::EmptyCoils => write!(f, "render artifact contains no coils or flux surfaces"),
            Self::DuplicateCoilId(id) => write!(f, "duplicate render-artifact coil id '{id}'"),
            Self::EmptyCoil(id) => write!(f, "render-artifact coil '{id}' contains no points"),
            Self::NonFinitePoint(id) => {
                write!(f, "render-artifact coil '{id}' contains a non-finite point")
            }
            Self::InvalidSource(message) => write!(f, "invalid render-artifact source: {message}"),
            Self::InvalidWindingSurface => write!(f, "invalid winding-surface dimensions"),
            Self::InvalidHardwareContract => write!(f, "invalid hardware-contract dimensions"),
            Self::InvalidCurrent(name) => write!(f, "non-finite current value for '{name}'"),
            Self::InvalidMesh(message) => write!(f, "invalid generated mesh: {message}"),
            Self::InvalidFluxSurface(message) => write!(f, "invalid flux surface: {message}"),
        }
    }
}

impl std::error::Error for RenderArtifactError {}

/// Parse and validate a viewer render artifact.
pub fn parse_boozer_render_artifact(
    text: &str,
) -> Result<BoozerRenderArtifact, RenderArtifactError> {
    if looks_like_raw_simsopt_text(text) {
        return Err(RenderArtifactError::RawSimsoptJson);
    }
    let value: Value = serde_json::from_str(text).map_err(RenderArtifactError::Json)?;
    if looks_like_raw_simsopt_json(&value) {
        return Err(RenderArtifactError::RawSimsoptJson);
    }
    if value.get("artifact_type").and_then(Value::as_str).is_none() {
        return Err(RenderArtifactError::UnsupportedJson);
    }

    let artifact: BoozerRenderArtifact =
        serde_json::from_value(value).map_err(RenderArtifactError::Json)?;
    validate_artifact(&artifact)?;
    Ok(artifact)
}

fn looks_like_raw_simsopt_text(text: &str) -> bool {
    [
        "SIMSON",
        "BoozerSurface",
        "BoozerSurfaceFiniteI",
        "SurfaceXYZTensorFourier",
    ]
    .iter()
    .any(|class| contains_json_string_pair(text, "@class", class))
}

fn contains_json_string_pair(text: &str, key: &str, value: &str) -> bool {
    let quoted_key = format!("\"{key}\"");
    let mut search_start = 0;
    while let Some(relative_start) = text[search_start..].find(&quoted_key) {
        let after_key = search_start + relative_start + quoted_key.len();
        let after_space = text[after_key..].trim_start_matches(char::is_whitespace);
        let Some(after_colon) = after_space.strip_prefix(':') else {
            search_start = after_key;
            continue;
        };
        if quoted_value_matches(after_colon.trim_start_matches(char::is_whitespace), value) {
            return true;
        }
        search_start = after_key;
    }
    false
}

fn quoted_value_matches(text: &str, value: &str) -> bool {
    let Some(after_quote) = text.strip_prefix('"') else {
        return false;
    };
    after_quote
        .strip_prefix(value)
        .is_some_and(|remaining| remaining.starts_with('"'))
}

fn validate_artifact(artifact: &BoozerRenderArtifact) -> Result<(), RenderArtifactError> {
    if artifact.artifact_type != ARTIFACT_TYPE {
        return Err(RenderArtifactError::UnsupportedArtifactType(
            artifact.artifact_type.clone(),
        ));
    }
    if artifact.schema_version != SCHEMA_VERSION {
        return Err(RenderArtifactError::UnsupportedSchema(
            artifact.schema_version,
        ));
    }
    if artifact.units != "m" {
        return Err(RenderArtifactError::UnsupportedUnits(
            artifact.units.clone(),
        ));
    }
    if artifact.coordinate_frame != COORDINATE_FRAME {
        return Err(RenderArtifactError::UnsupportedCoordinateFrame(
            artifact.coordinate_frame.clone(),
        ));
    }
    validate_source(&artifact.source)?;
    validate_eqdsk_lcfs_contract(artifact)?;
    validate_winding(artifact.winding_surface)?;
    validate_hardware_contract(artifact.hardware_contract.as_ref())?;
    validate_optional_current("tf_current_kA", artifact.tf_current_ka)?;
    if artifact.coils.is_empty() && artifact.flux_surfaces.is_empty() {
        return Err(RenderArtifactError::EmptyCoils);
    }
    if !artifact.coils.is_empty() {
        validate_coils(&artifact.coils)?;
    }
    validate_meshes(&artifact.generated_meshes)?;
    validate_flux_surfaces(&artifact.flux_surfaces)
}

fn validate_source(source: &BoozerRenderSource) -> Result<(), RenderArtifactError> {
    if source.display_name.trim().is_empty() {
        return Err(RenderArtifactError::InvalidSource(
            "display_name is empty".to_string(),
        ));
    }
    if source.source_sha256.trim().is_empty() {
        return Err(RenderArtifactError::InvalidSource(
            "source_sha256 is empty".to_string(),
        ));
    }
    if !matches!(
        source.contract_family.as_str(),
        "simsopt_surrogate_vacuum"
            | "simsopt_surrogate_finite_i"
            | "baseline_original_vacuum"
            | EQDSK_CONTRACT_FAMILY
    ) {
        return Err(RenderArtifactError::InvalidSource(format!(
            "unsupported contract_family '{}'",
            source.contract_family
        )));
    }
    if source.source_object_class.trim().is_empty() {
        return Err(RenderArtifactError::InvalidSource(
            "source_object_class is empty".to_string(),
        ));
    }
    if !matches!(
        source.conversion_mode.as_str(),
        "centerline_only"
            | "generated_solid"
            | "centerline_with_flux_surfaces"
            | "flux_surface_only"
    ) {
        return Err(RenderArtifactError::InvalidSource(format!(
            "unsupported conversion_mode '{}'",
            source.conversion_mode
        )));
    }
    // Retention is a fraction by definition; a non-finite or out-of-[0,1] value is a
    // producer bug (a violated invariant), surfaced loudly rather than rendered as a
    // nonsensical badge like "250%".
    if let Some(retention) = source.retention_worst {
        if !retention.is_finite() || !(0.0..=1.0).contains(&retention) {
            return Err(RenderArtifactError::InvalidSource(format!(
                "retention_worst {retention} is not a finite fraction in 0..=1"
            )));
        }
    }
    // A bundled force map must cover exactly the ten banana coils once each with
    // finite vectors, so the overlay pairs every coil to a load and never indexes a
    // missing or duplicated coil.
    if let Some(forces) = &source.forces {
        validate_forces(forces)?;
    }
    Ok(())
}

/// Enforce the force-map invariant: exactly [`BANANA_TIP_MOUNTING_COIL_COUNT`]
/// entries whose `coil` indices form a bijection onto `0..COUNT`. A violated
/// invariant is a producer bug surfaced loudly, not rendered.
///
/// Finiteness is intentionally NOT checked: a non-finite `net_force_n` cannot
/// survive the only construction path (JSON deserialization), because this
/// `serde_json` rejects out-of-range/`NaN`/`Infinity` numbers with a parse error
/// before an artifact is ever built. Adding a finiteness guard here would be
/// unreachable dead code.
fn validate_forces(forces: &[CoilForce]) -> Result<(), RenderArtifactError> {
    if forces.len() != BANANA_TIP_MOUNTING_COIL_COUNT {
        return Err(RenderArtifactError::InvalidSource(format!(
            "forces must carry exactly {BANANA_TIP_MOUNTING_COIL_COUNT} banana coils, got {}",
            forces.len()
        )));
    }
    let mut seen = [false; BANANA_TIP_MOUNTING_COIL_COUNT];
    for force in forces {
        let index = usize::try_from(force.coil)
            .ok()
            .filter(|&index| index < BANANA_TIP_MOUNTING_COIL_COUNT)
            .ok_or_else(|| {
                RenderArtifactError::InvalidSource(format!(
                    "forces coil index {} is outside 0..{BANANA_TIP_MOUNTING_COIL_COUNT}",
                    force.coil
                ))
            })?;
        if seen[index] {
            return Err(RenderArtifactError::InvalidSource(format!(
                "forces coil index {} is duplicated",
                force.coil
            )));
        }
        seen[index] = true;
    }
    Ok(())
}

fn validate_eqdsk_lcfs_contract(
    artifact: &BoozerRenderArtifact,
) -> Result<(), RenderArtifactError> {
    if artifact.source.contract_family != EQDSK_CONTRACT_FAMILY {
        return Ok(());
    }
    if artifact.source.source_object_class != EQDSK_SOURCE_OBJECT_CLASS {
        return Err(RenderArtifactError::InvalidSource(format!(
            "{EQDSK_CONTRACT_FAMILY} artifacts must use source_object_class '{EQDSK_SOURCE_OBJECT_CLASS}'"
        )));
    }
    if artifact.source.conversion_mode != EQDSK_CONVERSION_MODE {
        return Err(RenderArtifactError::InvalidSource(format!(
            "{EQDSK_CONTRACT_FAMILY} artifacts must use conversion_mode '{EQDSK_CONVERSION_MODE}'"
        )));
    }
    if artifact.source.vacuum_lineage_ok
        || artifact.source.finite_current_lineage_ok
        || artifact.source.promotion_eligible
    {
        return Err(RenderArtifactError::InvalidSource(format!(
            "{EQDSK_CONTRACT_FAMILY} artifacts must not claim Boozer lineage or promotion eligibility"
        )));
    }
    if !artifact.coils.is_empty() {
        return Err(RenderArtifactError::InvalidSource(format!(
            "{EQDSK_CONTRACT_FAMILY} artifacts must not contain coils"
        )));
    }
    if !artifact.generated_meshes.is_empty() {
        return Err(RenderArtifactError::InvalidSource(format!(
            "{EQDSK_CONTRACT_FAMILY} artifacts must not contain generated meshes"
        )));
    }
    if artifact.flux_surfaces.len() != 1 {
        return Err(RenderArtifactError::InvalidSource(format!(
            "{EQDSK_CONTRACT_FAMILY} artifacts must contain exactly one LCFS flux surface"
        )));
    }
    match artifact.flux_surfaces[0].volume_label {
        Some(label) if label.is_finite() && label > 0.0 => Ok(()),
        Some(_) => Err(RenderArtifactError::InvalidFluxSurface(
            "EQDSK LCFS volume_label must be positive and finite".to_string(),
        )),
        None => Err(RenderArtifactError::InvalidFluxSurface(
            "EQDSK LCFS volume_label is required".to_string(),
        )),
    }
}

fn validate_winding(winding: Option<WindingSurface>) -> Result<(), RenderArtifactError> {
    if let Some(winding) = winding {
        if !winding.r0_m.is_finite() || !winding.a_m.is_finite() {
            return Err(RenderArtifactError::InvalidWindingSurface);
        }
        if winding.r0_m <= 0.0 || winding.a_m <= 0.0 {
            return Err(RenderArtifactError::InvalidWindingSurface);
        }
    }
    Ok(())
}

fn validate_hardware_contract(
    contract: Option<&RenderHardwareContract>,
) -> Result<(), RenderArtifactError> {
    if let Some(contract) = contract {
        if contract.contract_id.trim().is_empty() {
            return Err(RenderArtifactError::InvalidHardwareContract);
        }
        if !contract.bracket_width_mm.is_finite()
            || !contract.bracket_depth_mm.is_finite()
            || contract.bracket_width_mm <= 0.0
            || contract.bracket_depth_mm <= 0.0
        {
            return Err(RenderArtifactError::InvalidHardwareContract);
        }
        // The section is swept ALONG the conductor centerline, so the centerline
        // has to lie inside it. At |offset| >= depth/2 the inboard face reaches
        // the centerline and then passes it, leaving the conductor outside its
        // own pack.
        //
        // Note what this is NOT guarding: the offset enters the profile as
        // (half_d - offset, half_d + offset), whose span is 2*half_d and whose
        // cavity depth is 2*half_d - wall for EVERY offset. The sweep is a pure
        // translation, so no offset can invert the profile or produce a negative
        // half-depth. Do not delete this check looking for an inversion that
        // cannot happen -- the invariant it protects is containment.
        if !contract.bracket_depth_offset_mm.is_finite()
            || contract.bracket_depth_offset_mm.abs() >= contract.bracket_depth_mm / 2.0
        {
            return Err(RenderArtifactError::InvalidHardwareContract);
        }
    }
    Ok(())
}

fn validate_optional_current(name: &str, value: Option<f64>) -> Result<(), RenderArtifactError> {
    if let Some(value) = value {
        if !value.is_finite() {
            return Err(RenderArtifactError::InvalidCurrent(name.to_string()));
        }
    }
    Ok(())
}

fn validate_coils(coils: &[RenderedCoil]) -> Result<(), RenderArtifactError> {
    if coils.is_empty() {
        return Err(RenderArtifactError::EmptyCoils);
    }
    let mut ids = HashSet::with_capacity(coils.len());
    for coil in coils {
        if coil.id.trim().is_empty() {
            return Err(RenderArtifactError::InvalidSource(
                "coil id is empty".to_string(),
            ));
        }
        if !ids.insert(coil.id.as_str()) {
            return Err(RenderArtifactError::DuplicateCoilId(coil.id.clone()));
        }
        validate_optional_current(&coil.id, coil.current_a)?;
        if coil.points.is_empty() {
            return Err(RenderArtifactError::EmptyCoil(coil.id.clone()));
        }
        if coil
            .points
            .iter()
            .flatten()
            .any(|coordinate| !coordinate.is_finite())
        {
            return Err(RenderArtifactError::NonFinitePoint(coil.id.clone()));
        }
    }
    Ok(())
}

fn validate_meshes(meshes: &[RenderedMesh]) -> Result<(), RenderArtifactError> {
    let mut ids = HashSet::with_capacity(meshes.len());
    for mesh in meshes {
        if mesh.id.trim().is_empty() {
            return Err(RenderArtifactError::InvalidMesh(
                "mesh id is empty".to_string(),
            ));
        }
        if !ids.insert(mesh.id.as_str()) {
            return Err(RenderArtifactError::InvalidMesh(format!(
                "duplicate mesh id '{}'",
                mesh.id
            )));
        }
        validate_mesh_payload(
            &mesh.id,
            &mesh.positions,
            &mesh.indices,
            MeshPayloadKind::Generated,
        )?;
    }
    Ok(())
}

fn validate_flux_surfaces(meshes: &[FluxSurfaceMesh]) -> Result<(), RenderArtifactError> {
    let mut ids = HashSet::with_capacity(meshes.len());
    for mesh in meshes {
        if mesh.id.trim().is_empty() {
            return Err(RenderArtifactError::InvalidFluxSurface(
                "surface id is empty".to_string(),
            ));
        }
        if !ids.insert(mesh.id.as_str()) {
            return Err(RenderArtifactError::InvalidFluxSurface(format!(
                "duplicate surface id '{}'",
                mesh.id
            )));
        }
        if mesh.volume_label.is_some_and(|label| !label.is_finite()) {
            return Err(RenderArtifactError::InvalidFluxSurface(format!(
                "surface '{}' has a non-finite volume label",
                mesh.id
            )));
        }
        validate_mesh_payload(
            &mesh.id,
            &mesh.positions,
            &mesh.indices,
            MeshPayloadKind::FluxSurface,
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum MeshPayloadKind {
    Generated,
    FluxSurface,
}

impl MeshPayloadKind {
    fn invalid(self, message: String) -> RenderArtifactError {
        match self {
            Self::Generated => RenderArtifactError::InvalidMesh(message),
            Self::FluxSurface => RenderArtifactError::InvalidFluxSurface(message),
        }
    }
}

fn validate_mesh_payload(
    id: &str,
    positions: &[[f32; 3]],
    indices: &[u32],
    kind: MeshPayloadKind,
) -> Result<(), RenderArtifactError> {
    if positions.is_empty() {
        return Err(kind.invalid(format!("mesh '{id}' has no positions")));
    }
    if indices.is_empty() {
        return Err(kind.invalid(format!("mesh '{id}' has no triangles")));
    }
    if indices.len() % 3 != 0 {
        return Err(kind.invalid(format!("mesh '{id}' index count is not divisible by 3")));
    }
    if positions
        .iter()
        .flatten()
        .any(|coordinate| !coordinate.is_finite())
    {
        return Err(kind.invalid(format!("mesh '{id}' contains a non-finite position")));
    }
    let vertex_count = positions.len() as u32;
    if indices.iter().any(|&index| index >= vertex_count) {
        return Err(kind.invalid(format!("mesh '{id}' has an out-of-range index")));
    }
    Ok(())
}

fn looks_like_raw_simsopt_json(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let class = map.get("@class").and_then(Value::as_str);
            matches!(
                class,
                Some(
                    "SIMSON" | "BoozerSurface" | "BoozerSurfaceFiniteI" | "SurfaceXYZTensorFourier"
                )
            ) || map.values().any(looks_like_raw_simsopt_json)
        }
        Value::Array(values) => values.iter().any(looks_like_raw_simsopt_json),
        _ => false,
    }
}
