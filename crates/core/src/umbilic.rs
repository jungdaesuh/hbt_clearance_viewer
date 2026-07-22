//! Umbilic-coil loader: a whitespace-delimited centerline that ships its own
//! per-point design frame.
//!
//! Unlike banana coils (a Fourier curve or Boozer surface the viewer samples and
//! then frames against the winding axis), an umbilic coil arrives as an explicit
//! table — one row per centerline sample — carrying position **and** an orthonormal
//! `(tangent, normal, binormal)` frame:
//!
//! ```text
//! # posx posy posz tanx tany tanz normx normy normz binormx binormy binormz
//! 1.070019334 0.0 0.0 -0.0 0.9887 0.1499 -1.0 0.0 -0.0 -0.0 -0.1499 0.9887
//! …
//! ```
//!
//! The supplied frame is the design truth: the coil sweeps across the
//! winding surface (it crosses the on-axis ring radius), so a torus-fit winding-axis
//! frame would mis-orient the conductor where the coil bumps. This decoder maps the
//! supplied frame onto the viewer's [`Frame`] basis once at load time, so every
//! downstream sweep — the As-built pack and the swept-solid clearance envelope —
//! follows the design orientation via [`crate::geom::coil_frames`].
//!
//! Frame mapping (one [`Frame`] per point, see [`Coil::frames`]):
//! - `tangent`    ← supplied `tangent`, unit-normalised;
//! - `radial`     ← supplied `normal`, re-orthogonalised against the tangent (the
//!   0.640 in / 16.256 mm umbilic jacket depth points along the surface normal /
//!   toward the axis);
//! - `tangential` ← `tangent × radial` (the 1.086 in umbilic jacket width; equals
//!   the supplied `binormal` to ~1e-9 in practice, since the table satisfies
//!   `binormal = tangent × normal`).
//!
//! A file may also carry one `#UMBILIC_SECTION` header line naming its own
//! cross-section (`jacket_w_mm`, `jacket_d_mm`, `wire_layout`, `wire_count`), decoded
//! into a [`UmbilicSection`] so each candidate sweeps its real jacket instead of a
//! single hard-coded one. The jacket W×D is authoritative — it drives the clearance
//! envelope — so a present-but-malformed section rejects the file; an absent section
//! falls back to the legacy jacket in [`crate::geom`].
//!
//! The output is a viewer [`BoozerRenderArtifact`] with one frame-carrying coil, so
//! umbilic coils ride the exact same ingest, accumulation, session-restore, and
//! clearance paths as banana artifacts. The frame is the family tag:
//! [`crate::geom::winding_pack_from_params_framed`] renders the section's jacket,
//! wall-inset cavity, and `wire_count`-filament pack, while
//! [`crate::geom::u_channel_from_params_framed`] uses the section's jacket W×D as the
//! clearance envelope.

use crate::geom::{Frame, UmbilicSection, WireLayout};
use crate::render_artifact::{
    BoozerRenderArtifact, BoozerRenderSource, RenderedCoil, ARTIFACT_TYPE, COORDINATE_FRAME,
    SCHEMA_VERSION,
};
use crate::source_hash::sha256_hex;
use crate::Point;
use glam::DVec3;
use std::fmt;

/// Column count of an umbilic frame-table row: position (3) + tangent (3) +
/// normal (3) + binormal (3). The binormal columns are validated as finite but not
/// consumed — the radial/tangential basis is rebuilt from tangent and normal so the
/// stored [`Frame`] is exactly orthonormal regardless of table round-off.
const FRAME_TABLE_COLUMNS: usize = 12;

/// Smallest vector length treated as non-degenerate when normalising a tangent or
/// re-orthogonalising a normal. Real ~mm-spaced samples are far above this; a value
/// at or below it means a collapsed segment or a normal parallel to the tangent,
/// which cannot define a frame and is reported rather than silently fudged.
const MIN_FRAME_VECTOR_LEN: f64 = 1e-9;

/// Upper bound on a section's `wire_count`, enforced when decoding external files.
/// The As-built pack renders one swept tube per strand
/// ([`crate::geom::winding_pack_from_params_framed`]), so an out-of-range count — a
/// typo like `wire_count=1000000000`, or an overflow — would exhaust memory before
/// any useful result. A physical umbilic pack is a handful of strands (the legacy
/// jacket is 7; a ~30 mm jacket holds at most a few dozen ~mm conductors); this cap
/// sits far above any real pack yet rejects absurd values as
/// [`UmbilicDecodeError::MalformedSection`].
const MAX_WIRE_COUNT: usize = 1024;

/// Why an umbilic coil `.txt` could not be turned into a render artifact. The table
/// is external input, so every failure is explicit and located rather than skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UmbilicDecodeError {
    /// No data rows (every line blank or a `#` comment).
    NoData,
    /// Fewer than three centerline points — too few to sweep a closed loop.
    TooFewPoints { count: usize },
    /// A data row did not hold [`FRAME_TABLE_COLUMNS`] finite numbers. `line` is the
    /// 1-based source line; `found` is how many finite leading numbers parsed.
    MalformedRow { line: usize, found: usize },
    /// A row's tangent collapsed, or its normal was parallel to the tangent, so no
    /// orthonormal frame exists at that point. `line` is the 1-based source line.
    DegenerateFrame { line: usize },
    /// A `#UMBILIC_SECTION` header line was present but could not be parsed into a
    /// [`UmbilicSection`] (missing/duplicate key, non-numeric or non-positive
    /// dimension, an out-of-range `wire_count`, or an unknown `wire_layout`). `line`
    /// is the 1-based source line;
    /// `detail` names the offending token or field. The section is authoritative
    /// external input (it drives the clearance envelope), so a broken one rejects
    /// the file rather than silently falling back to the legacy jacket.
    MalformedSection { line: usize, detail: String },
}

impl fmt::Display for UmbilicDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UmbilicDecodeError::NoData => {
                f.write_str("no umbilic coil data rows (file is empty or all comments)")
            }
            UmbilicDecodeError::TooFewPoints { count } => write!(
                f,
                "umbilic coil has {count} point(s); need at least 3 to sweep a closed loop"
            ),
            UmbilicDecodeError::MalformedRow { line, found } => write!(
                f,
                "umbilic coil line {line}: expected {FRAME_TABLE_COLUMNS} numbers \
                 (pos, tangent, normal, binormal), found {found}"
            ),
            UmbilicDecodeError::DegenerateFrame { line } => write!(
                f,
                "umbilic coil line {line}: degenerate frame (zero-length tangent or \
                 normal parallel to tangent)"
            ),
            UmbilicDecodeError::MalformedSection { line, detail } => write!(
                f,
                "umbilic coil line {line}: malformed #UMBILIC_SECTION ({detail})"
            ),
        }
    }
}

impl std::error::Error for UmbilicDecodeError {}

/// Decode an umbilic coil frame table into a single-coil [`BoozerRenderArtifact`].
///
/// `display_name` is the source name used for provenance and the HUD; the coil id is
/// a short token taken from it (the segment before the first `-`/`.`, e.g.
/// `coil1-data-….txt` → `coil1`), so two files load as distinguishable coils.
///
/// Errors are returned, never swallowed: a missing column, a degenerate frame, or an
/// empty file rejects the whole file so the viewer keeps its current dataset rather
/// than rendering a partial coil.
pub fn decode_umbilic_coil_txt(
    text: &str,
    display_name: &str,
) -> Result<BoozerRenderArtifact, UmbilicDecodeError> {
    let mut points: Vec<Point> = Vec::new();
    let mut frames: Vec<Frame> = Vec::new();
    let mut section: Option<UmbilicSection> = None;

    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let line_number = index + 1;
        if let Some(rest) = section_line_body(line) {
            if section.is_some() {
                return Err(UmbilicDecodeError::MalformedSection {
                    line: line_number,
                    detail: "duplicate #UMBILIC_SECTION line".to_string(),
                });
            }
            section = Some(parse_section(rest, line_number)?);
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let row = parse_row(line, line_number)?;
        points.push(row.position);
        frames.push(frame_from_supplied(&row, line_number)?);
    }

    if points.is_empty() {
        return Err(UmbilicDecodeError::NoData);
    }
    if points.len() < 3 {
        return Err(UmbilicDecodeError::TooFewPoints {
            count: points.len(),
        });
    }

    Ok(BoozerRenderArtifact {
        artifact_type: ARTIFACT_TYPE.to_string(),
        schema_version: SCHEMA_VERSION,
        source: BoozerRenderSource {
            display_name: display_name.to_string(),
            source_sha256: sha256_hex(text),
            contract_family: "umbilic_coil".to_string(),
            source_object_class: "UmbilicCoilFrameTable".to_string(),
            conversion_mode: "supplied_frame".to_string(),
            mounting_layout: None,
            retention_worst: None,
            forces: None,
            source_commit: None,
            source_repo: None,
            vacuum_lineage_ok: false,
            finite_current_lineage_ok: false,
            promotion_eligible: false,
        },
        units: "m".to_string(),
        coordinate_frame: COORDINATE_FRAME.to_string(),
        winding_surface: None,
        hardware_contract: None,
        tf_current_ka: None,
        coils: vec![RenderedCoil {
            id: coil_id_from_name(display_name),
            current_a: None,
            points,
            frames: Some(frames),
            section,
        }],
        generated_meshes: Vec::new(),
        flux_surfaces: Vec::new(),
        validation: None,
    })
}

/// One parsed frame-table row: the position and the supplied tangent/normal used to
/// build the [`Frame`]. The binormal is validated as finite during parsing but not
/// retained — the basis is rebuilt from tangent and normal.
struct FrameRow {
    position: Point,
    tangent: DVec3,
    normal: DVec3,
}

/// Parse one non-comment row into its position, tangent, and normal, requiring all
/// [`FRAME_TABLE_COLUMNS`] leading cells to be finite numbers.
fn parse_row(line: &str, line_number: usize) -> Result<FrameRow, UmbilicDecodeError> {
    let mut values = [0.0f64; FRAME_TABLE_COLUMNS];
    let mut found = 0usize;
    for cell in line.split_whitespace() {
        match cell.parse::<f64>() {
            Ok(value) if value.is_finite() => {
                if found < FRAME_TABLE_COLUMNS {
                    values[found] = value;
                }
                found += 1;
            }
            // A non-finite or non-numeric cell ends the leading numeric run; the
            // `found` shortfall below reports the row as malformed.
            _ => break,
        }
    }
    if found < FRAME_TABLE_COLUMNS {
        return Err(UmbilicDecodeError::MalformedRow {
            line: line_number,
            found,
        });
    }
    Ok(FrameRow {
        position: [values[0], values[1], values[2]],
        tangent: DVec3::new(values[3], values[4], values[5]),
        normal: DVec3::new(values[6], values[7], values[8]),
    })
}

/// Map a row's supplied tangent/normal onto the viewer's orthonormal [`Frame`]:
/// unit tangent, radial = the normal with its tangent component removed, and
/// `tangential = tangent × radial`. Rejects a collapsed tangent or a normal parallel
/// to it as a [`UmbilicDecodeError::DegenerateFrame`].
fn frame_from_supplied(row: &FrameRow, line_number: usize) -> Result<Frame, UmbilicDecodeError> {
    let tangent = normalize_or_degenerate(row.tangent, line_number)?;
    let radial =
        normalize_or_degenerate(row.normal - tangent * row.normal.dot(tangent), line_number)?;
    let tangential = tangent.cross(radial);
    Ok(Frame {
        tangent: tangent.to_array(),
        radial: radial.to_array(),
        tangential: tangential.to_array(),
    })
}

fn normalize_or_degenerate(v: DVec3, line_number: usize) -> Result<DVec3, UmbilicDecodeError> {
    let len = v.length();
    if len <= MIN_FRAME_VECTOR_LEN {
        return Err(UmbilicDecodeError::DegenerateFrame { line: line_number });
    }
    Ok(v / len)
}

/// The `key=value …` body of a `#UMBILIC_SECTION` header line, or `None` if `line`
/// is not one. The token must be followed by whitespace or end-of-line, so a longer
/// `#UMBILIC_SECTIONX` comment is not mistaken for a section header.
fn section_line_body(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("#UMBILIC_SECTION")?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

/// Parse a `#UMBILIC_SECTION` body (`key=value …`) into a [`UmbilicSection`].
/// Recognises `jacket_w_mm` and `jacket_d_mm` (finite, positive, mm → m),
/// `wire_layout` (`single_layer`/`two_layer`), and `wire_count`
/// (`1..=`[`MAX_WIRE_COUNT`]); all four are required, and a recognised key given
/// twice is rejected. Any other key (e.g. `wire_count_provisional`) is ignored so the
/// header can carry extra human context. `line` is the 1-based source line for errors.
fn parse_section(body: &str, line: usize) -> Result<UmbilicSection, UmbilicDecodeError> {
    let malformed = |detail: String| UmbilicDecodeError::MalformedSection { line, detail };

    let mut jacket_w_mm: Option<f64> = None;
    let mut jacket_d_mm: Option<f64> = None;
    let mut wire_layout: Option<WireLayout> = None;
    let mut wire_count: Option<usize> = None;

    for token in body.split_whitespace() {
        let (key, value) = token
            .split_once('=')
            .ok_or_else(|| malformed(format!("expected key=value, got '{token}'")))?;
        // A recognised key seen twice fails closed: the section drives the clearance
        // envelope, so a duplicated typo (`jacket_w_mm=24 jacket_w_mm=240`) must not
        // silently overwrite the earlier value.
        match key {
            "jacket_w_mm" => {
                if jacket_w_mm.is_some() {
                    return Err(malformed(format!("duplicate {key}")));
                }
                jacket_w_mm = Some(parse_positive_mm(key, value, line)?);
            }
            "jacket_d_mm" => {
                if jacket_d_mm.is_some() {
                    return Err(malformed(format!("duplicate {key}")));
                }
                jacket_d_mm = Some(parse_positive_mm(key, value, line)?);
            }
            "wire_layout" => {
                if wire_layout.is_some() {
                    return Err(malformed(format!("duplicate {key}")));
                }
                wire_layout = Some(match value {
                    "single_layer" => WireLayout::SingleLayer,
                    "two_layer" => WireLayout::TwoLayer,
                    other => return Err(malformed(format!("unknown wire_layout '{other}'"))),
                });
            }
            "wire_count" => {
                if wire_count.is_some() {
                    return Err(malformed(format!("duplicate {key}")));
                }
                let count: usize = value
                    .parse()
                    .map_err(|_| malformed(format!("wire_count '{value}' is not an integer")))?;
                if count == 0 {
                    return Err(malformed("wire_count must be at least 1".to_string()));
                }
                if count > MAX_WIRE_COUNT {
                    return Err(malformed(format!(
                        "wire_count {count} exceeds maximum {MAX_WIRE_COUNT}"
                    )));
                }
                wire_count = Some(count);
            }
            _ => {} // wire_count_provisional and any future context keys: ignored.
        }
    }

    Ok(UmbilicSection {
        jacket_w_m: jacket_w_mm.ok_or_else(|| malformed("missing jacket_w_mm".to_string()))?
            / 1000.0,
        jacket_d_m: jacket_d_mm.ok_or_else(|| malformed("missing jacket_d_mm".to_string()))?
            / 1000.0,
        wire_layout: wire_layout.ok_or_else(|| malformed("missing wire_layout".to_string()))?,
        wire_count: wire_count.ok_or_else(|| malformed("missing wire_count".to_string()))?,
    })
}

/// Parse a strictly-positive, finite millimetre dimension for `key`.
fn parse_positive_mm(key: &str, value: &str, line: usize) -> Result<f64, UmbilicDecodeError> {
    let mm: f64 = value
        .parse()
        .map_err(|_| UmbilicDecodeError::MalformedSection {
            line,
            detail: format!("{key} '{value}' is not a number"),
        })?;
    if !(mm.is_finite() && mm > 0.0) {
        return Err(UmbilicDecodeError::MalformedSection {
            line,
            detail: format!("{key} must be finite and positive, got '{value}'"),
        });
    }
    Ok(mm)
}

/// A short, human-readable coil id from the source name: the stem's segment before
/// the first `-` or `.` (`coil1-data-….txt` → `coil1`), falling back to `umbilic`
/// when that segment is empty.
fn coil_id_from_name(display_name: &str) -> String {
    let token: String = display_name
        .chars()
        .take_while(|&c| c != '-' && c != '.')
        .collect();
    if token.is_empty() {
        "umbilic".to_string()
    } else {
        token
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal closed square in the z=0 plane with an outward-radial normal at each
    /// corner — enough to exercise parsing and the frame mapping without the full file.
    const SQUARE_TABLE: &str = "\
# posx posy posz tanx tany tanz normx normy normz binormx binormy binormz
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
0.0 -1.0 0.0  1.0 0.0 0.0  0.0 -1.0 0.0  0.0 0.0 1.0
";

    #[test]
    fn decodes_square_table_into_one_frame_carrying_coil() {
        let artifact = decode_umbilic_coil_txt(SQUARE_TABLE, "coil7-data-demo.txt")
            .expect("square table should decode");
        assert_eq!(artifact.coils.len(), 1);
        let coil = &artifact.coils[0];
        assert_eq!(
            coil.id, "coil7",
            "id is the stem token before the first '-'"
        );
        assert_eq!(coil.points.len(), 4);
        let frames = coil.frames.as_ref().expect("umbilic coil carries frames");
        assert_eq!(frames.len(), 4);
        assert_eq!(artifact.source.conversion_mode, "supplied_frame");
        assert_eq!(artifact.coordinate_frame, COORDINATE_FRAME);
        assert!(artifact.generated_meshes.is_empty());
    }

    #[test]
    fn mapped_frame_is_orthonormal_and_right_handed() {
        let artifact =
            decode_umbilic_coil_txt(SQUARE_TABLE, "coil1.txt").expect("table should decode");
        for frame in artifact.coils[0].frames.as_ref().unwrap() {
            let t = DVec3::from(frame.tangent);
            let r = DVec3::from(frame.radial);
            let tg = DVec3::from(frame.tangential);
            assert!((t.length() - 1.0).abs() < 1e-12, "tangent unit length");
            assert!((r.length() - 1.0).abs() < 1e-12, "radial unit length");
            assert!(t.dot(r).abs() < 1e-12, "tangent ⟂ radial");
            // Frame invariant: tangential = tangent × radial (right-handed).
            assert!((tg - t.cross(r)).length() < 1e-12, "tangential = t × r");
        }
    }

    #[test]
    fn slightly_non_orthogonal_normal_is_reorthogonalised() {
        // Normal tilted 5° off-perpendicular toward the tangent; the mapping must
        // still yield an exactly tangent-orthogonal radial.
        let table = "\
# header
1.0 0.0 0.0  0.0 1.0 0.0  0.0871557 0.9961947 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  -0.9961947 0.0871557 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
";
        let artifact = decode_umbilic_coil_txt(table, "c.txt").expect("decode");
        let frame = artifact.coils[0].frames.as_ref().unwrap()[0];
        let t = DVec3::from(frame.tangent);
        let r = DVec3::from(frame.radial);
        assert!(
            t.dot(r).abs() < 1e-12,
            "radial re-orthogonalised against tangent"
        );
    }

    #[test]
    fn rejects_empty_and_comment_only_input() {
        assert_eq!(
            decode_umbilic_coil_txt("\n  \n# only a comment\n", "x.txt"),
            Err(UmbilicDecodeError::NoData)
        );
    }

    #[test]
    fn rejects_too_few_points() {
        let table = "1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0\n";
        assert_eq!(
            decode_umbilic_coil_txt(table, "x.txt"),
            Err(UmbilicDecodeError::TooFewPoints { count: 1 })
        );
    }

    #[test]
    fn rejects_short_row_with_located_error() {
        // Second data row has only 9 columns (binormal missing).
        let table = "\
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
";
        assert_eq!(
            decode_umbilic_coil_txt(table, "x.txt"),
            Err(UmbilicDecodeError::MalformedRow { line: 2, found: 9 })
        );
    }

    #[test]
    fn rejects_normal_parallel_to_tangent() {
        // Normal == tangent everywhere → no radial component survives.
        let table = "\
1.0 0.0 0.0  0.0 1.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  0.0 -1.0 0.0  0.0 0.0 1.0
";
        assert_eq!(
            decode_umbilic_coil_txt(table, "x.txt"),
            Err(UmbilicDecodeError::DegenerateFrame { line: 1 })
        );
    }

    /// A frame table that also carries a `#UMBILIC_SECTION` header — floor143's
    /// audited jacket, including the ignorable `wire_count_provisional` context key.
    const SECTION_TABLE: &str = "\
# candidate=floor143 context line, ignored
#UMBILIC_SECTION jacket_w_mm=24.0 jacket_d_mm=7.0 wire_layout=single_layer wire_count=5 wire_count_provisional=true
# posx posy posz tanx tany tanz normx normy normz binormx binormy binormz
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
";

    #[test]
    fn decodes_umbilic_section_header_onto_the_coil() {
        let artifact =
            decode_umbilic_coil_txt(SECTION_TABLE, "floor143_coil1.txt").expect("decode");
        let section = artifact.coils[0].section.expect("section header decoded");
        assert!(
            (section.jacket_w_m - 0.024).abs() < 1e-12,
            "24 mm width → metres"
        );
        assert!(
            (section.jacket_d_m - 0.007).abs() < 1e-12,
            "7 mm depth → metres"
        );
        assert_eq!(section.wire_layout, WireLayout::SingleLayer);
        assert_eq!(
            section.wire_count, 5,
            "wire_count read; wire_count_provisional key ignored"
        );
    }

    #[test]
    fn absent_section_leaves_the_coil_without_one() {
        // No `#UMBILIC_SECTION` line → `None`, so downstream uses the legacy jacket.
        let artifact = decode_umbilic_coil_txt(SQUARE_TABLE, "coil1.txt").expect("decode");
        assert_eq!(artifact.coils[0].section, None);
    }

    #[test]
    fn rejects_unknown_wire_layout() {
        let table = "\
#UMBILIC_SECTION jacket_w_mm=24.0 jacket_d_mm=7.0 wire_layout=spiral wire_count=5
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
";
        assert!(matches!(
            decode_umbilic_coil_txt(table, "x.txt"),
            Err(UmbilicDecodeError::MalformedSection { line: 1, .. })
        ));
    }

    #[test]
    fn rejects_section_missing_a_required_key() {
        // jacket_d_mm omitted — a present section must be complete, not half-applied.
        let table = "\
#UMBILIC_SECTION jacket_w_mm=24.0 wire_layout=single_layer wire_count=5
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
";
        assert!(matches!(
            decode_umbilic_coil_txt(table, "x.txt"),
            Err(UmbilicDecodeError::MalformedSection { .. })
        ));
    }

    #[test]
    fn rejects_duplicate_recognized_section_key() {
        // jacket_w_mm given twice: last-wins would silently change the swept jacket
        // (24 → 240 mm), so a duplicated recognised key fails closed.
        let table = "\
#UMBILIC_SECTION jacket_w_mm=24.0 jacket_w_mm=240.0 jacket_d_mm=7.0 wire_layout=single_layer wire_count=5
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
";
        assert!(matches!(
            decode_umbilic_coil_txt(table, "x.txt"),
            Err(UmbilicDecodeError::MalformedSection { line: 1, .. })
        ));
    }

    #[test]
    fn rejects_wire_count_above_maximum() {
        // A huge wire_count would allocate one filament tube per strand in the render
        // path; reject it at decode instead of exhausting memory.
        let table = "\
#UMBILIC_SECTION jacket_w_mm=24.0 jacket_d_mm=7.0 wire_layout=single_layer wire_count=1000000000
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
";
        assert!(matches!(
            decode_umbilic_coil_txt(table, "x.txt"),
            Err(UmbilicDecodeError::MalformedSection { line: 1, .. })
        ));
    }

    #[test]
    fn accepts_wire_count_at_maximum_and_rejects_one_above() {
        let table = |count: usize| {
            format!(
                "#UMBILIC_SECTION jacket_w_mm=24.0 jacket_d_mm=7.0 wire_layout=single_layer wire_count={count}
1.0 0.0 0.0  0.0 1.0 0.0  1.0 0.0 0.0  0.0 0.0 1.0
0.0 1.0 0.0  -1.0 0.0 0.0  0.0 1.0 0.0  0.0 0.0 1.0
-1.0 0.0 0.0  0.0 -1.0 0.0  -1.0 0.0 0.0  0.0 0.0 1.0
"
            )
        };
        let at_max = decode_umbilic_coil_txt(&table(MAX_WIRE_COUNT), "x.txt")
            .expect("wire_count at the maximum is accepted");
        assert_eq!(
            at_max.coils[0].section.unwrap().wire_count,
            MAX_WIRE_COUNT,
            "the boundary value is retained, not clamped"
        );
        assert!(matches!(
            decode_umbilic_coil_txt(&table(MAX_WIRE_COUNT + 1), "x.txt"),
            Err(UmbilicDecodeError::MalformedSection { line: 1, .. })
        ));
    }
}
