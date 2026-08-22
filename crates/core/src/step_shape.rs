//! The measured banana-coil shape from the customer sweep STEP.
//!
//! A raw Boozer-surface JSON carries no hardware information, so the *shape* the
//! viewer draws and audits it at is a decision the viewer makes on its behalf.
//! That decision used to be a sharp-cornered rectangle sized by two measured
//! numbers ([`crate::params::STEP_52MM_WIDTH_MM`] /
//! [`crate::params::STEP_52MM_DEPTH_MM`]). It is now the whole measured section:
//! the stepped U-channel outline with its fillets, the station-dependent
//! outboard boss that a constant section cannot carry, and the accessory solids
//! (inlet, joint clamps) that ride the path with it.
//!
//! The table is produced by `tools/extract_step_shape.py` and carries its own
//! receipt — source hashes, station count, tessellation tolerance, and the
//! fidelity of the decimated ring against the full-resolution section. Nothing
//! here asserts a dimension; it replays what was measured.
//!
//! # How much to trust it
//!
//! The instrument is calibrated, not assumed. Pointed at a sweep of the *known*
//! Type KK 46.1772 × 16.256 mm section (`banana_coil_1` of the generated
//! `id_r00p906_…_909_910.step`, a loft through 250 perpendicular stations on this
//! same centerline) it recovers **+0.0125 mm on width and +0.0473 mm on depth**,
//! std 0.012 / 0.041. That residual is flat from 0.1 mm down to 0.004 mm
//! tessellation tolerance, so it is not facet error; the likeliest remainder is
//! the calibration loft's own between-station interpolation, which its
//! provenance does not bound. Treat those figures as an upper bound on this
//! table's error, not as a correction to apply. They are outward — the
//! conservative direction for a clearance envelope. Reproduce with
//! `tools/extract_step_shape.py --calibrate 46.1772x16.256`.
//!
//! Stations the tool could not read unambiguously are *rejected*, not guessed,
//! and [`ShapeProfile::section_at`] interpolates across the gap. Where the coil
//! crown doubles back on itself the two limbs cross one cut plane, and rejecting
//! is the only honest answer available to a plane-cut instrument.
//!
//! The table reconciles with its source receipt to microns once the reference
//! frames are separated. The delivered sweep's frame **rolls** up to ±0.6°
//! against the design winding frame along the run of path (outboard-face
//! slope, the estimator validated by this very reconciliation); a rolled
//! section's ptp extents read fat, ~34 mm of lever per radian on depth. The
//! receipt's `run_of_path_right_section_mm` — clean stations, each de-rolled —
//! measures 52.5675 × 13.1319 mm against the source receipt's 52.5564 × 13.0821
//! plus this instrument's +0.0125 / +0.0473 calibration bias: agreement to
//! 1.5 µm and 3 µm. The shipped rings **keep** the roll (`face_roll_deg` in the
//! receipt carries the track), and they keep the radial (v) centroid track —
//! the boss moves that centroid as *shape*. The tangential (u) placement
//! wander, by contrast, is **removed** to the clean-median seat before
//! shipping: the section's width is constant by construction, so a u-centroid
//! excursion (up to ±11 mm at the turns, the delivery path's smoothing lurch)
//! can only be placement error — and left in, a replayed coil planted whole
//! sections sideways at its turns and collapsed tight coil↔coil gaps to zero,
//! a verdict the source campaign's own exact-BRep audit (cc_min 2.103 mm on
//! the real sweep) refutes. Neighbouring station *outlines* agree to
//! 0.109 mm mean (`neighbour_outline_mm`); the larger per-vertex figure beside
//! it is parameterization slide along the outline, harmless to the swept solid
//! and retained only because it is the metric that catches a reversed ring.
//!
//! # Arc-length replay
//!
//! Stations are indexed by normalized arc length `s ∈ [0, 1)` along the
//! *generating* centerline, anchored at that centerline's index 0 and increasing
//! with index. Replaying the table onto a different design's coil places every
//! feature at the same fraction of that coil's own path. This is a modelling
//! choice, not a measurement: the boss is real hardware whose true location on a
//! coil it was never cut for is unknowable, and `s/L` is the honest stand-in.
//! [`ShapeProfile::landmark_max_z_s`] records where the generating centerline's
//! crown sat so a caller can detect a coil whose parameterization disagrees.
//!
//! Two ways that replay can go wrong quietly, both of which are now measurable:
//!
//! - **The basis.** These rings mean what they say only in the winding-axis
//!   frame at [`ShapeProfile::frame_winding_r0_m`]. Swept at another
//!   `winding_r0` the whole section rotates about the centerline —
//!   [`basis_displacement_mm`] turns that into millimetres (0.51 mm at the
//!   viewer's 0.903 m default against this 0.906 m table, which exceeds the
//!   table's own 0.29 mm ring fidelity).
//! - **The accessories.** They are rigid solids seated at a fixed `s/L`. On
//!   the delivered CAD they stand proud of the conductor by 30.9–35.9 mm; on
//!   the *reconstructed* conductor they interpenetrate on every input measured
//!   so far (the reconstruction interpolates across rejected turn stations —
//!   exactly where the clamps mount). [`interpenetrating_accessories`] detects
//!   that, and [`crate::geom::coil_assembly_from_params_framed`] then audits
//!   and draws the coil conductor-only, carrying the verdict rather than
//!   shipping a self-intersecting solid whose penetration depths read as
//!   artifacts.

use std::sync::LazyLock;

use glam::DVec3;
use serde::Deserialize;

use crate::coils::Point;
use crate::geom::{Frame, Mesh};

/// The committed measurement table, embedded so the shape is available to the
/// web build and to a headless audit without an asset roundtrip.
const MEASURED_JSON: &str = include_str!("../assets/step_shape_profile.json");

/// Schema tag the embedded table must carry; a mismatch is a build-time bug.
const SCHEMA: &str = "banana_step_shape_profile.v1";

/// Millimetres → metres. The table is authored in millimetres (the STEP's own
/// unit); every public accessor here returns metres, matching the rest of `geom`.
const MM_TO_M: f64 = 1.0e-3;

/// One measured cross-section: the ring in section-local `(u, v)` millimetres,
/// where `u` is tangential and `v` is radial (outboard positive).
#[derive(Debug, Clone, Deserialize)]
pub struct Station {
    /// Normalized arc length of this station along the generating centerline.
    pub s: f64,
    /// Tangential extent of the measured outline, mm. Reported, not used to
    /// rebuild the ring — `uv_mm` is the shape.
    pub width_mm: f64,
    /// Radial extent of the measured outline, mm.
    pub depth_mm: f64,
    /// The closed ring, evenly spaced by perimeter arc length and cyclically
    /// aligned to the previous station so consecutive rings correspond.
    pub uv_mm: Vec<[f64; 2]>,
}

/// An accessory solid that rides the path: the inlet, or one of the joint clamps.
#[derive(Debug, Clone, Deserialize)]
pub struct Accessory {
    /// Solid name as declared in the STEP (`inlet`, `Body66`, …).
    pub name: String,
    /// Normalized arc length of the station whose frame `positions_mm` is in.
    pub s: f64,
    /// Triangle vertices in that station's local `(u, v, w)` frame, mm.
    pub positions_mm: Vec<[f64; 3]>,
    /// Flat triangle index list, 3 per triangle.
    pub indices: Vec<u32>,
    /// Whether the tessellated solid closed. A non-watertight accessory is still
    /// rendered; the clearance path reports it rather than trusting a sign.
    pub watertight: bool,
}

/// The `half1`/`half2` manufacturing split.
#[derive(Debug, Clone, Deserialize)]
pub struct PartingLine {
    /// Normalized arc lengths of the joints, measured from where both halves
    /// carry material.
    pub s: Vec<f64>,
    /// Whether the viewer draws it unless an artifact says otherwise. It is a
    /// manufacturing artefact of *this* build, not a conductor feature, so it is
    /// separable without re-measuring.
    pub enabled_by_default: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct Features {
    parting_line: PartingLine,
}

#[derive(Debug, Clone, Deserialize)]
struct Anchor {
    landmark_max_z_s: f64,
    frame_winding_r0_m: f64,
}

#[derive(Debug, Clone, Deserialize)]
struct Section {
    vertex_count: usize,
    stations: Vec<Station>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawProfile {
    schema: String,
    anchor: Anchor,
    section: Section,
    features: Features,
    accessories: Vec<Accessory>,
}

/// The measured shape: a station table plus the solids that ride it.
#[derive(Debug, Clone)]
pub struct ShapeProfile {
    stations: Vec<Station>,
    vertex_count: usize,
    accessories: Vec<Accessory>,
    parting_line: PartingLine,
    landmark_max_z_s: f64,
    frame_winding_r0_m: f64,
}

/// The committed measurement, parsed once.
///
/// # Panics
/// On a malformed or schema-mismatched embedded table. That is a build defect,
/// not a runtime condition: the file ships inside the binary.
pub static MEASURED: LazyLock<ShapeProfile> = LazyLock::new(|| {
    let raw: RawProfile =
        serde_json::from_str(MEASURED_JSON).expect("embedded step_shape_profile.json is malformed");
    assert_eq!(
        raw.schema, SCHEMA,
        "embedded step_shape_profile.json schema mismatch"
    );
    ShapeProfile::from_raw(raw)
});

impl ShapeProfile {
    fn from_raw(raw: RawProfile) -> Self {
        let stations = raw.section.stations;
        assert!(!stations.is_empty(), "profile table has no stations");
        assert!(
            stations.windows(2).all(|w| w[0].s < w[1].s),
            "profile stations must be strictly increasing in s"
        );
        assert!(
            stations
                .iter()
                .all(|st| st.uv_mm.len() == raw.section.vertex_count),
            "every station ring must carry section.vertex_count vertices"
        );
        Self {
            vertex_count: raw.section.vertex_count,
            stations,
            accessories: raw.accessories,
            parting_line: raw.features.parting_line,
            landmark_max_z_s: raw.anchor.landmark_max_z_s,
            frame_winding_r0_m: raw.anchor.frame_winding_r0_m,
        }
    }

    /// Vertices per swept ring.
    pub fn vertex_count(&self) -> usize {
        self.vertex_count
    }

    /// Measured stations, in increasing `s`.
    pub fn stations(&self) -> &[Station] {
        &self.stations
    }

    /// The accessory solids (inlet, joint clamps).
    pub fn accessories(&self) -> &[Accessory] {
        &self.accessories
    }

    /// The `half1`/`half2` parting joints.
    pub fn parting_line(&self) -> &PartingLine {
        &self.parting_line
    }

    /// The winding radius (m) at which [`crate::geom::frames`] reproduces the
    /// basis these rings are expressed in.
    ///
    /// The rings mean what they say only in that basis. Swept at a materially
    /// different `winding_r0` they are silently *rotated* about the centerline —
    /// see [`basis_displacement_mm`], which turns the difference into the
    /// millimetres it actually moves the section by.
    pub fn frame_winding_r0_m(&self) -> f64 {
        self.frame_winding_r0_m
    }

    /// The largest distance any ring vertex sits from the centerline, in metres.
    /// The lever arm the basis rotation acts through.
    fn max_ring_radius_m(&self) -> f64 {
        self.stations
            .iter()
            .flat_map(|st| st.uv_mm.iter())
            .map(|p| (p[0] * p[0] + p[1] * p[1]).sqrt() * MM_TO_M)
            .fold(0.0, f64::max)
    }

    /// Normalized arc length of the generating centerline's highest point. A
    /// coil whose own crown sits far from this is parameterized differently, so
    /// every `s`-placed feature lands somewhere else on it.
    pub fn landmark_max_z_s(&self) -> f64 {
        self.landmark_max_z_s
    }

    /// The section ring at normalized arc length `s`, in `(u, v)` **metres**.
    ///
    /// `s` is taken modulo 1, so the table is periodic across the seam: the last
    /// station interpolates back to the first. Interpolation is per-vertex and
    /// linear, which is well-posed because consecutive rings were cyclically
    /// aligned when measured.
    pub fn section_at(&self, s: f64) -> Vec<(f64, f64)> {
        let s = s.rem_euclid(1.0);
        let n = self.stations.len();
        // Index of the last station at or before `s`; `None` when `s` precedes
        // the first station, which lands in the wrap-around span.
        let hi = self.stations.partition_point(|st| st.s <= s);
        let (a, b, t) = if hi == 0 || hi == n {
            let a = &self.stations[n - 1];
            let b = &self.stations[0];
            let span = 1.0 - a.s + b.s;
            let along = if hi == 0 { 1.0 - a.s + s } else { s - a.s };
            (a, b, if span > 0.0 { along / span } else { 0.0 })
        } else {
            let a = &self.stations[hi - 1];
            let b = &self.stations[hi];
            let span = b.s - a.s;
            (a, b, if span > 0.0 { (s - a.s) / span } else { 0.0 })
        };
        a.uv_mm
            .iter()
            .zip(&b.uv_mm)
            .map(|(p, q)| {
                (
                    (p[0] + (q[0] - p[0]) * t) * MM_TO_M,
                    (p[1] + (q[1] - p[1]) * t) * MM_TO_M,
                )
            })
            .collect()
    }
}

/// How far this coil's swept section moves because it is being swept in a basis
/// computed at `winding_r0` rather than the one the table was measured in, in
/// **millimetres**.
///
/// [`crate::geom::frames`] builds its basis from the winding axis, so the basis
/// depends on `winding_r0`; at a different radius the frame is rotated about the
/// tangent and the whole section rotates with it. This is not an error in the
/// sweep — a design's pack really is oriented by *its own* winding surface — but
/// it means a table measured on one design does not reproduce that design's
/// hardware when replayed under another design's radius.
///
/// Measured on the generating centerline: 0.00 mm at the table's own 0.906 m,
/// 0.51 mm at the viewer's 0.903 m default, 1.02 mm at 0.900 m. The middle
/// figure exceeds the table's own ring fidelity, so this is worth checking
/// rather than assuming.
///
/// Returns `0.0` for a coil with fewer than two points, which has no frame.
pub fn basis_displacement_mm(profile: &ShapeProfile, coil: &[Point], winding_r0: f64) -> f64 {
    if coil.len() < 2 {
        return 0.0;
    }
    let measured = crate::geom::frames(coil, profile.frame_winding_r0_m());
    let replayed = crate::geom::frames(coil, winding_r0);
    let lever = profile.max_ring_radius_m();
    measured
        .iter()
        .zip(&replayed)
        .map(|(a, b)| {
            // Both bases share the tangent, so they differ by a rotation about
            // it; the chord a vertex at `lever` travels is the displacement.
            let da = DVec3::from(a.radial) - DVec3::from(b.radial);
            let dt = DVec3::from(a.tangential) - DVec3::from(b.tangential);
            lever * da.length().max(dt.length())
        })
        .fold(0.0, f64::max)
        / MM_TO_M
}

/// The accessory solids that *interpenetrate* the swept conductor when the
/// table is replayed onto `coil` — the signal that arc-length replay has
/// broken down for this design.
///
/// The accessories are rigid solids seated at a fixed `s/L`. On the generating
/// centerline they sit clear of the conductor, which is what makes them worth
/// auditing. On a centerline shaped differently enough they migrate into it,
/// and a fused assembly would be self-intersecting — the containment walk
/// behind [`crate::interference::PairContact::deepest_mm`] would classify
/// against interior faces and its depths would stop meaning anything, which is
/// why [`crate::geom::coil_assembly_from_params_framed`] refuses to fuse and
/// degrades to conductor-only when this fires.
/// Even one penetrating vertex is that condition; full burial is not even
/// geometrically possible (a ~35 mm block cannot fit inside a 3 mm wall), so a
/// full-burial criterion would never fire. This replaces exactly such a
/// detector, which was doubly vacuous: it demanded full burial, and it asked
/// parry's plain `project_local_point` for `is_inside`, which never reports
/// containment on a `TriMesh` — only `contains_local_point` /
/// `project_local_point_and_get_location` on an ORIENTED mesh do (measured on
/// a unit cube, parry3d 0.28).
///
/// Returns `(name, penetrating_vertex_count)` per offending accessory. Empty
/// is the healthy case. Vertex-based, so a face crossing the conductor without
/// carrying a vertex inside it is not caught; the accessories are tessellated
/// at ~5 mm edges against a 3 mm wall, which makes that window narrow but not
/// zero.
pub fn interpenetrating_accessories(
    profile: &ShapeProfile,
    coil: &[Point],
    fr: &[Frame],
) -> Vec<(String, usize)> {
    let Ok(sweep) =
        crate::interference::oriented_target_trimesh(&sweep_measured(profile, coil, fr))
    else {
        return Vec::new();
    };
    interpenetrating_accessories_against(&sweep, profile, coil, fr)
}

/// [`interpenetrating_accessories`] against a caller-supplied ORIENTED trimesh
/// of the conductor sweep. The trimesh build (pseudo-normals + BVH over a dense
/// measured-shape sweep) is by far the expensive part — measured ~145–165 ms (release, machine-dependent) per
/// 1024-point coil against ~5 ms for everything else — so a caller that already
/// has the sweep trimesh (the assembly constructor does) must not pay for a
/// second one.
pub fn interpenetrating_accessories_against(
    sweep: &parry3d::shape::TriMesh,
    profile: &ShapeProfile,
    coil: &[Point],
    fr: &[Frame],
) -> Vec<(String, usize)> {
    use parry3d::math::Vector;
    use parry3d::query::PointQuery;
    accessory_meshes(profile, coil, fr)
        .into_iter()
        .filter_map(|(name, mesh)| {
            let hits = mesh
                .positions
                .iter()
                .filter(|p| sweep.contains_local_point(Vector::new(p[0], p[1], p[2])))
                .count();
            (hits > 0).then_some((name, hits))
        })
        .collect()
}

/// Normalized cumulative arc length of each point of a **closed** centerline,/// Normalized cumulative arc length of each point of a **closed** centerline,
/// in `[0, 1)`, anchored at index 0 and increasing with index.
///
/// This is the replay convention documented on [`ShapeProfile`]: it is what maps
/// a measured station onto an arbitrary uploaded coil.
pub fn arc_fractions(coil: &[Point]) -> Vec<f64> {
    let n = coil.len();
    if n == 0 {
        return Vec::new();
    }
    let mut cumulative = Vec::with_capacity(n);
    let mut total = 0.0;
    cumulative.push(0.0);
    for i in 0..n {
        let a = DVec3::from(coil[i]);
        let b = DVec3::from(coil[(i + 1) % n]);
        total += (b - a).length();
        if i + 1 < n {
            cumulative.push(total);
        }
    }
    if total <= 0.0 {
        return vec![0.0; n];
    }
    cumulative.iter().map(|c| c / total).collect()
}

/// Sweep the measured section along `coil` with per-point `fr` frames.
///
/// Each ring is the profile sampled at that point's own normalized arc length,
/// so the boss lands at the same fraction of this coil's path as it occupied on
/// the generating one. Topology and winding match
/// [`crate::geom::u_channel`]: a boundary-free torus-topology surface of
/// `2·n·m` triangles, normalised globally outward.
pub fn sweep_measured(profile: &ShapeProfile, coil: &[Point], fr: &[Frame]) -> Mesh {
    let fractions = arc_fractions(coil);
    let rings: Vec<Vec<(f64, f64)>> = fractions.iter().map(|&s| profile.section_at(s)).collect();
    crate::geom::sweep_rings(coil, fr, &rings)
}

/// The accessory solids placed onto `coil`, as `(name, mesh)` in world metres.
///
/// Each accessory was measured in the local frame of the station nearest its
/// centroid; it is replanted at the point of `coil` with the same normalized arc
/// length, using that point's frame. The solid itself is rigid — only its seat
/// moves — so a clamp keeps its true size and shape on any centerline.
pub fn accessory_meshes(
    profile: &ShapeProfile,
    coil: &[Point],
    fr: &[Frame],
) -> Vec<(String, Mesh)> {
    if coil.is_empty() {
        return Vec::new();
    }
    let fractions = arc_fractions(coil);
    profile
        .accessories()
        .iter()
        .map(|acc| {
            let i = nearest_fraction(&fractions, acc.s);
            let origin = DVec3::from(coil[i]);
            let tang = DVec3::from(fr[i].tangential);
            let rad = DVec3::from(fr[i].radial);
            let along = DVec3::from(fr[i].tangent);
            let positions = acc
                .positions_mm
                .iter()
                .map(|p| {
                    (origin + (p[0] * tang + p[1] * rad + p[2] * along) * MM_TO_M)
                        .as_vec3()
                        .to_array()
                })
                .collect();
            (
                acc.name.clone(),
                Mesh {
                    positions,
                    indices: acc.indices.clone(),
                },
            )
        })
        .collect()
}

/// The `half1`/`half2` parting joints as closed section rings on `coil`, in
/// world metres — one polyline per joint, in sweep-ring vertex order.
///
/// Display-only, and deliberately *not* material: the joint is where this
/// particular build was cut in two for manufacture, at an arc-length fraction
/// that means nothing on a centerline it was never cut for. Drawing it as a seam
/// shows the reader a real property of the delivered hardware; sweeping it as
/// geometry would put a fictional discontinuity into the audited solid.
/// [`PartingLine::enabled_by_default`] lets an artifact turn it off without a
/// re-measure.
pub fn parting_rings(profile: &ShapeProfile, coil: &[Point], fr: &[Frame]) -> Vec<Vec<Point>> {
    if coil.is_empty() {
        return Vec::new();
    }
    let fractions = arc_fractions(coil);
    profile
        .parting_line()
        .s
        .iter()
        .map(|&s| {
            let i = nearest_fraction(&fractions, s);
            let origin = DVec3::from(coil[i]);
            let tang = DVec3::from(fr[i].tangential);
            let rad = DVec3::from(fr[i].radial);
            profile
                .section_at(s)
                .into_iter()
                .map(|(u, v)| (origin + u * tang + v * rad).to_array())
                .collect()
        })
        .collect()
}

/// Index of the coil point whose normalized arc length is closest to `s`,
/// measured the short way around the seam.
fn nearest_fraction(fractions: &[f64], s: f64) -> usize {
    let target = s.rem_euclid(1.0);
    let mut best = 0;
    let mut best_gap = f64::INFINITY;
    for (i, &f) in fractions.iter().enumerate() {
        let raw = (f - target).abs();
        let gap = raw.min(1.0 - raw);
        if gap < best_gap {
            best_gap = gap;
            best = i;
        }
    }
    best
}
