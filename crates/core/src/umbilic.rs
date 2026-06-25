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
//! The output is a viewer [`BoozerRenderArtifact`] with one frame-carrying coil, so
//! umbilic coils ride the exact same ingest, accumulation, session-restore, and
//! clearance paths as banana artifacts. The frame-carrying coil is the family tag:
//! [`crate::geom::winding_pack_from_params_framed`] renders the umbilic jacket,
//! trapezoid, and seven-filament pack, while
//! [`crate::geom::u_channel_from_params_framed`] uses the matching umbilic jacket
//! envelope for clearance.

use crate::geom::Frame;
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

    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line_number = index + 1;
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
}
