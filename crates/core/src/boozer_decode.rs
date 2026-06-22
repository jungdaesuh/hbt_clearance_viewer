//! In-process decode of raw Simsopt/SIMSON `BoozerSurface` JSON into a
//! [`BoozerRenderArtifact`].
//!
//! The viewer otherwise consumes only the preconverted `.viewer.json` artifact
//! emitted by the external Python converter. This module is the dependency-free
//! equivalent for the banana-coil family: it walks the SIMSON GSON object graph,
//! identifies the banana coils, evaluates each centerline analytically, and
//! assembles the same artifact the `.viewer.json` path produces, so the whole
//! validate / apply / render pipeline downstream is reused unchanged.
//!
//! Banana coils carry one of two parametrizations, identified exactly as the
//! converter's coil-group manifest does — by representation, then by position:
//!   * a `CurveCWSFourierCPP` (a 1-D Fourier map to surface angles `(φ,θ)`
//!     composed with a `SurfaceRZFourier`), possibly behind `RotatedCurve`
//!     symmetry copies — the winding-surface form used by most runs; or
//!   * a `CurveXYZFourier` (independent x/y/z Fourier series) — the free-form
//!     form a strict-vacuum control run produces. A graph with *no* CWS coils is
//!     decoded only when its coil count is exactly the vacuum layout (20 TF + 10
//!     banana, no proxy/VF); then the banana coils are the block after the TF
//!     coils, mirroring the converter's contiguous TF→banana manifest. Any other
//!     all-`CurveXYZFourier` graph (e.g. a free-form run that also carries
//!     proxy/VF coils) is refused rather than guessed at, since the raw JSON
//!     carries no coil-group manifest.
//!
//! Toroidal-field `CurveXYZFourier` coils contribute their current to
//! `tf_current_kA` and are not drawn (matching the converter's default
//! `--coil-scope banana`). The emitted artifact is `centerline_only`: the app's
//! `coils` plugin already rebuilds the display tube and U-channel frame from each
//! centerline via `geom::u_channel_from_params`, so a precomputed mesh overlay
//! would only duplicate it.
//!
//! Geometry conventions mirror simsopt exactly and are pinned against golden
//! converter output by `tests/boozer_decode_parity.rs`. The graph format lives
//! in the private `simsopt._core.json` module and carries no stability promise,
//! so an unknown curve `@class` is a hard, loud error rather than a silent skip.

use crate::render_artifact::{
    BoozerRenderArtifact, BoozerRenderSource, RenderedCoil, ARTIFACT_TYPE, COORDINATE_FRAME,
    SCHEMA_VERSION,
};
use crate::Point;
use serde_json::Value;
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::fmt;

/// Symmetry-unwrapped base-curve class of a banana coil (a coil wound on a
/// constrained winding surface). Mirrors `tools/banana_coils_io.py`.
const BANANA_CURVE_CLASS: &str = "CurveCWSFourierCPP";
/// Symmetry-unwrapped base-curve class of a toroidal-field coil.
const TF_CURVE_CLASS: &str = "CurveXYZFourier";
/// Banana-coil count of the HBT-EP coil-group contract: every banana run carries
/// this many banana coils, placed after the toroidal-field block. SSOT:
/// `banana_opt/finite_current_profiles.py` (`default_num_banana_coils`, identical
/// across the vacuum/wataru/jhalpern30 profiles). Used only by the all-`CurveXYZFourier`
/// fallback; CWS runs are identified by class and need no count.
const BANANA_COIL_COUNT: usize = 10;
/// Toroidal-field coil count of the *vacuum* layout (20 TF + 10 banana, no
/// proxy/VF coils). SSOT: `VACUUM_PROFILE.default_num_tf_coils` in
/// `banana_opt/finite_current_profiles.py`. The all-`CurveXYZFourier` fallback
/// uses this both to confirm the graph is exactly the vacuum layout — the layout
/// whose banana coils are stored as `CurveXYZFourier` with no proxy/VF coils after
/// them — and to skip the TF block to reach the banana block.
const VACUUM_TF_COIL_COUNT: usize = 20;

/// A failure decoding raw Simsopt JSON. This is an external-input boundary, so
/// every variant is loud and names the offending node, class, or field.
#[derive(Debug)]
pub enum BoozerDecodeError {
    /// Text did not parse as JSON.
    Json(serde_json::Error),
    /// Not a SIMSON graph (no `simsopt_objs` object table).
    NotSimsonGraph,
    /// A `$type: ref` pointed at an id absent from `simsopt_objs`.
    DanglingReference(String),
    /// A required field was missing from a node of the named class.
    MissingField { class: String, field: String },
    /// A field held the wrong JSON shape (e.g. a non-numeric coefficient).
    MalformedField { class: String, field: String },
    /// The graph contained no `BiotSavart` node.
    NoBiotSavart,
    /// The `BiotSavart` exposed no banana coils — not a banana run.
    NoBananaCoils,
    /// A curve `@class` the decoder does not know how to evaluate.
    UnsupportedCurveClass(String),
    /// A decoded centerline point or current was not finite.
    NonFinite(String),
}

impl fmt::Display for BoozerDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(err) => write!(f, "invalid JSON: {err}"),
            Self::NotSimsonGraph => {
                write!(f, "not a SIMSON graph: missing 'simsopt_objs' object table")
            }
            Self::DanglingReference(id) => write!(f, "dangling graph reference '{id}'"),
            Self::MissingField { class, field } => {
                write!(f, "{class} node is missing required field '{field}'")
            }
            Self::MalformedField { class, field } => {
                write!(f, "{class} node has malformed field '{field}'")
            }
            Self::NoBiotSavart => write!(f, "graph contains no BiotSavart node"),
            Self::NoBananaCoils => {
                write!(
                    f,
                    "no {BANANA_CURVE_CLASS} coils and the {TF_CURVE_CLASS} coil count is not the vacuum banana layout; not a recognized banana run"
                )
            }
            Self::UnsupportedCurveClass(class) => {
                write!(f, "unsupported curve class '{class}'")
            }
            Self::NonFinite(what) => write!(f, "decoded {what} is not finite"),
        }
    }
}

impl BoozerDecodeError {
    /// Whether this failure is "the decoder met a curve family it does not
    /// reimplement" — the one decode outcome the viewer can recover from by
    /// delegating to the Python `viewer_export` converter (which expands every
    /// curve class through simsopt itself). A `CurveFilament` finite-build run is
    /// the motivating case.
    ///
    /// Every other variant is a malformed/unexpected *input* (bad JSON, a
    /// dangling reference, a non-finite coordinate, not a banana run): the
    /// converter would fail the same way, so those stay hard rejects. Keeping the
    /// classification here, next to the variants, is the SSOT the load path reads
    /// rather than re-deciding which errors are self-healable.
    pub fn is_unsupported_curve_class(&self) -> bool {
        matches!(self, Self::UnsupportedCurveClass(_))
    }
}

impl std::error::Error for BoozerDecodeError {}

/// Decode raw Simsopt `BoozerSurface`/`BiotSavart` JSON into a render artifact.
///
/// `display_name` is the source file name shown in the HUD and used as the
/// params `run_id`. Returns the banana coils as metre-frame centerlines plus the
/// toroidal-field current; `winding_surface` is left unset so the canonical
/// `Params::default()` Type-KK winding values apply, matching the converter's
/// default-config golden output.
pub fn decode_boozer_surface_json(
    text: &str,
    display_name: &str,
) -> Result<BoozerRenderArtifact, BoozerDecodeError> {
    let sanitized = sanitize_non_finite(text);
    let root: Value = serde_json::from_str(&sanitized).map_err(BoozerDecodeError::Json)?;
    let graph = Graph::new(&root)?;
    let biot_savart = graph.biot_savart()?;
    let coil_refs = graph
        .field(biot_savart, "BiotSavart", "coils")?
        .as_array()
        .ok_or_else(|| BoozerDecodeError::MalformedField {
            class: "BiotSavart".to_string(),
            field: "coils".to_string(),
        })?;

    let mut memo: HashMap<*const Value, Vec<Point>> = HashMap::new();
    let mut coils: Vec<RenderedCoil> = Vec::new();
    let mut tf_current_a: Option<f64> = None;

    for coil_ref in coil_refs {
        let coil = graph.deref(coil_ref)?;
        let curve = graph.field(coil, "Coil", "curve")?;
        match graph.base_curve_class(curve)? {
            BANANA_CURVE_CLASS => {
                let ordinal = coils.len() + 1;
                coils.push(graph.render_banana_coil(coil_ref, ordinal, &mut memo)?);
            }
            TF_CURVE_CLASS => {
                if tf_current_a.is_none() {
                    tf_current_a = Some(graph.coil_current(coil)?);
                }
            }
            other => return Err(BoozerDecodeError::UnsupportedCurveClass(other.to_string())),
        }
    }

    if coils.is_empty() {
        // No CurveCWSFourierCPP coils, yet every coil parsed (an unknown class
        // would have returned UnsupportedCurveClass above): an all-CurveXYZFourier
        // graph. Banana coils are stored free-form only in the vacuum layout
        // (20 TF + 10 banana, no proxy/VF), where the banana block is exactly the
        // coils after the TF block. A finite-current run that also free-forms its
        // bananas appends proxy/VF coils *after* them (manifest order is
        // TF→banana→proxy→VF), and the raw BiotSavart JSON carries no coil-group
        // manifest to locate the banana block (it lives in the sibling
        // results.json the converter reads). So any count other than the vacuum
        // layout is refused — never mis-sliced into proxy/VF coils.
        // `tf_current_a` already holds the leading (TF) coil's current.
        if coil_refs.len() != VACUUM_TF_COIL_COUNT + BANANA_COIL_COUNT {
            return Err(BoozerDecodeError::NoBananaCoils);
        }
        for coil_ref in &coil_refs[VACUUM_TF_COIL_COUNT..] {
            let ordinal = coils.len() + 1;
            coils.push(graph.render_banana_coil(coil_ref, ordinal, &mut memo)?);
        }
    }

    let finite_i = graph.has_finite_current_boozer_surface();
    Ok(BoozerRenderArtifact {
        artifact_type: ARTIFACT_TYPE.to_string(),
        schema_version: SCHEMA_VERSION,
        source: BoozerRenderSource {
            display_name: display_name.to_string(),
            // The graph hash is converter provenance; recomputing it would pull
            // in a crypto dependency for a HUD label, so it is left empty here.
            source_sha256: String::new(),
            contract_family: if finite_i {
                "simsopt_surrogate_finite_i".to_string()
            } else {
                "simsopt_surrogate_vacuum".to_string()
            },
            source_object_class: graph.primary_object_class().to_string(),
            conversion_mode: "centerline_only".to_string(),
            source_commit: None,
            source_repo: None,
            vacuum_lineage_ok: !finite_i,
            finite_current_lineage_ok: finite_i,
            promotion_eligible: !finite_i,
        },
        units: "m".to_string(),
        coordinate_frame: COORDINATE_FRAME.to_string(),
        winding_surface: None,
        hardware_contract: None,
        tf_current_ka: tf_current_a.map(|current| current / 1000.0),
        coils,
        generated_meshes: Vec::new(),
        validation: None,
    })
}

/// Replace JSON-illegal `Infinity` / `-Infinity` / `NaN` value tokens with
/// `0.0` so `serde_json` (which, unlike Python's `json`, rejects them) can parse
/// the graph. simsopt emits these only in unused dof `lower_bounds` /
/// `upper_bounds` arrays; the fields the decoder reads are finite, and decoded
/// centerlines and currents are independently checked for finiteness. Tokens
/// inside JSON strings are left untouched.
fn sanitize_non_finite(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if in_string {
            if c == '\\' {
                // Copy an escape sequence's backslash + following char verbatim.
                let mut chars = rest.chars();
                chars.next();
                if let Some(escaped) = chars.next() {
                    out.push('\\');
                    out.push(escaped);
                    rest = &rest['\\'.len_utf8() + escaped.len_utf8()..];
                    continue;
                }
            }
            if c == '"' {
                in_string = false;
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            rest = &rest[1..];
            continue;
        }
        if let Some(stripped) = rest
            .strip_prefix("-Infinity")
            .or_else(|| rest.strip_prefix("Infinity"))
            .or_else(|| rest.strip_prefix("NaN"))
        {
            out.push_str("0.0");
            rest = stripped;
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The SIMSON object graph: a flat `id -> node` table with `$type: ref` edges.
struct Graph<'a> {
    objs: &'a serde_json::Map<String, Value>,
    root: &'a Value,
}

impl<'a> Graph<'a> {
    fn new(root: &'a Value) -> Result<Self, BoozerDecodeError> {
        let objs = root
            .get("simsopt_objs")
            .and_then(Value::as_object)
            .ok_or(BoozerDecodeError::NotSimsonGraph)?;
        Ok(Self { objs, root })
    }

    /// Resolve a value that may be a `{"$type":"ref","value":id}` edge into the
    /// node it points at; pass other values through unchanged.
    fn deref(&self, value: &'a Value) -> Result<&'a Value, BoozerDecodeError> {
        if value.get("$type").and_then(Value::as_str) == Some("ref") {
            let id = value
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| BoozerDecodeError::DanglingReference("<missing id>".to_string()))?;
            let node = self
                .objs
                .get(id)
                .ok_or_else(|| BoozerDecodeError::DanglingReference(id.to_string()))?;
            return self.deref(node);
        }
        Ok(value)
    }

    /// A required field of a node, with a class-tagged error if absent.
    fn field(
        &self,
        node: &'a Value,
        class: &str,
        name: &str,
    ) -> Result<&'a Value, BoozerDecodeError> {
        node.get(name)
            .ok_or_else(|| BoozerDecodeError::MissingField {
                class: class.to_string(),
                field: name.to_string(),
            })
    }

    /// The single `BiotSavart` node carrying the coil list.
    fn biot_savart(&self) -> Result<&'a Value, BoozerDecodeError> {
        self.objs
            .values()
            .find(|node| node.get("@class").and_then(Value::as_str) == Some("BiotSavart"))
            .ok_or(BoozerDecodeError::NoBiotSavart)
    }

    /// Numeric data of a numpy-array node `{"@class":"array","data":[...]}` or a
    /// bare JSON array.
    fn f64_array(
        &self,
        value: &'a Value,
        class: &str,
        field: &str,
    ) -> Result<Vec<f64>, BoozerDecodeError> {
        let value = self.deref(value)?;
        let array = if value.get("@class").and_then(Value::as_str) == Some("array") {
            value.get("data")
        } else {
            Some(value)
        };
        array
            .and_then(Value::as_array)
            .ok_or_else(|| BoozerDecodeError::MalformedField {
                class: class.to_string(),
                field: field.to_string(),
            })?
            .iter()
            .map(|x| {
                x.as_f64().ok_or_else(|| BoozerDecodeError::MalformedField {
                    class: class.to_string(),
                    field: field.to_string(),
                })
            })
            .collect()
    }

    /// A node's degrees of freedom keyed by simsopt name (`rc(0,0)`, `phic(1)`,
    /// …). Reading by name keeps the decode robust to dof ordering.
    fn dofs_by_name(
        &self,
        node: &'a Value,
        class: &str,
    ) -> Result<HashMap<String, f64>, BoozerDecodeError> {
        let dofs = self.deref(self.field(node, class, "dofs")?)?;
        let names = self
            .field(dofs, "DOFs", "names")?
            .as_array()
            .ok_or_else(|| BoozerDecodeError::MalformedField {
                class: "DOFs".to_string(),
                field: "names".to_string(),
            })?;
        let x = self.f64_array(self.field(dofs, "DOFs", "x")?, "DOFs", "x")?;
        names
            .iter()
            .zip(x)
            .map(|(name, value)| {
                let name = name
                    .as_str()
                    .ok_or_else(|| BoozerDecodeError::MalformedField {
                        class: "DOFs".to_string(),
                        field: "names".to_string(),
                    })?;
                Ok((name.to_string(), value))
            })
            .collect()
    }

    /// Symmetry-unwrapped base-curve class: chase `RotatedCurve.curve` to the
    /// underlying geometric curve and return its `@class`.
    fn base_curve_class(&self, value: &'a Value) -> Result<&'a str, BoozerDecodeError> {
        let node = self.deref(value)?;
        let class = node.get("@class").and_then(Value::as_str).ok_or_else(|| {
            BoozerDecodeError::MalformedField {
                class: "Curve".to_string(),
                field: "@class".to_string(),
            }
        })?;
        if class == "RotatedCurve" {
            return self.base_curve_class(self.field(node, "RotatedCurve", "curve")?);
        }
        Ok(class)
    }

    /// Assemble one rendered banana coil from its coil reference: evaluate the
    /// centerline (CWS, CurveXYZFourier, or either behind `RotatedCurve`) and read
    /// its current. `ordinal` is the 1-based id position, matching the converter's
    /// `banana_{index + 1:03d}`.
    fn render_banana_coil(
        &self,
        coil_ref: &'a Value,
        ordinal: usize,
        memo: &mut HashMap<*const Value, Vec<Point>>,
    ) -> Result<RenderedCoil, BoozerDecodeError> {
        let coil = self.deref(coil_ref)?;
        let curve = self.field(coil, "Coil", "curve")?;
        Ok(RenderedCoil {
            id: format!("banana_{ordinal:03}"),
            current_a: Some(self.coil_current(coil)?),
            points: self.curve_gamma(curve, memo)?,
        })
    }

    /// Metre-frame centerline of a (possibly symmetry-rotated) banana curve.
    /// `RotatedCurve` wrappers apply their rigid transform to the inner gamma; the
    /// base curve is a `CurveCWSFourierCPP` or a `CurveXYZFourier`, evaluated once
    /// and memoized by node identity (shared bases are computed a single time).
    fn curve_gamma(
        &self,
        value: &'a Value,
        memo: &mut HashMap<*const Value, Vec<Point>>,
    ) -> Result<Vec<Point>, BoozerDecodeError> {
        let node = self.deref(value)?;
        match node.get("@class").and_then(Value::as_str) {
            Some("RotatedCurve") => {
                let inner = self.curve_gamma(self.field(node, "RotatedCurve", "curve")?, memo)?;
                let phi = as_f64(node, "RotatedCurve", "phi")?;
                let flip = self
                    .field(node, "RotatedCurve", "flip")?
                    .as_bool()
                    .ok_or_else(|| BoozerDecodeError::MalformedField {
                        class: "RotatedCurve".to_string(),
                        field: "flip".to_string(),
                    })?;
                Ok(rotate_about_z(&inner, phi, flip))
            }
            Some(BANANA_CURVE_CLASS) => {
                let key = node as *const Value;
                if let Some(points) = memo.get(&key) {
                    return Ok(points.clone());
                }
                let points = self.cws_gamma(node)?;
                memo.insert(key, points.clone());
                Ok(points)
            }
            Some(TF_CURVE_CLASS) => {
                let key = node as *const Value;
                if let Some(points) = memo.get(&key) {
                    return Ok(points.clone());
                }
                let points = self.xyz_fourier_gamma(node)?;
                memo.insert(key, points.clone());
                Ok(points)
            }
            other => Err(BoozerDecodeError::UnsupportedCurveClass(
                other.unwrap_or("<unknown>").to_string(),
            )),
        }
    }

    /// Evaluate a `CurveCWSFourierCPP` centerline: the 1-D Fourier map to surface
    /// angles `(φ,θ)` composed with its `SurfaceRZFourier`.
    fn cws_gamma(&self, node: &'a Value) -> Result<Vec<Point>, BoozerDecodeError> {
        let order = as_u64(node, BANANA_CURVE_CLASS, "order")? as usize;
        let g = as_f64(node, BANANA_CURVE_CLASS, "G")?;
        let h = as_f64(node, BANANA_CURVE_CLASS, "H")?;
        let quadpoints = self.f64_array(
            self.field(node, BANANA_CURVE_CLASS, "quadpoints")?,
            BANANA_CURVE_CLASS,
            "quadpoints",
        )?;
        let curve_dofs = self.dofs_by_name(node, BANANA_CURVE_CLASS)?;
        let (phi, theta) = cws_surface_angles(&curve_dofs, order, g, h, &quadpoints);

        let surf = self.deref(self.field(node, BANANA_CURVE_CLASS, "surf")?)?;
        let nfp = as_i64(surf, "SurfaceRZFourier", "nfp")?;
        let surf_dofs = self.dofs_by_name(surf, "SurfaceRZFourier")?;
        let points = surface_rz_xyz(&surf_dofs, nfp, &phi, &theta)?;

        for point in &points {
            if !point.iter().all(|c| c.is_finite()) {
                return Err(BoozerDecodeError::NonFinite("centerline point".to_string()));
            }
        }
        Ok(points)
    }

    /// Evaluate a `CurveXYZFourier` centerline. Each Cartesian coordinate is an
    /// independent real Fourier series in the quadpoint parameter `t∈[0,1)`:
    /// `x(t) = xc(0) + Σ_{k=1..order} xc(k)·cos(2πkt) + xs(k)·sin(2πkt)` (likewise
    /// `y` with `yc`/`ys`, `z` with `zc`/`zs`). Mirrors simsopt's
    /// `CurveXYZFourier.gamma`; coefficients are read by simsopt dof name so the
    /// decode is robust to dof ordering, and an absent harmonic is zero.
    fn xyz_fourier_gamma(&self, node: &'a Value) -> Result<Vec<Point>, BoozerDecodeError> {
        let order = as_u64(node, TF_CURVE_CLASS, "order")? as usize;
        let quadpoints = self.f64_array(
            self.field(node, TF_CURVE_CLASS, "quadpoints")?,
            TF_CURVE_CLASS,
            "quadpoints",
        )?;
        let dofs = self.dofs_by_name(node, TF_CURVE_CLASS)?;
        let coeff = |name: String| dofs.get(&name).copied().unwrap_or(0.0);
        let points: Vec<Point> = quadpoints
            .iter()
            .map(|&t| {
                let ll = TAU * t;
                let axis = |prefix: char| {
                    let mut value = coeff(format!("{prefix}c(0)"));
                    for k in 1..=order {
                        let angle = k as f64 * ll;
                        value += coeff(format!("{prefix}c({k})")) * angle.cos()
                            + coeff(format!("{prefix}s({k})")) * angle.sin();
                    }
                    value
                };
                [axis('x'), axis('y'), axis('z')]
            })
            .collect();
        for point in &points {
            if !point.iter().all(|c| c.is_finite()) {
                return Err(BoozerDecodeError::NonFinite("centerline point".to_string()));
            }
        }
        Ok(points)
    }

    /// A coil's signed current in amps: a bare `Current`, or a `ScaledCurrent`
    /// scaling another current node.
    fn coil_current(&self, coil: &'a Value) -> Result<f64, BoozerDecodeError> {
        let current = self.current_value(self.field(coil, "Coil", "current")?)?;
        if !current.is_finite() {
            return Err(BoozerDecodeError::NonFinite("coil current".to_string()));
        }
        Ok(current)
    }

    fn current_value(&self, value: &'a Value) -> Result<f64, BoozerDecodeError> {
        let node = self.deref(value)?;
        match node.get("@class").and_then(Value::as_str) {
            Some("ScaledCurrent") => {
                let scale = as_f64(node, "ScaledCurrent", "scale")?;
                let inner =
                    self.current_value(self.field(node, "ScaledCurrent", "current_to_scale")?)?;
                Ok(scale * inner)
            }
            Some("Current") => as_f64(node, "Current", "current"),
            other => Err(BoozerDecodeError::UnsupportedCurveClass(
                other.unwrap_or("<unknown current>").to_string(),
            )),
        }
    }

    /// True if the graph carries a finite-current Boozer surface (a
    /// `BoozerSurfaceFiniteI` node or a `BoozerSurface` with a nonzero `I`).
    fn has_finite_current_boozer_surface(&self) -> bool {
        self.objs.values().any(|node| {
            let class = node.get("@class").and_then(Value::as_str);
            if class == Some("BoozerSurfaceFiniteI") {
                return true;
            }
            class == Some("BoozerSurface")
                && node
                    .get("I")
                    .and_then(Value::as_f64)
                    .is_some_and(|i| i != 0.0)
        })
    }

    /// Class of the saved primary object for the HUD: the Boozer surface if one
    /// is present, otherwise the BiotSavart.
    fn primary_object_class(&self) -> &str {
        for class in ["BoozerSurfaceFiniteI", "BoozerSurface"] {
            if self
                .objs
                .values()
                .any(|node| node.get("@class").and_then(Value::as_str) == Some(class))
            {
                return class;
            }
        }
        self.root
            .get("@class")
            .and_then(Value::as_str)
            .unwrap_or("BiotSavart")
    }
}

/// A required scalar field as `f64` (accepts JSON integers and floats).
fn as_f64(node: &Value, class: &str, name: &str) -> Result<f64, BoozerDecodeError> {
    node.get(name)
        .and_then(Value::as_f64)
        .ok_or_else(|| BoozerDecodeError::MalformedField {
            class: class.to_string(),
            field: name.to_string(),
        })
}

fn as_u64(node: &Value, class: &str, name: &str) -> Result<u64, BoozerDecodeError> {
    node.get(name)
        .and_then(Value::as_u64)
        .ok_or_else(|| BoozerDecodeError::MalformedField {
            class: class.to_string(),
            field: name.to_string(),
        })
}

fn as_i64(node: &Value, class: &str, name: &str) -> Result<i64, BoozerDecodeError> {
    node.get(name)
        .and_then(Value::as_i64)
        .ok_or_else(|| BoozerDecodeError::MalformedField {
            class: class.to_string(),
            field: name.to_string(),
        })
}

/// `CurveCWSFourierCPP.gamma_2d`: map each quadpoint `t∈[0,1)` to surface angles
/// `(φ,θ)` via a real Fourier series, plus the secular terms `H·t` (φ) and
/// `G·t` (θ). Coefficients are read by simsopt name; absent harmonics are zero.
fn cws_surface_angles(
    dofs: &HashMap<String, f64>,
    order: usize,
    g: f64,
    h: f64,
    quadpoints: &[f64],
) -> (Vec<f64>, Vec<f64>) {
    let coeff = |name: String| dofs.get(&name).copied().unwrap_or(0.0);
    quadpoints
        .iter()
        .map(|&t| {
            let ll = TAU * t;
            let mut phi = 0.0;
            let mut theta = 0.0;
            for k in 0..=order {
                let cos = (k as f64 * ll).cos();
                phi += coeff(format!("phic({k})")) * cos;
                theta += coeff(format!("thetac({k})")) * cos;
            }
            for k in 1..=order {
                let sin = (k as f64 * ll).sin();
                phi += coeff(format!("phis({k})")) * sin;
                theta += coeff(format!("thetas({k})")) * sin;
            }
            (phi + h * t, theta + g * t)
        })
        .unzip()
}

/// `SurfaceRZFourier` position at angle pairs `(φ,θ)` (both normalized to one
/// turn). simsopt's series is `R = Σ rc(m,n)·cos(2π(mθ − nfp·n·φ)) + rs·sin(…)`
/// and likewise `Z` with `zs`/`zc`; here `x = R·cos2πφ, y = R·sin2πφ, z = Z`.
fn surface_rz_xyz(
    dofs: &HashMap<String, f64>,
    nfp: i64,
    phi: &[f64],
    theta: &[f64],
) -> Result<Vec<Point>, BoozerDecodeError> {
    #[derive(Clone, Copy)]
    enum Kind {
        Rc,
        Rs,
        Zs,
        Zc,
    }
    let mut modes: Vec<(Kind, f64, f64, f64)> = Vec::with_capacity(dofs.len());
    for (name, &coeff) in dofs {
        let kind = match name.split('(').next() {
            Some("rc") => Kind::Rc,
            Some("rs") => Kind::Rs,
            Some("zs") => Kind::Zs,
            Some("zc") => Kind::Zc,
            _ => {
                return Err(BoozerDecodeError::MalformedField {
                    class: "SurfaceRZFourier".to_string(),
                    field: name.clone(),
                })
            }
        };
        let (m, n) = parse_mode_indices(name).ok_or_else(|| BoozerDecodeError::MalformedField {
            class: "SurfaceRZFourier".to_string(),
            field: name.clone(),
        })?;
        modes.push((kind, m, n, coeff));
    }

    let nfp = nfp as f64;
    Ok(phi
        .iter()
        .zip(theta)
        .map(|(&p, &t)| {
            let mut r = 0.0;
            let mut z = 0.0;
            for &(kind, m, n, coeff) in &modes {
                let angle = TAU * (m * t - nfp * n * p);
                match kind {
                    Kind::Rc => r += coeff * angle.cos(),
                    Kind::Rs => r += coeff * angle.sin(),
                    Kind::Zs => z += coeff * angle.sin(),
                    Kind::Zc => z += coeff * angle.cos(),
                }
            }
            let toroidal = TAU * p;
            [r * toroidal.cos(), r * toroidal.sin(), z]
        })
        .collect())
}

/// Parse the `(m,n)` mode indices out of a name like `rc(1,0)` or `zs(2,-1)`.
fn parse_mode_indices(name: &str) -> Option<(f64, f64)> {
    let inner = name.split_once('(')?.1.strip_suffix(')')?;
    let (m, n) = inner.split_once(',')?;
    Some((m.trim().parse().ok()?, n.trim().parse().ok()?))
}

/// Apply a `RotatedCurve` transform to a centerline, exactly as simsopt does:
/// `out = γ · R` where `R = Rz(φ)ᵀ` and, when `flip`, `R = Rz(φ)ᵀ · diag(1,−1,−1)`
/// (`φ` in radians, points treated as rows).
fn rotate_about_z(points: &[Point], phi: f64, flip: bool) -> Vec<Point> {
    let (cos, sin) = (phi.cos(), phi.sin());
    // `Rz(phi)` transposed, written out directly: rows become columns.
    let mut rotmat = [[cos, sin, 0.0], [-sin, cos, 0.0], [0.0, 0.0, 1.0]];
    if flip {
        // rotmat · diag(1,−1,−1): negate columns 1 and 2.
        for row in &mut rotmat {
            row[1] = -row[1];
            row[2] = -row[2];
        }
    }
    points
        .iter()
        .map(|p| {
            let mut out = [0.0_f64; 3];
            for (j, slot) in out.iter_mut().enumerate() {
                for (i, &component) in p.iter().enumerate() {
                    *slot += component * rotmat[i][j];
                }
            }
            out
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn close(a: [f64; 3], b: [f64; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-12)
    }

    #[test]
    fn only_unsupported_curve_class_is_self_healable() {
        // The one recoverable decode outcome: an unknown curve family (e.g. the
        // finite-build `CurveFilament`) that the Python converter can expand.
        assert!(BoozerDecodeError::UnsupportedCurveClass("CurveFilament".to_string())
            .is_unsupported_curve_class());

        // Every other variant is a malformed/unexpected input: re-running the
        // converter would fail identically, so these stay hard rejects.
        assert!(!BoozerDecodeError::Json(
            serde_json::from_str::<Value>("{").unwrap_err()
        )
        .is_unsupported_curve_class());
        assert!(!BoozerDecodeError::NotSimsonGraph.is_unsupported_curve_class());
        assert!(!BoozerDecodeError::DanglingReference("x".to_string())
            .is_unsupported_curve_class());
        assert!(!BoozerDecodeError::MissingField {
            class: "Coil".to_string(),
            field: "curve".to_string()
        }
        .is_unsupported_curve_class());
        assert!(!BoozerDecodeError::NoBananaCoils.is_unsupported_curve_class());
        assert!(!BoozerDecodeError::NonFinite("coil current".to_string())
            .is_unsupported_curve_class());
    }

    #[test]
    fn all_xyz_fourier_graph_off_the_vacuum_layout_is_refused_not_mis_sliced() {
        // A free-form (CurveXYZFourier) banana run that also carries finite-current
        // proxy/VF coils serializes as an all-CurveXYZFourier graph whose count is
        // not the vacuum layout (20 TF + 10 banana → e.g. +1 proxy +20 VF = 51).
        // The banana block is then no longer the trailing coils, so the decoder
        // must refuse rather than slice the trailing coils (which would render VF
        // coils as bananas). It is a hard reject, not converter-self-healable.
        let coil = json!({
            "@class": "Coil",
            "curve": {"@class": TF_CURVE_CLASS},
            "current": {"@class": "Current", "current": -80000.0},
        });
        let coils = vec![coil; VACUUM_TF_COIL_COUNT + BANANA_COIL_COUNT + 1];
        let root = json!({ "simsopt_objs": { "bs": {"@class": "BiotSavart", "coils": coils} } });

        let err = decode_boozer_surface_json(&root.to_string(), "off_layout.json").unwrap_err();
        assert!(
            matches!(err, BoozerDecodeError::NoBananaCoils),
            "an off-vacuum-layout all-CurveXYZFourier graph must be refused, got {err:?}"
        );
        assert!(
            !err.is_unsupported_curve_class(),
            "the refusal is a hard reject, not a converter self-heal"
        );
    }

    #[test]
    fn deref_chases_refs_and_decodes_numpy_arrays() {
        let root = json!({
            "simsopt_objs": {
                "A": {"@class": "Holder", "v": {"$type": "ref", "value": "B"}},
                "B": {"@module": "numpy", "@class": "array", "dtype": "float64", "data": [1.0, 2.0, 3.0]},
            }
        });
        let graph = Graph::new(&root).unwrap();
        let holder = graph.objs.get("A").unwrap();
        let array = graph
            .f64_array(holder.get("v").unwrap(), "Holder", "v")
            .unwrap();
        assert_eq!(array, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn dangling_reference_is_loud() {
        let root = json!({ "simsopt_objs": { "A": {"v": {"$type": "ref", "value": "missing"}} } });
        let graph = Graph::new(&root).unwrap();
        let v = graph.objs.get("A").unwrap().get("v").unwrap();
        assert!(matches!(
            graph.deref(v),
            Err(BoozerDecodeError::DanglingReference(id)) if id == "missing"
        ));
    }

    #[test]
    fn parse_mode_indices_reads_signed_pairs() {
        assert_eq!(parse_mode_indices("rc(0,0)"), Some((0.0, 0.0)));
        assert_eq!(parse_mode_indices("zs(2,-1)"), Some((2.0, -1.0)));
        assert_eq!(parse_mode_indices("nonsense"), None);
    }

    #[test]
    fn cws_surface_angles_are_a_real_fourier_series() {
        // Constant harmonics (order 0) reproduce themselves at every quadpoint.
        let dofs = HashMap::from([("phic(0)".to_string(), 0.5), ("thetac(0)".to_string(), 0.3)]);
        let (phi, theta) = cws_surface_angles(&dofs, 0, 0.0, 0.0, &[0.0, 0.3, 0.7]);
        assert!(phi.iter().all(|&p| (p - 0.5).abs() < 1e-12));
        assert!(theta.iter().all(|&t| (t - 0.3).abs() < 1e-12));

        // A phis(1) harmonic is sin(2πt); secular H·t adds to phi.
        let dofs = HashMap::from([("phis(1)".to_string(), 1.0)]);
        let (phi, _) = cws_surface_angles(&dofs, 1, 0.0, 2.0, &[0.25]);
        assert!((phi[0] - ((TAU * 0.25).sin() + 2.0 * 0.25)).abs() < 1e-12);
    }

    #[test]
    fn surface_rz_xyz_traces_a_circular_torus() {
        // R0=1, a=0.2 circular torus, nfp=1: theta=0 is the outboard point,
        // theta=1/4 is top of the tube.
        let dofs = HashMap::from([
            ("rc(0,0)".to_string(), 1.0),
            ("rc(1,0)".to_string(), 0.2),
            ("zs(1,0)".to_string(), 0.2),
        ]);
        let pts = surface_rz_xyz(&dofs, 1, &[0.0, 0.0], &[0.0, 0.25]).unwrap();
        assert!(close(pts[0], [1.2, 0.0, 0.0]));
        assert!(close(pts[1], [1.0, 0.0, 0.2]));
    }

    #[test]
    fn rotate_about_z_matches_simsopt_flip_and_rotation() {
        // flip at phi=0 is the stellarator reflection (x,y,z) -> (x,-y,-z).
        let flipped = rotate_about_z(&[[1.0, 2.0, 3.0]], 0.0, true);
        assert!(close(flipped[0], [1.0, -2.0, -3.0]));

        // Under simsopt's row-vector convention `gamma · Rz(phi)^T`, a +pi/2
        // turn sends (1,0,0) -> (0,1,0).
        let rotated = rotate_about_z(&[[1.0, 0.0, 0.0]], std::f64::consts::FRAC_PI_2, false);
        assert!(close(rotated[0], [0.0, 1.0, 0.0]));
    }
}
