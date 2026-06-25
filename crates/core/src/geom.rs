//! Coil display + as-built geometry, ported from the viewer's `coil_math.js`.
//!
//! All lengths are in metres. [`frames`] and [`u_channel`] are exact ports of the
//! reference `frames()` / `buildUChannel()` (f64 math, pinned by `tests/geom.rs`).
//! [`u_channel`] emits the closed, consistently-wound (outward) as-built metal
//! envelope that Phase 5 feeds to parry3d for signed penetration; [`tube`] is a
//! display-only conductor sweep (never used by clearances or interference).

use crate::coils::{Coil, Point};
use crate::params::Params;
use glam::DVec3;

/// As-built U-channel wall thickness (m): the Type KK 3 mm channel wall. The
/// single source of truth shared by [`u_channel_from_params`] and its frame-aware
/// sibling [`u_channel_from_params_framed`].
const U_CHANNEL_WALL_M: f64 = 0.003;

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
    [(-w, -h), (w, -h), (w, h), (-w, h)]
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
    let n = coil.len();
    let m = prof.len();

    let positions: Vec<[f32; 3]> = (0..n)
        .flat_map(|i| {
            let p = DVec3::from(coil[i]);
            let f = fr[i];
            let tang = DVec3::from(f.tangential);
            let rad = DVec3::from(f.radial);
            prof.iter()
                .map(move |&(u, v)| (p + u * tang + v * rad).as_vec3().to_array())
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

/// As-built U-channel with selected inboard rings shortened to
/// `inboard_half_d`; pass `relief_cylindrical_radius_le` to restrict relief by
/// centerline cylindrical radius. Topology and winding match [`u_channel`].
pub fn u_channel_inboard_relief(
    coil: &[Point],
    r0: f64,
    half_w: f64,
    half_d: f64,
    inboard_half_d: f64,
    relief_cylindrical_radius_le: Option<f64>,
    wall: f64,
) -> Mesh {
    let fr = frames(coil, r0);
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
            let ring_inboard_half_d = if relief_applies {
                inboard_half_d
            } else {
                half_d
            };
            let positive_side_is_inboard = rad.dot(-cylindrical_outward) >= 0.0;
            let negative_h = if positive_side_is_inboard {
                half_d
            } else {
                ring_inboard_half_d
            };
            let positive_h = if positive_side_is_inboard {
                ring_inboard_half_d
            } else {
                half_d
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
/// `half_d = bracket_d_mm/2000`, `wall = 0.003 m`, `r0 = winding_r0` (so the
/// frame follows the active `Params`; defaults are the Type KK
/// 46.1772 x 16.256 mm channel with a 3 mm wall).
pub fn u_channel_from_params(coil: &[Point], params: &Params) -> Mesh {
    u_channel(
        coil,
        params.winding_r0,
        params.bracket_w_mm / 2000.0,
        params.bracket_d_mm / 2000.0,
        U_CHANNEL_WALL_M,
    )
}

/// [`u_channel_from_params`] resolving the frame through [`coil_frames`]: a coil
/// that ships its own design frame (umbilic) is swept with that frame; a frame-less
/// coil (banana, CSV) gets the winding-axis frame at `params.winding_r0`, identical
/// to [`u_channel_from_params`]. The clearance/interference engine builds every
/// coil envelope through this, so a coil's true cross-section orientation flows into
/// signed penetration without the engine knowing the coil's provenance.
pub fn u_channel_from_params_framed(coil: &Coil, params: &Params) -> Mesh {
    u_channel_with_frames(
        &coil.points,
        &coil_frames(coil, params.winding_r0),
        params.bracket_w_mm / 2000.0,
        params.bracket_d_mm / 2000.0,
        U_CHANNEL_WALL_M,
    )
}

/// [`winding_pack`] with the viewer's parameters: `half_w = bracket_w_mm/2000`,
/// `half_d = bracket_d_mm/2000`, `r0 = winding_r0` (defaults are the Type KK
/// 46.1772 x 16.256 mm outer jacket). The filled-rectangle analogue of
/// [`u_channel_from_params`], for the as-built solid coil display.
pub fn winding_pack_from_params(coil: &[Point], params: &Params) -> Mesh {
    winding_pack(
        coil,
        params.winding_r0,
        params.bracket_w_mm / 2000.0,
        params.bracket_d_mm / 2000.0,
    )
}

/// [`winding_pack_from_params`] resolving the frame through [`coil_frames`]: an
/// umbilic coil's supplied design frame orients its rendered pack; a frame-less coil
/// gets the winding-axis frame, identical to [`winding_pack_from_params`]. The
/// As-built display sweep for every coil, so umbilic packs render in their true
/// orientation while banana packs are unchanged.
pub fn winding_pack_from_params_framed(coil: &Coil, params: &Params) -> Mesh {
    winding_pack_with_frames(
        &coil.points,
        &coil_frames(coil, params.winding_r0),
        params.bracket_w_mm / 2000.0,
        params.bracket_d_mm / 2000.0,
    )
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
        params.bracket_w_mm / 2000.0,
        params.bracket_d_mm / 2000.0,
        inboard_half_depth_mm / 1000.0,
        cylindrical_radius_le_m,
        0.003,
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
