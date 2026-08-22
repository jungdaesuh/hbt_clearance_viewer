//! Coil display + as-built geometry, ported from the viewer's `coil_math.js`.
//!
//! All lengths are in metres. [`frames`] and [`u_channel`] are exact ports of the
//! reference `frames()` / `buildUChannel()` (f64 math, pinned by `tests/geom.rs`).
//! [`u_channel`] emits the closed, consistently-wound (outward) as-built metal
//! envelope that Phase 5 feeds to parry3d for signed penetration; [`tube`] is a
//! display-only conductor sweep (never used by clearances or interference).

use crate::coils::{Coil, Point};
use crate::params::{Params, SectionShape};
use glam::DVec3;

/// As-built U-channel wall thickness (m): the Type KK 3 mm channel wall. The
/// single source of truth shared by [`u_channel_from_params`] and its frame-aware
/// sibling [`u_channel_from_params_framed`].
const U_CHANNEL_WALL_M: f64 = 0.003;

// --- Umbilic conductor pack (as-built cross-section) ------------------------
//
// An umbilic coil is a different hardware part from the banana Type KK channel: a
// closed rectangular jacket whose outer width × depth ([`UmbilicSection`]) is
// decoded from the coil file's own `#UMBILIC_SECTION` header, so each candidate
// sweeps its real cross-section. The rendered pack is that outer jacket with a
// wall-inset cavity holding `wire_count` conductor filaments in one or two rows.
// Only the outer jacket W×D is audit-verified — it drives both the swept clearance
// envelope ([`coil_outer_half_extents`]) and the visible pack; the cavity wall and
// filaments are a provisional display estimate (the clearance engine never reads
// the cavity). A coil whose file predates the header falls back to
// [`LEGACY_UMBILIC_SECTION`].

/// Inches → metres, for the drawing-sourced [`LEGACY_UMBILIC_SECTION`].
const INCH_M: f64 = 0.0254;

/// The jacket rendered for an umbilic coil whose file carries no `#UMBILIC_SECTION`
/// line: the original 1.086 × 0.640 in drawing with its seven-strand two-row pack.
/// Present so pre-header umbilic files still render; every current candidate file
/// ships its own section and never falls back to this.
const LEGACY_UMBILIC_SECTION: UmbilicSection = UmbilicSection {
    jacket_w_m: 1.086 * INCH_M,
    jacket_d_m: 0.640 * INCH_M,
    wire_layout: WireLayout::TwoLayer,
    wire_count: 7,
};

/// Display-only umbilic jacket wall (m): the section header carries only the outer
/// W×D, so the rendered cavity is the jacket inset by this wall on every side. 1 mm
/// matches the thin-wall figure in the candidate READMEs; cosmetic only (the
/// clearance envelope uses the outer jacket, never the cavity).
const UMBILIC_JACKET_WALL_M: f64 = 0.001;

/// Smallest cavity half-extent (m) kept when the wall inset would otherwise collapse
/// a very shallow jacket — a fit guard, never reached by the ≥ 7 mm candidate jackets.
const UMBILIC_CAVITY_MIN_HALF_M: f64 = 0.0005;

/// Radial facet count on each rendered filament tube (display-only geometry).
const UMBILIC_FILAMENT_RADIAL_SEGMENTS: usize = 12;

/// Per-point centerline frame, an orthonormal right-handed basis `(tangent,
/// radial, tangential)` with `tangential = tangent × radial`. Field naming
/// mirrors the JS (`T` = tangent, `rad` = radial, `tang` = tangential).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    /// Centerline tangent (forward along the closed polyline), unit length.
    pub tangent: [f64; 3],
    /// Outward radial direction from the winding axis at this point, unit length.
    pub radial: [f64; 3],
    /// In-frame transverse direction `tangent × radial`, unit length.
    pub tangential: [f64; 3],
}

/// How an umbilic conductor pack's strands are stacked across the jacket depth: one
/// centred row ([`WireLayout::SingleLayer`]) or two depth-staggered rows
/// ([`WireLayout::TwoLayer`], e.g. the 4-over-3 seven-strand pack).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireLayout {
    SingleLayer,
    TwoLayer,
}

/// An umbilic coil's cross-section, decoded from its file's `#UMBILIC_SECTION`
/// header. `jacket_w_m` (tangential width) and `jacket_d_m` (radial depth, toward the
/// solenoid) are the audit-verified outer envelope that drives both the swept
/// clearance jacket and the visible pack; `wire_layout`/`wire_count` describe the
/// provisional conductor bundle rendered inside and are display-only. Lengths in
/// metres, `jacket_w_m`/`jacket_d_m` strictly positive, `wire_count ≥ 1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UmbilicSection {
    pub jacket_w_m: f64,
    pub jacket_d_m: f64,
    pub wire_layout: WireLayout,
    pub wire_count: usize,
}

/// A plain triangle mesh in metres: `f32` vertices (GPU + parry3d are both f32)
/// and a flat `[i0, i1, i2, …]` index list (3 indices per triangle).
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

/// Convert a periodic rectangular parameter grid into a closed torus-topology
/// triangle mesh. The point callback is indexed as `(u, v)` over
/// `u_count * v_count` samples and the last ring wraps back to the first ring in
/// both directions.
pub fn wrapped_grid_mesh(
    u_count: usize,
    v_count: usize,
    mut point_at: impl FnMut(usize, usize) -> Point,
) -> Mesh {
    assert!(u_count >= 3, "wrapped grid needs at least three u samples");
    assert!(v_count >= 3, "wrapped grid needs at least three v samples");

    let mut positions = Vec::with_capacity(u_count * v_count);
    for u in 0..u_count {
        for v in 0..v_count {
            positions.push(point_at(u, v).map(|component| component as f32));
        }
    }

    let indices: Vec<u32> = (0..u_count)
        .flat_map(|u| {
            let u2 = (u + 1) % u_count;
            (0..v_count).flat_map(move |v| {
                let v2 = (v + 1) % v_count;
                let a = (u * v_count + v) as u32;
                let b = (u * v_count + v2) as u32;
                let c = (u2 * v_count + v2) as u32;
                let d = (u2 * v_count + v) as u32;
                [a, b, c, a, c, d]
            })
        })
        .collect();

    let mut mesh = Mesh { positions, indices };
    if signed_volume_x6(&mesh) < 0.0 {
        flip_winding(&mut mesh.indices);
    }
    mesh
}

/// Length-safe normalize: divides by `1e-12` whenever `|v| <= 1e-12`, so a
/// degenerate segment yields a near-zero vector rather than NaN. This is not the
/// JS reference exactly: `Math.hypot(...)||1e-12` substitutes `1e-12` only when
/// the length is *exactly* 0, whereas this substitutes it for any `len <= 1e-12`.
/// The divergence is unreachable at real ~mm coil spacing (no segment is that
/// short), so the two agree on every real input.
fn nrm(v: DVec3) -> DVec3 {
    let len = v.length();
    v / if len > 1e-12 { len } else { 1e-12 }
}

/// Per-point frames for a closed centerline, exact port of JS `frames(P, R0)`.
/// `r0` is the winding-surface major radius (m). The tangent is the central
/// difference of the neighbours; the radial points from the on-axis ring point
/// `R0·(cosφ, sinφ, 0)` to the centerline, re-orthogonalised against the tangent.
pub fn frames(points: &[Point], r0: f64) -> Vec<Frame> {
    let n = points.len();
    (0..n)
        .map(|i| {
            let p = DVec3::from(points[i]);
            let prev = DVec3::from(points[(i + n - 1) % n]);
            let next = DVec3::from(points[(i + 1) % n]);
            let tangent = nrm(next - prev);
            let phi = p.y.atan2(p.x);
            let axis = DVec3::new(r0 * phi.cos(), r0 * phi.sin(), 0.0);
            let radial0 = nrm(p - axis);
            let tangential = nrm(tangent.cross(radial0));
            let radial = nrm(tangential.cross(tangent));
            Frame {
                tangent: tangent.to_array(),
                radial: radial.to_array(),
                tangential: tangential.to_array(),
            }
        })
        .collect()
}

/// The per-point sweep frames for `coil`: its supplied design frame when it
/// carries one (umbilic coils), else the winding-axis [`frames`] computed from the
/// centerline and `r0`. The single decision point for "which basis sweeps this
/// coil's cross-section", consulted by every frame-aware sweep so display and
/// clearance never disagree. For a frame-less coil the result is bit-identical to
/// `frames(&coil.points, r0)`, so banana-coil geometry is unchanged.
pub fn coil_frames(coil: &Coil, r0: f64) -> Vec<Frame> {
    match &coil.frames {
        Some(supplied) => supplied.clone(),
        None => frames(&coil.points, r0),
    }
}

/// A coil's swept cross-section extents in metres: half-width along the
/// tangential axis, half-depth along the radial axis, and the radial
/// displacement of the section centre from the centerline (positive outboard).
///
/// Exists as a named type rather than a `(f64, f64, f64)` because the three are
/// the same type and order-dependent: swapping half-depth and offset at a call
/// site is silent, and produces a plausible-looking solid of the wrong size in
/// the code that computes hardware clearances.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SectionExtents {
    /// Half-extent along the tangential (toroidal) axis, m.
    pub half_w: f64,
    /// Half-extent along the radial axis, m, measured from the section centre.
    pub half_d: f64,
    /// Radial displacement of the section centre from the centerline, m,
    /// positive outboard. Zero for a section centred on its conductor.
    pub radial_offset: f64,
}

/// The 8-vertex U-channel cross-section ring `(u, v)` in (tangential, radial)
/// metres, from JS `prof` with half-width `w`, half-depth `h`, wall `t`.
fn profile(w: f64, h: f64, t: f64) -> [(f64, f64); 8] {
    profile_with_radial_halves(w, h, h, t)
}

fn profile_with_radial_halves(w: f64, negative_h: f64, positive_h: f64, t: f64) -> [(f64, f64); 8] {
    [
        (-w, -negative_h),
        (w, -negative_h),
        (w, positive_h),
        (w - t, positive_h),
        (w - t, -negative_h + t),
        (-w + t, -negative_h + t),
        (-w + t, positive_h),
        (-w, positive_h),
    ]
}

/// The 4-vertex **filled** rectangular winding-pack cross-section ring `(u, v)` in
/// (tangential, radial) metres: a sharp-cornered rectangle of half-width `w`
/// (tangential) and half-depth `h` (radial), traced once around the perimeter. The
/// solid Type KK conductor-pack jacket outline — the filled analogue of the hollow
/// U-channel [`profile`].
fn rect_profile(w: f64, h: f64) -> [(f64, f64); 4] {
    rect_profile_with_radial_halves(w, h, h)
}

/// [`rect_profile`] with independent inboard (`negative_h`) and outboard
/// (`positive_h`) radial half-depths, so a section whose centre is displaced from
/// the centerline can be swept. The filled analogue of
/// [`profile_with_radial_halves`].
fn rect_profile_with_radial_halves(w: f64, negative_h: f64, positive_h: f64) -> [(f64, f64); 4] {
    [
        (-w, -negative_h),
        (w, -negative_h),
        (w, positive_h),
        (-w, positive_h),
    ]
}

/// Closed-mesh signed volume (×6) from the divergence theorem over its triangles;
/// positive iff the triangle winding is globally outward. Used to give
/// [`u_channel`] a consistently outward orientation (correct vertex normals for
/// rendering + geometry hygiene) without hand-tracking the profile/sweep
/// handedness. Note: the parry3d interference queries do not read winding, so
/// this orientation is not required for correct clearance/penetration results.
fn signed_volume_x6(m: &Mesh) -> f64 {
    m.indices
        .chunks_exact(3)
        .map(|f| {
            let a = DVec3::from(m.positions[f[0] as usize].map(f64::from));
            let b = DVec3::from(m.positions[f[1] as usize].map(f64::from));
            let c = DVec3::from(m.positions[f[2] as usize].map(f64::from));
            a.dot(b.cross(c))
        })
        .sum()
}

/// Swap the 2nd/3rd index of every triangle, reversing global winding.
fn flip_winding(indices: &mut [u32]) {
    for f in indices.chunks_exact_mut(3) {
        f.swap(1, 2);
    }
}

/// Sweep a closed 2D cross-section `prof` — points `(u, v)` in (tangential,
/// radial) metres — along the closed `coil` with per-point `fr` frames, stitching
/// torus-topology quads (`j2=(j+1)%m`, `i2=(i+1)%n`) into a boundary-free surface
/// of `2·n·m` triangles, winding-normalised globally outward. Shared sweep core of
/// [`u_channel`] and [`winding_pack`]; the per-ring relief variant
/// [`u_channel_inboard_relief`] inlines its own because its profile varies by ring.
fn sweep_closed_profile(coil: &[Point], fr: &[Frame], prof: &[(f64, f64)]) -> Mesh {
    sweep_ring_at(coil, fr, prof.len(), |_| prof)
}

/// Sweep a **station-varying** closed cross-section: `rings[i]` is the profile at
/// `coil[i]`, all of the same vertex count. The generalisation of
/// [`sweep_closed_profile`], which is the constant-`rings` case and stays
/// bit-identical through it. Lets a measured section that changes along the path
/// — a boss on some stations and not others — be swept without the caller
/// hand-stitching topology.
///
/// # Panics
/// If `rings.len() != coil.len()`, or the rings disagree on vertex count, or
/// `rings` is empty. All three are caller bugs that would otherwise produce a
/// silently malformed solid.
pub fn sweep_rings(coil: &[Point], fr: &[Frame], rings: &[Vec<(f64, f64)>]) -> Mesh {
    assert_eq!(
        rings.len(),
        coil.len(),
        "sweep_rings needs one ring per centerline point"
    );
    let m = rings.first().map(Vec::len).unwrap_or(0);
    assert!(m > 0, "sweep_rings needs a non-empty profile");
    assert!(
        rings.iter().all(|r| r.len() == m),
        "every ring must carry the same vertex count"
    );
    sweep_ring_at(coil, fr, m, |i| rings[i].as_slice())
}

/// Shared sweep core: stitch `n × m` ring vertices into a boundary-free
/// torus-topology surface (`j2 = (j+1) % m`, `i2 = (i+1) % n`) of `2·n·m`
/// triangles, winding-normalised globally outward. `ring(i)` supplies station
/// `i`'s profile, which lets the constant and station-varying sweeps share one
/// implementation and therefore one topology.
fn sweep_ring_at<'a>(
    coil: &[Point],
    fr: &[Frame],
    m: usize,
    ring: impl Fn(usize) -> &'a [(f64, f64)],
) -> Mesh {
    let n = coil.len();

    let positions: Vec<[f32; 3]> = (0..n)
        .flat_map(|i| {
            let p = DVec3::from(coil[i]);
            let f = fr[i];
            let tang = DVec3::from(f.tangential);
            let rad = DVec3::from(f.radial);
            ring(i)
                .iter()
                .map(move |&(u, v)| (p + u * tang + v * rad).as_vec3().to_array())
                .collect::<Vec<_>>()
        })
        .collect();

    let indices: Vec<u32> = (0..n)
        .flat_map(|i| {
            let i2 = (i + 1) % n;
            (0..m).flat_map(move |j| {
                let j2 = (j + 1) % m;
                let a = (i * m + j) as u32;
                let b = (i * m + j2) as u32;
                let c = (i2 * m + j2) as u32;
                let d = (i2 * m + j) as u32;
                [a, b, c, a, c, d]
            })
        })
        .collect();

    let mut mesh = Mesh { positions, indices };
    if signed_volume_x6(&mesh) < 0.0 {
        flip_winding(&mut mesh.indices);
    }
    mesh
}

/// As-built U-channel envelope for one closed coil, exact port of JS
/// `buildUChannel`: the closed 8-vertex profile (m vertices, `j2=(j+1)%m`) swept
/// along the closed centerline (`i2=(i+1)%n`) gives a boundary-free torus-topology
/// surface of `2·n·m` triangles. Winding is normalised to globally outward so the
/// mesh is a consistently-oriented closed manifold (correct vertex normals for
/// rendering + geometry hygiene); the parry3d interference queries are
/// surface-crossing distance tests and do not read winding, so this is not
/// required for correct clearances. Lengths in metres: `r0` is the winding major
/// radius, `half_w`/`half_d` the profile half-extents, `wall` the channel wall
/// thickness.
pub fn u_channel(coil: &[Point], r0: f64, half_w: f64, half_d: f64, wall: f64) -> Mesh {
    u_channel_with_frames(coil, &frames(coil, r0), half_w, half_d, wall)
}

/// [`u_channel`] swept with explicit per-point `fr` frames instead of the
/// winding-axis frames [`u_channel`] derives from `r0`. The frame-agnostic core
/// both share; lets a coil's supplied design frame drive the envelope (see
/// [`u_channel_from_params_framed`]). `fr.len()` must equal `coil.len()`.
pub fn u_channel_with_frames(
    coil: &[Point],
    fr: &[Frame],
    half_w: f64,
    half_d: f64,
    wall: f64,
) -> Mesh {
    sweep_closed_profile(coil, fr, &profile(half_w, half_d, wall))
}

/// [`u_channel_with_frames`] with the section displaced radially by
/// `radial_offset` metres (positive = outboard), so a cross-section that is not
/// centred on the centerline can be swept. `radial_offset = 0.0` is bit-identical
/// to [`u_channel_with_frames`].
pub fn u_channel_with_frames_offset(
    coil: &[Point],
    fr: &[Frame],
    section: SectionExtents,
    wall: f64,
) -> Mesh {
    sweep_closed_profile(
        coil,
        fr,
        &profile_with_radial_halves(
            section.half_w,
            section.half_d - section.radial_offset,
            section.half_d + section.radial_offset,
            wall,
        ),
    )
}

/// As-built **filled rectangular winding pack** for one closed coil: the solid Type
/// KK conductor-pack jacket. Sweeps a sharp-cornered rectangle (half-width `half_w`
/// tangential, half-depth `half_d` radial) along the closed centerline with the
/// same [`frames`] transport as [`u_channel`], giving a boundary-free `2·n·4`-
/// triangle surface normalised outward. Lengths in metres; `r0` is the winding
/// major radius. Display-only: the clearance/interference engine reads
/// [`u_channel`], not this, but the two share the same outer envelope so the
/// rendered pack matches the worst-case bracket the clearance model subtracts.
pub fn winding_pack(coil: &[Point], r0: f64, half_w: f64, half_d: f64) -> Mesh {
    winding_pack_with_frames(coil, &frames(coil, r0), half_w, half_d)
}

/// [`winding_pack`] swept with explicit per-point `fr` frames instead of the
/// winding-axis frames [`winding_pack`] derives from `r0`. The frame-agnostic core
/// both share; lets a coil's supplied design frame drive the pack orientation (see
/// [`winding_pack_from_params_framed`]). `fr.len()` must equal `coil.len()`.
pub fn winding_pack_with_frames(coil: &[Point], fr: &[Frame], half_w: f64, half_d: f64) -> Mesh {
    sweep_closed_profile(coil, fr, &rect_profile(half_w, half_d))
}

/// [`winding_pack_with_frames`] with the section displaced radially by
/// `radial_offset` metres (positive = outboard). `radial_offset = 0.0` is
/// bit-identical to [`winding_pack_with_frames`].
pub fn winding_pack_with_frames_offset(
    coil: &[Point],
    fr: &[Frame],
    section: SectionExtents,
) -> Mesh {
    sweep_closed_profile(
        coil,
        fr,
        &rect_profile_with_radial_halves(
            section.half_w,
            section.half_d - section.radial_offset,
            section.half_d + section.radial_offset,
        ),
    )
}

/// As-built U-channel with selected inboard rings shortened to
/// `inboard_half_d`; pass `relief_cylindrical_radius_le` to restrict relief by
/// centerline cylindrical radius. Topology and winding match [`u_channel`].
pub fn u_channel_inboard_relief(
    coil: &[Point],
    r0: f64,
    section: SectionExtents,
    inboard_half_d: f64,
    relief_cylindrical_radius_le: Option<f64>,
    wall: f64,
) -> Mesh {
    u_channel_inboard_relief_with_frames(
        coil,
        &frames(coil, r0),
        section,
        inboard_half_d,
        relief_cylindrical_radius_le,
        wall,
    )
}

fn u_channel_inboard_relief_with_frames(
    coil: &[Point],
    fr: &[Frame],
    section: SectionExtents,
    inboard_half_d: f64,
    relief_cylindrical_radius_le: Option<f64>,
    wall: f64,
) -> Mesh {
    let SectionExtents {
        half_w,
        half_d,
        radial_offset,
    } = section;
    let n = coil.len();
    const PROFILE_VERTEX_COUNT: usize = 8;

    let positions: Vec<[f32; 3]> = (0..n)
        .flat_map(|i| {
            let p = DVec3::from(coil[i]);
            let f = fr[i];
            let tang = DVec3::from(f.tangential);
            let rad = DVec3::from(f.radial);
            let cylindrical_radius = (p.x * p.x + p.y * p.y).sqrt();
            let cylindrical_outward = nrm(DVec3::new(p.x, p.y, 0.0));
            let relief_applies = match relief_cylindrical_radius_le {
                Some(limit) => cylindrical_radius <= limit,
                None => true,
            };
            // The offset displaces the whole section outboard, so an unrelieved
            // ring's inboard extent shrinks by it and the outboard extent grows.
            // A relieved ring instead takes `inboard_half_d` verbatim, because
            // that is documented as an absolute inboard extent from the
            // centerline -- the caller already owns where the relieved face goes.
            let ring_inboard_half_d = if relief_applies {
                inboard_half_d
            } else {
                half_d - radial_offset
            };
            let outboard_half_d = half_d + radial_offset;
            let positive_side_is_inboard = rad.dot(-cylindrical_outward) >= 0.0;
            let negative_h = if positive_side_is_inboard {
                outboard_half_d
            } else {
                ring_inboard_half_d
            };
            let positive_h = if positive_side_is_inboard {
                ring_inboard_half_d
            } else {
                outboard_half_d
            };
            let prof = profile_with_radial_halves(half_w, negative_h, positive_h, wall);
            prof.into_iter()
                .map(move |(u, v)| (p + u * tang + v * rad).as_vec3().to_array())
        })
        .collect();

    let indices: Vec<u32> = (0..n)
        .flat_map(|i| {
            let i2 = (i + 1) % n;
            (0..PROFILE_VERTEX_COUNT).flat_map(move |j| {
                let j2 = (j + 1) % PROFILE_VERTEX_COUNT;
                let a = (i * PROFILE_VERTEX_COUNT + j) as u32;
                let b = (i * PROFILE_VERTEX_COUNT + j2) as u32;
                let c = (i2 * PROFILE_VERTEX_COUNT + j2) as u32;
                let d = (i2 * PROFILE_VERTEX_COUNT + j) as u32;
                [a, b, c, a, c, d]
            })
        })
        .collect();

    let mut mesh = Mesh { positions, indices };
    if signed_volume_x6(&mesh) < 0.0 {
        flip_winding(&mut mesh.indices);
    }
    mesh
}

/// [`u_channel`] with the viewer's parameters: `half_w = bracket_w_mm/2000`,
/// `half_d = bracket_d_mm/2000`, displaced radially by `bracket_d_offset_mm/1000`,
/// `wall = 0.003 m`, `r0 = winding_r0` (so the frame follows the active `Params`;
/// `Params::default` is still the Type KK 46.1772 x 16.256 mm channel with a 3 mm
/// wall and a centred section, but a loaded artifact usually overrides it).
pub fn u_channel_from_params(coil: &[Point], params: &Params) -> Mesh {
    u_channel_with_frames_offset(
        coil,
        &frames(coil, params.winding_r0),
        params_section(params),
        U_CHANNEL_WALL_M,
    )
}

/// Outer half-extents `(half_w tangential, half_d radial, radial_offset)` of a coil's as-built
/// metal envelope, in metres, resolved by family: a banana coil takes the active
/// `Params` bracket size; an umbilic coil resolves, in precedence order, an
/// explicit `Params` `umb_jacket_{w,d}_mm` override (what-if re-laid jacket
/// audits) > the coil's own `#UMBILIC_SECTION` header > the as-built legacy
/// jacket. The single source of truth for "how big is this coil's envelope",
/// shared by the clearance U-channel and the as-built pack so display and
/// clearance never disagree on outer size.
fn coil_outer_half_extents(coil: &Coil, params: &Params) -> SectionExtents {
    if coil.is_umbilic() {
        // An umbilic jacket is centred on its own centerline; the banana bracket
        // offset is a banana-section property and must not leak onto it.
        let section = resolved_umbilic_section(coil, params);
        SectionExtents {
            half_w: section.jacket_w_m / 2.0,
            half_d: section.jacket_d_m / 2.0,
            radial_offset: 0.0,
        }
    } else {
        SectionExtents {
            half_w: params.bracket_w_mm / 2000.0,
            half_d: params.bracket_d_mm / 2000.0,
            radial_offset: params.bracket_d_offset_mm / 1000.0,
        }
    }
}

/// The banana [`SectionExtents`] the active `Params` describe, in metres. The one
/// place `Params`' millimetre bracket fields become geometry.
fn params_section(params: &Params) -> SectionExtents {
    SectionExtents {
        half_w: params.bracket_w_mm / 2000.0,
        half_d: params.bracket_d_mm / 2000.0,
        radial_offset: params.bracket_d_offset_mm / 1000.0,
    }
}

/// The [`UmbilicSection`] driving a coil's umbilic pack and clearance envelope: its
/// file-supplied section when present, else [`LEGACY_UMBILIC_SECTION`]. Only
/// meaningful for umbilic coils; callers gate on [`Coil::is_umbilic`] first.
fn umbilic_section(coil: &Coil) -> UmbilicSection {
    coil.section.unwrap_or(LEGACY_UMBILIC_SECTION)
}

/// The effective umbilic section for the current audit: preserve the coil's
/// supplied wire topology while applying any what-if outer-jacket dimensions.
fn resolved_umbilic_section(coil: &Coil, params: &Params) -> UmbilicSection {
    let mut section = umbilic_section(coil);
    if let Some(width_mm) = params.umb_jacket_w_mm {
        section.jacket_w_m = width_mm / 1000.0;
    }
    if let Some(depth_mm) = params.umb_jacket_d_mm {
        section.jacket_d_m = depth_mm / 1000.0;
    }
    section
}

/// [`u_channel_from_params`] resolving both the frame (via [`coil_frames`]) and the
/// outer size (via [`coil_outer_half_extents`]) by coil family: an umbilic coil is
/// swept with its supplied design frame at its narrower umbilic jacket size; a
/// frame-less banana/CSV coil gets the winding-axis frame at `params.winding_r0`
/// and the `Params` bracket size, identical to [`u_channel_from_params`]. The
/// clearance/interference engine builds every coil envelope through this, so each
/// coil's true cross-section orientation *and* extent flow into signed penetration.
pub fn u_channel_from_params_framed(coil: &Coil, params: &Params) -> Mesh {
    if let Some(mesh) = measured_sweep(coil, params) {
        return mesh;
    }
    u_channel_with_frames_offset(
        &coil.points,
        &coil_frames(coil, params.winding_r0),
        coil_outer_half_extents(coil, params),
        U_CHANNEL_WALL_M,
    )
}

/// Append `other`'s triangles to `into`, rebasing its indices.
///
/// The result is a multi-component mesh, which is exactly what a coil plus its
/// bolted-on clamps is. parry3d's surface-crossing distance queries do not
/// require a single component, and containment is well defined as "inside any
/// component" provided each one is closed — see
/// [`crate::step_shape::Accessory::watertight`] for the one that is not.
fn append_mesh(into: &mut Mesh, other: Mesh) {
    let base = into.positions.len() as u32;
    into.positions.extend(other.positions);
    into.indices
        .extend(other.indices.into_iter().map(|i| i + base));
}

/// A coil's audited-and-rendered solid, with the verdict on its accessories.
///
/// `mesh` is what the clearance engine audits and what the viewer draws — one
/// solid, so the two cannot disagree about what "the coil" is.
#[derive(Debug, Clone)]
pub struct CoilAssembly {
    pub mesh: Mesh,
    /// The accessories that could NOT be carried: replayed onto this coil they
    /// penetrate its own conductor (`(name, penetrating vertex count)`), so
    /// fusing them would make `mesh` self-intersecting and every penetration
    /// depth measured against it an artifact. Empty means the accessories are
    /// fused into `mesh`.
    ///
    /// NON-CONSERVATIVE, deliberately and by user decision: a degraded coil's
    /// hardware and coil↔coil GAPS exclude the clamp bodies, which stand
    /// 30.9–35.9 mm proud of the conductor on the generating design. The
    /// alternative — keeping clamps whose replayed position is known-invalid —
    /// fabricates geometry in both directions. Every path that consumes this
    /// must surface the verdict, not swallow it: the report carries it
    /// ([`crate::interference::InterferenceReport::degraded`]), the app logs
    /// it, and the offline examples print it.
    pub clashing_accessories: Vec<(String, usize)>,
    /// The ORIENTED trimesh of `mesh`, when this constructor already had to
    /// build one — i.e. exactly the degraded measured-shape case, where the
    /// clash check's conductor trimesh IS the final solid's. `None` when
    /// `mesh` differs from what was checked (fused) or no check ran
    /// (parametric/umbilic). Callers that need a trimesh (the report cache)
    /// reuse this instead of paying the dominant build cost twice.
    pub oriented: Option<std::sync::Arc<parry3d::shape::TriMesh>>,
}

/// The whole coil as it is built: the swept section **plus** the accessory
/// solids that bolt to it (the inlet and the eight joint clamps) — but only
/// when they actually seat clear of the conductor.
///
/// The accessories are rigid bodies replanted by arc-length fraction, and the
/// reconstructed conductor near the parting joints (exactly where the clamps
/// mount, and exactly where turn stations were rejected and interpolated)
/// deviates from the delivered CAD by millimetres. Flush-mounted clamps
/// therefore interpenetrate the reconstruction on every input measured so far,
/// generating centerline included. Shipping that self-intersecting solid gave
/// artifact `cc_min = 0.0` readings, so a coil whose accessories clash is
/// audited and drawn **conductor-only**, with the clash reported in
/// [`CoilAssembly::clashing_accessories`] rather than swallowed.
///
/// Under [`SectionShape::Parametric`] there are no accessories and `mesh` is
/// exactly [`u_channel_from_params_framed`], so every historical audit is
/// unchanged.
pub fn coil_assembly_from_params_framed(coil: &Coil, params: &Params) -> CoilAssembly {
    let mut mesh = u_channel_from_params_framed(coil, params);
    if coil.is_umbilic() || params.section_shape != SectionShape::MeasuredStep52mm {
        return CoilAssembly {
            mesh,
            clashing_accessories: Vec::new(),
            oriented: None,
        };
    }
    let fr = coil_frames(coil, params.winding_r0);
    // One trimesh build serves both the clash check and (in the degraded case)
    // the caller's audit — never two.
    let sweep_tm = std::sync::Arc::new(
        crate::interference::oriented_target_trimesh(&mesh)
            .unwrap_or_else(|e| panic!("conductor sweep TriMesh for coil {}: {e:?}", coil.id)),
    );
    let clashing = crate::step_shape::interpenetrating_accessories_against(
        &sweep_tm,
        &crate::step_shape::MEASURED,
        &coil.points,
        &fr,
    );
    if clashing.is_empty() {
        for (_, accessory) in
            crate::step_shape::accessory_meshes(&crate::step_shape::MEASURED, &coil.points, &fr)
        {
            append_mesh(&mut mesh, accessory);
        }
        return CoilAssembly {
            mesh,
            clashing_accessories: clashing,
            oriented: None,
        };
    }
    CoilAssembly {
        mesh,
        clashing_accessories: clashing,
        oriented: Some(sweep_tm),
    }
}

/// [`coil_assembly_from_params_framed`] when the clash verdict is ALREADY
/// known (from the audit cache): builds only the mesh, skipping the clash
/// check and its ORIENTED trimesh — the ~30–165 ms that dominates the
/// constructor. The verdict is pure in `(coil, params)`, so a cached one is
/// exactly as authoritative as a fresh one; passing a verdict computed for
/// different inputs is a caller bug and produces a solid that disagrees with
/// the audit.
pub fn coil_assembly_mesh_with_verdict(
    coil: &Coil,
    params: &Params,
    clashing_accessories: &[(String, usize)],
) -> Mesh {
    let mut mesh = u_channel_from_params_framed(coil, params);
    if coil.is_umbilic() || params.section_shape != SectionShape::MeasuredStep52mm {
        return mesh;
    }
    if clashing_accessories.is_empty() {
        let fr = coil_frames(coil, params.winding_r0);
        for (_, accessory) in
            crate::step_shape::accessory_meshes(&crate::step_shape::MEASURED, &coil.points, &fr)
        {
            append_mesh(&mut mesh, accessory);
        }
    }
    mesh
}

/// The measured-shape sweep for this coil, or `None` when the parametric outline
/// applies.
///
/// The measured section is a real hollow U-channel with real walls, so it *is*
/// both the display solid and the clearance envelope — there is no second,
/// separately-derived envelope to keep in step. That is why the same function
/// serves [`u_channel_from_params_framed`] and
/// [`winding_pack_from_params_framed`]: under
/// [`SectionShape::MeasuredStep52mm`] the viewer draws exactly what it audits.
///
/// Umbilic coils are never measured-shape: the table is a banana-coil section,
/// and an umbilic jacket has its own `#UMBILIC_SECTION` contract.
fn measured_sweep(coil: &Coil, params: &Params) -> Option<Mesh> {
    if coil.is_umbilic() || params.section_shape != SectionShape::MeasuredStep52mm {
        return None;
    }
    Some(crate::step_shape::sweep_measured(
        &crate::step_shape::MEASURED,
        &coil.points,
        &coil_frames(coil, params.winding_r0),
    ))
}

/// [`winding_pack`] with the viewer's parameters: `half_w = bracket_w_mm/2000`,
/// `half_d = bracket_d_mm/2000`, displaced radially by `bracket_d_offset_mm/1000`,
/// `r0 = winding_r0` (`Params::default` is the Type KK 46.1772 x 16.256 mm outer
/// jacket, centred). The filled-rectangle analogue of
/// [`u_channel_from_params`], for the as-built solid coil display.
pub fn winding_pack_from_params(coil: &[Point], params: &Params) -> Mesh {
    winding_pack_with_frames_offset(
        coil,
        &frames(coil, params.winding_r0),
        params_section(params),
    )
}

/// The umbilic cavity half-extents `(tangential, radial)` in metres: the outer
/// jacket inset by [`UMBILIC_JACKET_WALL_M`] on every side, floored at
/// [`UMBILIC_CAVITY_MIN_HALF_M`] so a shallow jacket still yields a valid cavity.
fn umbilic_cavity_half_extents(section: UmbilicSection) -> (f64, f64) {
    (
        (section.jacket_w_m / 2.0 - UMBILIC_JACKET_WALL_M).max(UMBILIC_CAVITY_MIN_HALF_M),
        (section.jacket_d_m / 2.0 - UMBILIC_JACKET_WALL_M).max(UMBILIC_CAVITY_MIN_HALF_M),
    )
}

/// The umbilic conductor filament centres `(u, v)` in (tangential, radial) metres and
/// their shared radius, packed into the wall-inset cavity per the section's layout:
/// `wire_count` strands in one centred row ([`WireLayout::SingleLayer`]), or split
/// into two depth-staggered rows — bottom `⌈n/2⌉`, top `⌊n/2⌋` (e.g. the 4-over-3
/// seven-strand pack) ([`WireLayout::TwoLayer`]). Each strand's radius is half its
/// row pitch, capped so both rows fit the cavity depth, so every strand stays inside
/// the cavity. Display-only (the conductor pack is provisional).
fn umbilic_filaments(section: UmbilicSection) -> (Vec<(f64, f64)>, f64) {
    let (cav_w, cav_d) = umbilic_cavity_half_extents(section);
    let n = section.wire_count.max(1);
    // Evenly-spaced centres for `count` strands across the full cavity width `2·cav_w`
    // at row depth `v`; strand radius is half the pitch (`cav_w / count`).
    let row = |count: usize, v: f64| -> Vec<(f64, f64)> {
        let pitch = 2.0 * cav_w / count as f64;
        (0..count)
            .map(|k| (-cav_w + pitch * (k as f64 + 0.5), v))
            .collect()
    };
    match section.wire_layout {
        WireLayout::SingleLayer => {
            let radius = (cav_w / n as f64).min(cav_d);
            (row(n, 0.0), radius)
        }
        WireLayout::TwoLayer => {
            let n_bottom = n.div_ceil(2);
            let n_top = n / 2;
            let radius = (cav_w / n_bottom as f64).min(cav_d / 2.0);
            // Rows hug the cavity walls and meet at mid-depth (`v = ±(cav_d − r)`).
            let v_off = cav_d - radius;
            let mut centers = row(n_bottom, -v_off);
            if n_top > 0 {
                centers.extend(row(n_top, v_off));
            }
            (centers, radius)
        }
    }
}

/// `coil` shifted by `(u, v)` metres in its per-point `fr` frame (tangential `u`,
/// radial `v`): the centreline one umbilic filament is swept around.
fn offset_centerline(coil: &[Point], fr: &[Frame], u: f64, v: f64) -> Vec<Point> {
    coil.iter()
        .zip(fr)
        .map(|(&p, f)| {
            (DVec3::from(p) + u * DVec3::from(f.tangential) + v * DVec3::from(f.radial)).to_array()
        })
        .collect()
}

/// Concatenate meshes into one, re-basing each part's indices onto the running
/// vertex count. Used to assemble the umbilic pack from its jacket and filament
/// sweeps; the parts keep their own winding (no re-orientation across the join).
fn merge_meshes(parts: impl IntoIterator<Item = Mesh>) -> Mesh {
    let mut out = Mesh {
        positions: Vec::new(),
        indices: Vec::new(),
    };
    for part in parts {
        let base = out.positions.len() as u32;
        out.positions.extend(part.positions);
        out.indices
            .extend(part.indices.into_iter().map(|i| i + base));
    }
    out
}

/// As-built umbilic conductor pack for one closed coil, swept with the supplied
/// `fr` frames at the given `section`: the hollow rectangular jacket (outer rectangle
/// `section.jacket_w_m` × `section.jacket_d_m` with the wall-inset cavity rectangle
/// carved out — the cavity wall wound inward) plus the [`umbilic_filaments`]
/// conductor tubes, merged into one mesh. Display-only: the clearance engine reads
/// the outer envelope through [`u_channel_from_params_framed`], not this. Lengths in
/// metres.
fn umbilic_pack_with_frames(coil: &[Point], fr: &[Frame], section: UmbilicSection) -> Mesh {
    let jacket_outer = sweep_closed_profile(
        coil,
        fr,
        &rect_profile(section.jacket_w_m / 2.0, section.jacket_d_m / 2.0),
    );
    let (cav_w, cav_d) = umbilic_cavity_half_extents(section);
    let mut cavity_wall = sweep_closed_profile(coil, fr, &rect_profile(cav_w, cav_d));
    // Face the cavity wall into the cavity so the jacket reads as a hollow shell.
    flip_winding(&mut cavity_wall.indices);

    let (centers, radius) = umbilic_filaments(section);
    let filaments = centers.into_iter().map(|(u, v)| {
        tube(
            &offset_centerline(coil, fr, u, v),
            radius,
            UMBILIC_FILAMENT_RADIAL_SEGMENTS,
        )
    });

    merge_meshes([jacket_outer, cavity_wall].into_iter().chain(filaments))
}

/// [`winding_pack_from_params`] resolving the as-built pack by coil family: a
/// banana/CSV coil gets the filled rectangular bracket at the `Params` size and the
/// winding-axis frame, identical to [`winding_pack_from_params`]; an umbilic coil
/// gets its full [`umbilic_pack_with_frames`] cross-section (hollow jacket +
/// wall-inset cavity + `wire_count` filaments, from its resolved
/// [`UmbilicSection`]) swept with its supplied design frame. The As-built display
/// sweep for every coil.
pub fn winding_pack_from_params_framed(coil: &Coil, params: &Params) -> Mesh {
    if let Some(mesh) = measured_sweep(coil, params) {
        return mesh;
    }
    let fr = coil_frames(coil, params.winding_r0);
    if coil.is_umbilic() {
        umbilic_pack_with_frames(&coil.points, &fr, resolved_umbilic_section(coil, params))
    } else {
        winding_pack_with_frames_offset(&coil.points, &fr, coil_outer_half_extents(coil, params))
    }
}

/// [`u_channel_inboard_relief`] with the viewer's parameters and an explicit
/// inboard-side half-depth in millimetres.
pub fn u_channel_inboard_relief_from_params(
    coil: &[Point],
    params: &Params,
    inboard_half_depth_mm: f64,
    cylindrical_radius_le_m: Option<f64>,
) -> Mesh {
    u_channel_inboard_relief(
        coil,
        params.winding_r0,
        params_section(params),
        inboard_half_depth_mm / 1000.0,
        cylindrical_radius_le_m,
        0.003,
    )
}

/// [`u_channel_inboard_relief_from_params`] resolving the sweep frame and outer
/// size by coil family, like [`u_channel_from_params_framed`]. This keeps
/// report-only relief probes from silently converting supplied-frame umbilic
/// coils back into banana-sized, winding-axis channels.
pub fn u_channel_inboard_relief_from_params_framed(
    coil: &Coil,
    params: &Params,
    inboard_half_depth_mm: f64,
    cylindrical_radius_le_m: Option<f64>,
) -> Mesh {
    u_channel_inboard_relief_with_frames(
        &coil.points,
        &coil_frames(coil, params.winding_r0),
        coil_outer_half_extents(coil, params),
        inboard_half_depth_mm / 1000.0,
        cylindrical_radius_le_m,
        U_CHANNEL_WALL_M,
    )
}

/// Uniform Catmull-Rom point on segment `i→i+1` of a closed loop at local
/// parameter `s∈[0,1]` (tension 0), matching THREE.CatmullRomCurve3's
/// `'catmullrom'` mode used by the viewer's tube.
fn catmull_rom(pts: &[DVec3], i: usize, s: f64) -> DVec3 {
    let n = pts.len();
    let p0 = pts[(i + n - 1) % n];
    let p1 = pts[i % n];
    let p2 = pts[(i + 1) % n];
    let p3 = pts[(i + 2) % n];
    let (s2, s3) = (s * s, s * s * s);
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * s
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * s2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * s3)
}

/// Display-only closed conductor tube: a uniform Catmull-Rom (tension 0) through
/// `coil`, swept with a `radial_segments`-gon of `radius` (m). Path-sample count
/// is `max(160, round(n·1.5))` like the viewer. Frames are parallel-transported
/// (Frenet-free) to avoid twist; this is for rendering only — clearances and the
/// interference engine never read it.
pub fn tube(coil: &[Point], radius: f64, radial_segments: usize) -> Mesh {
    let pts: Vec<DVec3> = coil.iter().map(|&p| DVec3::from(p)).collect();
    let n = pts.len();
    let segments = ((n as f64 * 1.5).round() as usize).max(160);

    // Path samples + their tangents, one per segment of the closed sweep.
    let path: Vec<(DVec3, DVec3)> = (0..segments)
        .map(|k| {
            let u = k as f64 / segments as f64 * n as f64;
            let i = u.floor() as usize % n;
            let s = u - u.floor();
            let center = catmull_rom(&pts, i, s);
            let ahead = catmull_rom(&pts, i, (s + 1e-4).min(1.0));
            let behind = catmull_rom(&pts, i, (s - 1e-4).max(0.0));
            (center, nrm(ahead - behind))
        })
        .collect();

    // Parallel-transport an initial normal frame around the loop.
    let seed = if path[0].1.x.abs() < 0.9 {
        DVec3::X
    } else {
        DVec3::Y
    };
    let mut normal = nrm(seed - path[0].1 * seed.dot(path[0].1));
    let mut normals = Vec::with_capacity(segments);
    for k in 0..segments {
        let t = path[k].1;
        normal = nrm(normal - t * normal.dot(t));
        normals.push(normal);
        let t_next = path[(k + 1) % segments].1;
        let axis = t.cross(t_next);
        let axis_len = axis.length();
        if axis_len > 1e-9 {
            let angle = t.dot(t_next).clamp(-1.0, 1.0).acos();
            normal = rotate_about(normal, axis / axis_len, angle);
        }
    }

    let positions: Vec<[f32; 3]> = (0..segments)
        .flat_map(|k| {
            let (center, t) = path[k];
            let nrm_k = normals[k];
            let binormal = nrm(t.cross(nrm_k));
            (0..radial_segments).map(move |g| {
                let a = g as f64 / radial_segments as f64 * std::f64::consts::TAU;
                let offset = nrm_k * (a.cos() * radius) + binormal * (a.sin() * radius);
                (center + offset).as_vec3().to_array()
            })
        })
        .collect();

    let rs = radial_segments;
    let indices: Vec<u32> = (0..segments)
        .flat_map(|k| {
            let k2 = (k + 1) % segments;
            (0..rs).flat_map(move |g| {
                let g2 = (g + 1) % rs;
                let a = (k * rs + g) as u32;
                let b = (k * rs + g2) as u32;
                let c = (k2 * rs + g2) as u32;
                let d = (k2 * rs + g) as u32;
                [a, b, c, a, c, d]
            })
        })
        .collect();

    Mesh { positions, indices }
}

/// Rodrigues rotation of `v` about unit axis `k` by `angle` radians.
fn rotate_about(v: DVec3, k: DVec3, angle: f64) -> DVec3 {
    let (s, c) = angle.sin_cos();
    v * c + k.cross(v) * s + k * (k.dot(v) * (1.0 - c))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f64 = 1e-12;

    /// Every strand of `section`'s pack stays fully inside the wall-inset cavity.
    fn assert_filaments_fit(section: UmbilicSection) {
        let (cav_w, cav_d) = umbilic_cavity_half_extents(section);
        let (centers, radius) = umbilic_filaments(section);
        assert_eq!(
            centers.len(),
            section.wire_count,
            "one strand per wire_count"
        );
        assert!(radius > 0.0, "strand radius must be positive");
        for (u, v) in centers {
            assert!(
                u.abs() + radius <= cav_w + EPS,
                "strand at u={u} (r={radius}) escapes cavity half-width {cav_w}"
            );
            assert!(
                v.abs() + radius <= cav_d + EPS,
                "strand at v={v} (r={radius}) escapes cavity half-depth {cav_d}"
            );
        }
    }

    #[test]
    fn single_layer_filaments_form_one_row_inside_cavity() {
        // floor143-like: 24 × 7 mm jacket, five strands single-layer.
        let section = UmbilicSection {
            jacket_w_m: 0.024,
            jacket_d_m: 0.007,
            wire_layout: WireLayout::SingleLayer,
            wire_count: 5,
        };
        let (centers, _radius) = umbilic_filaments(section);
        assert_eq!(centers.len(), 5);
        assert!(
            centers.iter().all(|(_, v)| v.abs() < EPS),
            "a single layer is one centred row (v = 0)"
        );
        assert_filaments_fit(section);
    }

    #[test]
    fn two_layer_filaments_split_bottom_over_top_inside_cavity() {
        // floor140-like: 26.1 × 14.7 mm jacket, seven strands two-layer (4 over 3).
        let section = UmbilicSection {
            jacket_w_m: 0.0261,
            jacket_d_m: 0.0147,
            wire_layout: WireLayout::TwoLayer,
            wire_count: 7,
        };
        let (centers, _radius) = umbilic_filaments(section);
        let bottom = centers.iter().filter(|(_, v)| *v < 0.0).count();
        let top = centers.iter().filter(|(_, v)| *v > 0.0).count();
        assert_eq!(
            (bottom, top),
            (4, 3),
            "a two-layer seven-strand pack is four over three"
        );
        assert_filaments_fit(section);
    }

    #[test]
    fn legacy_section_fills_without_escaping_its_cavity() {
        // The section-absent fallback must still produce a valid seven-strand pack.
        assert_filaments_fit(LEGACY_UMBILIC_SECTION);
    }
}
