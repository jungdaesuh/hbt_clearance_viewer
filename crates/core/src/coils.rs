use crate::geom::{Frame, UmbilicSection};
use crate::params::STEP_52MM_DEPTH_MM;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::Deserialize;
use std::fmt;

/// A point on a coil centerline, `[x, y, z]` in metres. `f64` (not `f32`) so the
/// engine reproduces the JavaScript reference bit-for-bit — JS numbers are f64.
pub type Point = [f64; 3];

/// One coil: an identifier, its ordered closed centerline polyline, and an
/// optional per-point cross-section [`Frame`] supplied with the design.
///
/// `frames` is the single source of truth for *how this coil's cross-section is
/// oriented*. When `None` (the common case — CSV coils, banana Boozer coils) the
/// sweep falls back to the winding-axis frame derived from the centerline and the
/// active winding radius via [`crate::geom::coil_frames`]. When `Some` (umbilic
/// coils, which ship their own design frame) that supplied frame is used verbatim,
/// so the rendered pack and the swept clearance envelope follow the design's true
/// orientation instead of a torus-fit approximation. One [`Frame`] per centerline
/// point, in centerline order; a present `frames` always has `frames.len() ==
/// points.len()`.
#[derive(Debug, Clone, PartialEq)]
pub struct Coil {
    pub id: String,
    pub points: Vec<Point>,
    pub frames: Option<Vec<Frame>>,
    /// The umbilic cross-section swept along this coil, decoded from its file's
    /// `#UMBILIC_SECTION` header. `Some` only for umbilic coils that carry one;
    /// `None` for banana coils and for umbilic coils whose file predates the header
    /// (those fall back to the legacy jacket in [`crate::geom`]). Independent of the
    /// [`Coil::frames`] family tag: an umbilic coil always has `frames`, but may or
    /// may not carry an explicit `section`.
    pub section: Option<UmbilicSection>,
}

/// Coil source family for selection and coil↔coil classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoilFamily {
    Banana,
    Umbilic,
}

/// Whether a coil pair stays within one family or crosses banana↔umbilic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoilPairFamily {
    SameType(CoilFamily),
    CrossType,
}

impl CoilFamily {
    pub fn from_coil(coil: &Coil) -> Self {
        coil.family()
    }
}

impl CoilPairFamily {
    pub fn from_families(a: CoilFamily, b: CoilFamily) -> Self {
        if a == b {
            Self::SameType(a)
        } else {
            Self::CrossType
        }
    }

    pub fn is_cross_type(self) -> bool {
        matches!(self, Self::CrossType)
    }
}

/// Centerline separation, in metres, below which two swept coil packs overlap on
/// screen instead of merely running near one another: half the 13.08 mm radial pack
/// depth ([`STEP_52MM_DEPTH_MM`]), which is the smaller dimension of every section
/// the viewer sweeps and therefore the binding one. Two centerlines this close
/// sweep solids sharing at least half their depth, so they z-fight rather than graze.
pub const COINCIDENT_CENTERLINE_TOL_M: f64 = 0.5 * STEP_52MM_DEPTH_MM * 1e-3;

impl Coil {
    /// A coil with no supplied design frame: its cross-section sweep uses the
    /// winding-axis frame computed from the centerline and the active winding
    /// radius. The constructor for every frame-less source (CSV, banana Boozer
    /// centerlines, tests); umbilic coils set `frames` directly.
    pub fn new(id: String, points: Vec<Point>) -> Self {
        Self {
            id,
            points,
            frames: None,
            section: None,
        }
    }

    /// `true` for supplied-frame umbilic coils; `false` for frame-less banana coils.
    pub fn is_umbilic(&self) -> bool {
        self.frames.is_some()
    }

    /// Family classification derived from the frame SSOT.
    pub fn family(&self) -> CoilFamily {
        if self.is_umbilic() {
            CoilFamily::Umbilic
        } else {
            CoilFamily::Banana
        }
    }

    /// Whether `other` traces the same centerline as this coil to within `tol_m`:
    /// every point of either polyline lies within `tol_m` of the other polyline, so
    /// the verdict is symmetric and independent of how densely each was sampled. A
    /// coil of fewer than two points sweeps nothing and coincides with nothing.
    /// [`COINCIDENT_CENTERLINE_TOL_M`] is the "the packs overlap on screen" scale.
    pub fn centerline_coincides_with(&self, other: &Coil, tol_m: f64) -> bool {
        if self.points.len() < 2 || other.points.len() < 2 {
            return false;
        }
        let tol_squared = tol_m * tol_m;
        aabbs_within(&self.points, &other.points, tol_m)
            && every_point_within(&self.points, &other.points, tol_squared)
            && every_point_within(&other.points, &self.points, tol_squared)
    }
}

/// Every unordered index pair in `coils` whose centerlines coincide within `tol_m`.
/// Folds each coil's bounds exactly once, so a pair that is not genuinely stacked
/// costs one box-vs-box compare; only surviving pairs pay the symmetric
/// point-to-polyline walk of [`Coil::centerline_coincides_with`].
pub fn coincident_index_pairs(coils: &[&Coil], tol_m: f64) -> Vec<(usize, usize)> {
    let tol_squared = tol_m * tol_m;
    let boxes: Vec<_> = coils.iter().map(|coil| aabb(&coil.points)).collect();
    let mut pairs = Vec::new();
    for i in 0..coils.len() {
        for j in (i + 1)..coils.len() {
            if coils[i].points.len() >= 2
                && coils[j].points.len() >= 2
                && boxes_within(&boxes[i], &boxes[j], tol_m)
                && every_point_within(&coils[i].points, &coils[j].points, tol_squared)
                && every_point_within(&coils[j].points, &coils[i].points, tol_squared)
            {
                pairs.push((i, j));
            }
        }
    }
    pairs
}

/// Whether the two centerlines' axis-aligned bounds come within `tol_m` on every
/// axis. The early-out for [`Coil::centerline_coincides_with`]: one coordinate
/// compare per point is roughly an order of magnitude cheaper than the
/// point-to-segment walk, and coils that share no bounding box are the common case.
/// ([`coincident_index_pairs`] hoists the folds and calls [`boxes_within`] directly.)
fn aabbs_within(a: &[Point], b: &[Point], tol_m: f64) -> bool {
    boxes_within(&aabb(a), &aabb(b), tol_m)
}

/// Whether two already-folded bounds come within `tol_m` on every axis.
fn boxes_within(a: &(Point, Point), b: &(Point, Point), tol_m: f64) -> bool {
    let ((a_min, a_max), (b_min, b_max)) = (a, b);
    (0..3).all(|axis| a_min[axis] - tol_m <= b_max[axis] && b_min[axis] - tol_m <= a_max[axis])
}

/// Axis-aligned bounds of a centerline as `(min, max)`. An empty centerline yields
/// the inverted infinite box, which [`aabbs_within`] rejects.
fn aabb(points: &[Point]) -> (Point, Point) {
    points.iter().fold(
        ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]),
        |(mut min, mut max), point| {
            for axis in 0..3 {
                min[axis] = min[axis].min(point[axis]);
                max[axis] = max[axis].max(point[axis]);
            }
            (min, max)
        },
    )
}

/// Whether every point of `from` lies within `tol_squared` (m^2) of the closed
/// polyline `to`. Stops at the first point that does not, and at the first segment
/// that puts a point inside tolerance, so neither verdict walks more than it must.
fn every_point_within(from: &[Point], to: &[Point], tol_squared: f64) -> bool {
    from.iter().all(|point| {
        closed_segments(to)
            .any(|(a, b)| point_segment_distance_squared(*point, a, b) <= tol_squared)
    })
}

/// The segments of a closed polyline: consecutive pairs plus the wrap from the last
/// point back to the first. Centerlines are closed loops ([`Coil::points`]), so a
/// point near the seam is genuinely near the curve and must not read as far from it.
fn closed_segments(points: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
    let wrap = points
        .last()
        .zip(points.first())
        .map(|(last, first)| (*last, *first));
    points.windows(2).map(|w| (w[0], w[1])).chain(wrap)
}

/// Squared distance from `point` to the segment `a`-`b`, m^2. Squared to keep the
/// inner loop free of `sqrt`; a degenerate (zero-length) segment reduces to the
/// distance to `a`.
fn point_segment_distance_squared(point: Point, a: Point, b: Point) -> f64 {
    let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let ap = [point[0] - a[0], point[1] - a[1], point[2] - a[2]];
    let ab_len_squared = ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2];
    let along = if ab_len_squared > 0.0 {
        ((ap[0] * ab[0] + ap[1] * ab[1] + ap[2] * ab[2]) / ab_len_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let offset = [
        ap[0] - along * ab[0],
        ap[1] - along * ab[1],
        ap[2] - along * ab[2],
    ];
    offset[0] * offset[0] + offset[1] * offset[1] + offset[2] * offset[2]
}

/// An ordered set of coils.
///
/// Order is first-seen order (CSV row order / JSON key order) and is preserved
/// deliberately: the clearance engine iterates coils in this order, so the
/// reported nearest-pair and per-coil neighbour tie-breaks match the reference
/// viewer. Display layers that want a sorted list sort their own view.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CoilSet {
    coils: Vec<Coil>,
}

impl CoilSet {
    /// Wrap coils in their intended iteration order.
    pub fn from_coils(coils: Vec<Coil>) -> Self {
        Self { coils }
    }

    pub fn len(&self) -> usize {
        self.coils.len()
    }

    pub fn is_empty(&self) -> bool {
        self.coils.is_empty()
    }

    /// Coils in first-seen order.
    pub fn iter(&self) -> std::slice::Iter<'_, Coil> {
        self.coils.iter()
    }

    /// The coil with the given id, if present.
    pub fn get(&self, id: &str) -> Option<&Coil> {
        self.coils.iter().find(|c| c.id == id)
    }
}

/// Deserialize from a JSON object `{ "<id>": [[x,y,z], …], … }`, preserving key
/// order (serde_json yields map entries in document order). This is the same
/// shape the reference viewer inlines as `COILS`.
impl<'de> Deserialize<'de> for CoilSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CoilSetVisitor;

        impl<'de> Visitor<'de> for CoilSetVisitor {
            type Value = CoilSet;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map of coil id to an array of [x, y, z] points")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<CoilSet, M::Error> {
                let mut coils = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((id, points)) = map.next_entry::<String, Vec<Point>>()? {
                    coils.push(Coil::new(id, points));
                }
                Ok(CoilSet { coils })
            }
        }

        deserializer.deserialize_map(CoilSetVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hoisted-AABB pair sweep finds exactly the stacked pair — the far coil
    /// joins no pair, and the shared fold does not confuse box identities.
    #[test]
    fn coincident_index_pairs_names_only_the_stacked_pair() {
        let a = circle(64, 0.15, [0.0, 0.0, 0.0]);
        let b = circle(96, 0.15, [0.001, 0.0, 0.0]);
        let far = circle(64, 0.15, [10.0, 0.0, 0.0]);
        let coils = [&a, &b, &far];

        assert_eq!(
            coincident_index_pairs(&coils, COINCIDENT_CENTERLINE_TOL_M),
            vec![(0, 1)],
            "only the two stacked circles may pair; the 10 m circle pairs with nothing"
        );
    }

    /// A closed circular centerline of `samples` points, radius `radius_m`, in the
    /// z = 0 plane, translated by `offset_m`. Stands in for a banana centerline: a
    /// closed loop whose polyline chords sit slightly inside the true curve, which is
    /// exactly the resampling error two loads of one design differ by.
    fn circle(samples: usize, radius_m: f64, offset_m: [f64; 3]) -> Coil {
        let points = (0..samples)
            .map(|i| {
                let angle = std::f64::consts::TAU * i as f64 / samples as f64;
                [
                    offset_m[0] + radius_m * angle.cos(),
                    offset_m[1] + radius_m * angle.sin(),
                    offset_m[2],
                ]
            })
            .collect();
        Coil::new(format!("circle_{samples}"), points)
    }

    #[test]
    fn a_centerline_coincides_with_itself() {
        let coil = circle(128, 0.5, [0.0; 3]);
        assert!(
            coil.centerline_coincides_with(&coil.clone(), COINCIDENT_CENTERLINE_TOL_M),
            "a design loaded twice draws the same curve twice and must be flagged"
        );
    }

    #[test]
    fn a_centerline_shifted_by_twice_the_tolerance_does_not_coincide() {
        let coil = circle(128, 0.5, [0.0; 3]);
        let shifted = circle(128, 0.5, [2.0 * COINCIDENT_CENTERLINE_TOL_M, 0.0, 0.0]);
        assert!(
            !coil.centerline_coincides_with(&shifted, COINCIDENT_CENTERLINE_TOL_M),
            "a 13.1 mm offset separates the packs; only overlap counts as coincident"
        );
        assert!(
            coil.centerline_coincides_with(
                &circle(128, 0.5, [0.5 * COINCIDENT_CENTERLINE_TOL_M, 0.0, 0.0]),
                COINCIDENT_CENTERLINE_TOL_M
            ),
            "a 3.3 mm offset still overlaps the packs and must stay coincident"
        );
    }

    #[test]
    fn the_same_curve_sampled_at_different_densities_coincides() {
        // 128 vs 321 points: no index-wise point comparison can answer this, and the
        // raw Boozer JSON and its viewer sidecar really do resample differently.
        let coarse = circle(128, 0.5, [0.0; 3]);
        let fine = circle(321, 0.5, [0.0; 3]);
        assert!(
            coarse.centerline_coincides_with(&fine, COINCIDENT_CENTERLINE_TOL_M),
            "two samplings of one curve must coincide in both directions"
        );
        assert!(
            fine.centerline_coincides_with(&coarse, COINCIDENT_CENTERLINE_TOL_M),
            "the predicate must be symmetric"
        );
    }

    #[test]
    fn centerlines_with_disjoint_bounding_boxes_do_not_coincide() {
        // Rejected by the AABB early-out, before either polyline walk starts.
        let here = circle(128, 0.5, [0.0; 3]);
        let far = circle(128, 0.5, [10.0, 0.0, 0.0]);
        assert!(!here.centerline_coincides_with(&far, COINCIDENT_CENTERLINE_TOL_M));
    }

    #[test]
    fn neighbouring_coils_one_pack_pitch_apart_do_not_coincide() {
        // The Type KK pack pitch (46.18 mm, `Params::cc_limit_mm`): the tolerance must
        // never confuse a design's own neighbouring coil with a duplicate of it.
        let coil = circle(128, 0.5, [0.0; 3]);
        let neighbour = circle(128, 0.5, [0.0461772, 0.0, 0.0]);
        assert!(!coil.centerline_coincides_with(&neighbour, COINCIDENT_CENTERLINE_TOL_M));
    }

    #[test]
    fn a_centerline_of_fewer_than_two_points_coincides_with_nothing() {
        let stub = Coil::new("stub".to_string(), vec![[0.0; 3]]);
        let circle = circle(128, 0.5, [0.0; 3]);
        assert!(!stub.centerline_coincides_with(&stub.clone(), COINCIDENT_CENTERLINE_TOL_M));
        assert!(!stub.centerline_coincides_with(&circle, COINCIDENT_CENTERLINE_TOL_M));
        assert!(!circle.centerline_coincides_with(&stub, COINCIDENT_CENTERLINE_TOL_M));
    }
}
