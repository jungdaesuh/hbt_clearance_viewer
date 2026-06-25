//! Exact f64 triangle↔triangle predicates: overlap (Möller 1997) and minimum
//! distance with witness points (Ericson closest-point primitives).
//!
//! ## Why this exists
//! parry3d 0.28's *primitive* `Triangle` queries are unreliable on the HBT CAD
//! meshes' high-aspect-ratio (sliver) triangles, in the optimistic direction:
//! - `query::intersection_test` under-detects real crossings (it found 0 of 22
//!   and 0 of 32 genuine coil↔vessel facet crossings that Möller f64 and
//!   python-fcl both confirm);
//! - `query::closest_points` / `distance` mis-measure the gap by up to ~18 mm on
//!   individual sliver pairs.
//!
//! Both were measured on the byte-identical f32 vertex buffers parry itself
//! consumes (see `examples/tri_primitive_probe.rs`), cross-checked against
//! python-fcl and an independent f64 arbiter. The composite TriMesh↔TriMesh
//! dispatch is broken on top of that (it collapses one mesh to a single AABB per
//! BVH leaf). So the interference engine keeps parry only for its sound AABB-BVH
//! spatial index and uses these routines for all leaf-level geometry.
//!
//! ## Precision
//! The CAD/coil meshes are f32. These routines promote vertices to f64 and
//! compute exactly, so they return the true predicate for the as-built f32 mesh
//! (the f64 arbiter they were validated against does the same). Lengths are in
//! the input frame's units (metres for this crate).

/// A point or vector in f64, `[x, y, z]`.
pub type P3 = [f64; 3];

#[inline]
fn sub(a: P3, b: P3) -> P3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
#[inline]
fn add(a: P3, b: P3) -> P3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
#[inline]
fn scale(a: P3, s: f64) -> P3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
#[inline]
fn dot(a: P3, b: P3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[inline]
fn cross(a: P3, b: P3) -> P3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
#[inline]
fn norm(a: P3) -> f64 {
    dot(a, a).sqrt()
}

/// Whether two triangles intersect, by the canonical Möller (1997) test: each
/// triangle must straddle the other's plane, and their overlaps on the
/// plane-intersection line must meet. Coplanar triangles are treated as
/// non-intersecting (a measure-zero case the swept-solid meshes never rely on;
/// any real surface crossing is transverse). A vertex/edge exactly on the other
/// plane (signed distance 0) counts as touching.
pub fn tri_tri_intersect(t1: [P3; 3], t2: [P3; 3]) -> bool {
    // Signed distances of t2's vertices to t1's plane.
    let n1 = cross(sub(t1[1], t1[0]), sub(t1[2], t1[0]));
    let d1 = -dot(n1, t1[0]);
    let dist2 = signed_distances(&t2, n1, d1);
    if same_nonzero_sign(&dist2) {
        return false;
    }
    // Signed distances of t1's vertices to t2's plane.
    let n2 = cross(sub(t2[1], t2[0]), sub(t2[2], t2[0]));
    let d2 = -dot(n2, t2[0]);
    let dist1 = signed_distances(&t1, n2, d2);
    if same_nonzero_sign(&dist1) {
        return false;
    }
    // Coplanar (one triangle lies in the other's plane → all signed distances
    // snapped to 0): the planes share no intersection line, so the projection
    // below would degenerate (n1×n2 ≈ 0, collapsing the overlap test to a single
    // axis). Per the coplanar policy, report no intersection — a coincident touch
    // surfaces instead as a 0 mm gap from `tri_tri_distance`.
    if dist1.iter().all(|&x| x == 0.0) || dist2.iter().all(|&x| x == 0.0) {
        return false;
    }
    // Project both triangles onto the line of intersection of the two planes
    // (the dominant axis of n1×n2 is a faithful proxy parameter) and test the
    // straddle intervals for overlap.
    let axis = cross(n1, n2);
    let index = dominant_axis(axis);
    let i1 = straddle_interval([t1[0][index], t1[1][index], t1[2][index]], dist1);
    let i2 = straddle_interval([t2[0][index], t2[1][index], t2[2][index]], dist2);
    match (i1, i2) {
        (Some((lo1, hi1)), Some((lo2, hi2))) => lo1.max(lo2) <= hi1.min(hi2),
        // A degenerate (zero-area) triangle yields no straddle interval; with no
        // real surface to cross, report no intersection rather than guess.
        _ => false,
    }
}

fn signed_distances(t: &[P3; 3], n: P3, d: f64) -> [f64; 3] {
    // `n` is the un-normalized face normal (`|n| = 2·area`), so `dot(n,v)+d` is the
    // signed perpendicular distance scaled by `|n|`. Snap on a threshold scaled the
    // same way (`EPS_ON_PLANE · |n|`) so the on-plane floor is a true distance —
    // ~0.1 nm here — independent of triangle area. An absolute snap would instead
    // grow its physical reach as triangles shrink (a fixed `x` floor means a
    // perpendicular reach of `x/|n|`), wrongly flattening near misses against the
    // vessel's tiny sliver triangles to coplanar.
    const EPS_ON_PLANE: f64 = 1e-10;
    let snap = EPS_ON_PLANE * norm(n);
    let mut out = [0.0; 3];
    for (slot, &v) in out.iter_mut().zip(t.iter()) {
        let x = dot(n, v) + d;
        *slot = if x.abs() < snap { 0.0 } else { x };
    }
    out
}

fn same_nonzero_sign(d: &[f64; 3]) -> bool {
    (d[0] > 0.0 && d[1] > 0.0 && d[2] > 0.0) || (d[0] < 0.0 && d[1] < 0.0 && d[2] < 0.0)
}

fn dominant_axis(v: P3) -> usize {
    let a = [v[0].abs(), v[1].abs(), v[2].abs()];
    if a[0] >= a[1] && a[0] >= a[2] {
        0
    } else if a[1] >= a[2] {
        1
    } else {
        2
    }
}

/// The interval, along the projection axis, where a triangle crosses the other
/// plane: the projection coordinates of its two plane-crossing edge points (plus
/// any vertex lying exactly on the plane). `proj` are the three vertices'
/// projection coordinates; `dist` their signed plane distances. `None` if fewer
/// than two crossing points exist (a degenerate triangle).
fn straddle_interval(proj: [f64; 3], dist: [f64; 3]) -> Option<(f64, f64)> {
    let mut pts = [0.0; 3];
    let mut count = 0;
    let mut push = |x: f64| {
        if count < 3 {
            pts[count] = x;
            count += 1;
        }
    };
    for (i, j) in [(0usize, 1usize), (1, 2), (2, 0)] {
        if dist[i] * dist[j] < 0.0 {
            let t = dist[i] / (dist[i] - dist[j]);
            push(proj[i] + t * (proj[j] - proj[i]));
        }
    }
    for i in 0..3 {
        if dist[i] == 0.0 {
            push(proj[i]);
        }
    }
    if count < 2 {
        return None;
    }
    let used = &pts[..count];
    Some((
        used.iter().cloned().fold(f64::INFINITY, f64::min),
        used.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
    ))
}

/// Minimum distance between two **disjoint** triangles and the realising closest
/// points `(distance, point_on_t1, point_on_t2)`. The minimum separation of two
/// disjoint convex polytopes is realised on a vertex–face or edge–edge feature
/// pair, so testing all 6 vertex→triangle and 9 edge↔edge features is exhaustive
/// and exact.
///
/// Intersecting triangles are out of contract: callers settle overlap with
/// [`tri_tri_intersect`] first and only read this for disjoint pairs. (A pair
/// crossing through each other's face *interior* has no vertex/edge feature at
/// distance 0, so this would return a positive value, not 0 — which is why the
/// overlap predicate, not a `distance == 0` test, is the source of truth.)
pub fn tri_tri_distance(t1: [P3; 3], t2: [P3; 3]) -> (f64, P3, P3) {
    let mut best = f64::INFINITY;
    let mut wa = t1[0];
    let mut wb = t2[0];
    let mut consider = |d: f64, a: P3, b: P3| {
        if d < best {
            best = d;
            wa = a;
            wb = b;
        }
    };

    for &v in &t1 {
        let on2 = closest_point_on_triangle(v, t2);
        consider(norm(sub(v, on2)), v, on2);
    }
    for &v in &t2 {
        let on1 = closest_point_on_triangle(v, t1);
        consider(norm(sub(v, on1)), on1, v);
    }
    let edges = [(0usize, 1usize), (1, 2), (2, 0)];
    for &(a0, a1) in &edges {
        for &(b0, b1) in &edges {
            let (d, ca, cb) = closest_point_segment_segment(t1[a0], t1[a1], t2[b0], t2[b1]);
            consider(d, ca, cb);
        }
    }
    (best, wa, wb)
}

/// Closest point on triangle `t` to point `p` (Ericson, *Real-Time Collision
/// Detection* §5.1.5): classifies `p` against the triangle's Voronoi regions and
/// returns the closest vertex, edge point, or interior projection.
pub fn closest_point_on_triangle(p: P3, t: [P3; 3]) -> P3 {
    let (a, b, c) = (t[0], t[1], t[2]);
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return add(a, scale(ab, v));
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return add(a, scale(ac, w));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return add(b, scale(sub(c, b), w));
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    add(a, add(scale(ab, v), scale(ac, w)))
}

/// Closest points between segments `[p1, q1]` and `[p2, q2]` (Ericson §5.1.9),
/// returning `(distance, point_on_first, point_on_second)`. Degenerate (point)
/// segments are handled by the clamped fallbacks.
fn closest_point_segment_segment(p1: P3, q1: P3, p2: P3, q2: P3) -> (f64, P3, P3) {
    let d1 = sub(q1, p1);
    let d2 = sub(q2, p2);
    let r = sub(p1, p2);
    let a = dot(d1, d1);
    let e = dot(d2, d2);
    let f = dot(d2, r);
    let clamp01 = |x: f64| x.clamp(0.0, 1.0);

    let (s, t) = if a <= 1e-30 && e <= 1e-30 {
        (0.0, 0.0)
    } else if a <= 1e-30 {
        (0.0, clamp01(f / e))
    } else {
        let c = dot(d1, r);
        if e <= 1e-30 {
            (clamp01(-c / a), 0.0)
        } else {
            let b = dot(d1, d2);
            let denom = a * e - b * b;
            let s = if denom > 1e-30 {
                clamp01((b * f - c * e) / denom)
            } else {
                0.0
            };
            let t_raw = (b * s + f) / e;
            if t_raw < 0.0 {
                (clamp01(-c / a), 0.0)
            } else if t_raw > 1.0 {
                (clamp01((b - c) / a), 1.0)
            } else {
                (s, t_raw)
            }
        }
    };
    let c1 = add(p1, scale(d1, s));
    let c2 = add(p2, scale(d2, t));
    (norm(sub(c1, c2)), c1, c2)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOL: f64 = 1e-9;

    /// Two parallel unit triangles 2 m apart: disjoint, gap exactly 2 m, witness
    /// points straddle the gap.
    #[test]
    fn parallel_triangles_report_exact_gap() {
        let a = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let b = [[0.0, 0.0, 2.0], [1.0, 0.0, 2.0], [0.0, 1.0, 2.0]];
        assert!(!tri_tri_intersect(a, b));
        let (d, pa, pb) = tri_tri_distance(a, b);
        assert!((d - 2.0).abs() < TOL, "gap {d}");
        assert!((pa[2] - 0.0).abs() < TOL && (pb[2] - 2.0).abs() < TOL);
    }

    /// An edge of one triangle pierces the face of the other: intersecting.
    #[test]
    fn edge_through_face_intersects() {
        let face = [[-1.0, -1.0, 0.0], [3.0, -1.0, 0.0], [0.0, 3.0, 0.0]];
        let spear = [[0.25, 0.25, -1.0], [0.25, 0.25, 1.0], [0.6, 0.25, -1.0]];
        assert!(tri_tri_intersect(face, spear));
    }

    /// Coplanar, side-by-side triangles: a real positive gap, no transverse
    /// crossing (coplanar overlap is intentionally reported as non-intersecting).
    #[test]
    fn coplanar_separated_triangles_report_gap_not_overlap() {
        let a = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let b = [[2.0, 0.0, 0.0], [3.0, 0.0, 0.0], [2.0, 1.0, 0.0]];
        assert!(!tri_tri_intersect(a, b));
        let (d, _, _) = tri_tri_distance(a, b);
        assert!((d - 1.0).abs() < TOL, "coplanar edge gap {d}");
    }

    /// Coplanar triangles whose projections overlap on one axis but which are
    /// disjoint on another must NOT be reported as intersecting — the coplanar
    /// policy. Guards the degenerate `n1×n2 ≈ 0` case, where projecting onto a
    /// single dominant axis would otherwise collapse the overlap test to 1-D.
    #[test]
    fn coplanar_axis_overlap_but_separated_is_not_intersection() {
        let a = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        // Same z = 0 plane; x-extent overlaps a's [0,1], but shifted far in +y.
        let b = [[0.5, 5.0, 0.0], [1.5, 5.0, 0.0], [0.5, 6.0, 0.0]];
        assert!(
            !tri_tri_intersect(a, b),
            "coplanar triangles disjoint in y must not be reported as intersecting"
        );
        assert!(
            !tri_tri_intersect(b, a),
            "argument order must not change the verdict"
        );
    }

    /// Two triangles crossing through each other's face *interior* (an X, with
    /// no edge–edge or vertex–face contact) are still detected by the overlap
    /// predicate — the case `tri_tri_distance` cannot see as 0 and the reason
    /// overlap is settled by [`tri_tri_intersect`], not a distance test.
    #[test]
    fn transverse_interior_crossing_is_detected() {
        let a = [[-1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        let b = [[0.0, -1.0, 0.3], [0.0, 1.0, 0.3], [0.0, 0.0, -1.0]];
        assert!(tri_tri_intersect(a, b));
    }

    /// Vertex-to-vertex nearest feature: gap is the vertex separation.
    #[test]
    fn vertex_to_vertex_distance() {
        let a = [[0.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, -1.0, 0.0]];
        let b = [[0.5, 0.0, 0.0], [1.5, 0.0, 0.0], [0.5, 1.0, 0.0]];
        let (d, _, _) = tri_tri_distance(a, b);
        assert!((d - 0.5).abs() < TOL, "vertex gap {d}");
    }

    /// A near-grazing transverse pass (shallow but real) is detected — the regime
    /// parry's primitive intersection_test misses on the vessel.
    #[test]
    fn shallow_transverse_crossing_is_detected() {
        let face = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]];
        // Spear dipping 10 µm below the face plane through the interior.
        let spear = [[0.0, 0.0, 1.0], [-0.1, 0.0, -1e-5], [0.1, 0.0, -1e-5]];
        assert!(tri_tri_intersect(face, spear));
    }

    /// A coil triangle piercing a real-scale **sliver** target triangle (1 mm ×
    /// 25 µm, `|n| ≈ 2.5e-8` — the vessel's worst tessellation) at a ±10 µm
    /// straddle must be detected. This guards the relative on-plane snap: an
    /// absolute `1e-12` snap reaches `1e-12/|n| ≈ 40 µm` on this sliver, which
    /// would flatten the straddle to "coplanar" and miss the crossing.
    #[test]
    fn shallow_crossing_of_a_sliver_target_is_detected() {
        let sliver = [[0.0, 0.0, 0.0], [1e-3, 0.0, 0.0], [0.5e-3, 2.5e-5, 0.0]];
        // Edge pierces the sliver interior near its centroid, straddling z=0 ±10 µm.
        let crosser = [
            [0.5e-3, 1e-5, 1e-5],
            [0.5e-3, 1e-5, -1e-5],
            [0.6e-3, 1e-5, 0.0],
        ];
        assert!(
            tri_tri_intersect(sliver, crosser),
            "a shallow crossing of a sliver target must be detected"
        );
        assert!(
            tri_tri_intersect(crosser, sliver),
            "argument order must not change the verdict"
        );

        // The same crosser lifted clear of the sliver plane is disjoint.
        let clear = [
            [0.5e-3, 1e-5, 1.1e-5],
            [0.5e-3, 1e-5, 1e-6],
            [0.6e-3, 1e-5, 1e-6],
        ];
        assert!(
            !tri_tri_intersect(sliver, clear),
            "a sliver near-miss must stay disjoint"
        );
    }

    /// Degenerate zero-area "needle" triangles ship in the vessel mesh (≈60 of
    /// them, two coincident vertices). The distance and overlap primitives must
    /// stay finite and correct against them — `closest_point_on_triangle`'s
    /// Voronoi-region exits handle the collapse without a NaN from the
    /// barycentric divide.
    #[test]
    fn degenerate_needle_triangle_is_handled() {
        // Needle: b and c coincide → zero area (effectively the segment a–b).
        let needle = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, 0.0]];
        // A normal triangle 0.5 m above, overlapping the needle's x-span.
        let other = [[0.5, -0.5, 0.5], [0.5, 0.5, 0.5], [1.5, 0.0, 0.5]];

        let (d, pa, pb) = tri_tri_distance(needle, other);
        assert!(
            d.is_finite(),
            "distance to a needle must be finite, got {d}"
        );
        assert!(
            (d - 0.5).abs() < TOL,
            "nearest approach is the 0.5 m offset, got {d}"
        );
        assert!(
            pa.iter().chain(pb.iter()).all(|x| x.is_finite()),
            "witness must be finite"
        );
        assert!(!tri_tri_intersect(needle, other));

        // A fully-collapsed triangle (all three vertices coincident) is also finite.
        let point = [[2.0, 2.0, 2.0], [2.0, 2.0, 2.0], [2.0, 2.0, 2.0]];
        let (dp, _, _) = tri_tri_distance(point, other);
        assert!(
            dp.is_finite(),
            "distance to a collapsed point must be finite, got {dp}"
        );
    }
}
