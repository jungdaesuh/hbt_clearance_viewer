//! SCRATCH AUDIT (2026-06-13): is parry 0.28's PRIMITIVE triangle↔triangle
//! `closest_points`/`distance` reliable, or only the composite path broken?
//! Brute-forces banana_002↔sensors candidate triangle pairs and compares parry's
//! primitive distance to an exact f64 tri-tri distance (Ericson closest-point +
//! segment-segment), reporting the global minimum by each method.

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::{decode_boozer_surface_json, trimesh_from_mesh, u_channel_from_params};
use parry3d::math::{Pose, Vector};
use parry3d::query::{self, ClosestPoints};
use parry3d::shape::Triangle;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let json = args
        .next()
        .ok_or("usage: <raw-boozer.json> <coil-id> <target-key>")?;
    let coil_id = args.next().unwrap_or_else(|| "banana_002".into());
    let target_key = args.next().unwrap_or_else(|| "sensors".into());

    let artifact = decode_boozer_surface_json(&std::fs::read_to_string(&json)?, "probe")?;
    let params = artifact.to_params();
    let coil_set = artifact.to_coil_set();
    let coil = coil_set
        .iter()
        .find(|c| c.id == coil_id)
        .cloned()
        .ok_or_else(|| {
            format!(
                "coil '{coil_id}' not found; available: {:?}",
                coil_set.iter().map(|c| &c.id).collect::<Vec<_>>()
            )
        })?;
    let coil_tm = trimesh_from_mesh(&u_channel_from_params(&coil.points, &params))?;
    let hardware = load_static_hardware(HARDWARE_GLB_PATH)?;
    let target = hardware
        .iter()
        .find(|t| t.key == target_key)
        .ok_or("target not found")?;
    let target_tm = trimesh_from_mesh(&target.mesh)?;
    let id = Pose::IDENTITY;

    let mut parry_min = f64::INFINITY;
    let mut exact_min = f64::INFINITY;
    let mut parry_intersects = 0usize;
    let mut moller_intersects = 0usize;
    let mut worst_disagreement = 0.0_f64;
    // Candidate pairs: each coil triangle's AABB (inflated 2 mm) vs the target BVH.
    let inflate = 0.002;
    for ci in 0..coil_tm.indices().len() as u32 {
        let ct = coil_tm.triangle(ci);
        let mut aabb = ct.local_aabb();
        aabb.mins -= Vector::splat(inflate);
        aabb.maxs += Vector::splat(inflate);
        for ti in target_tm.bvh().intersect_aabb(&aabb) {
            let tt = target_tm.triangle(ti);
            let exact = exact_tri_tri_dist(&ct, &tt);
            exact_min = exact_min.min(exact);
            if query::intersection_test(&id, &ct, &id, &tt)? {
                parry_intersects += 1;
                parry_min = 0.0;
            }
            if moller_tri_tri(&ct, &tt) {
                moller_intersects += 1;
            }
            if let ClosestPoints::WithinMargin(a, b) =
                query::closest_points(&id, &ct, &id, &tt, 1.0)?
            {
                let d = (b - a).length() as f64;
                parry_min = parry_min.min(d);
                worst_disagreement = worst_disagreement.max((d - exact).abs());
            }
        }
    }
    println!("{coil_id} ↔ {target_key}:");
    println!("  parry primitive intersection_test hits : {parry_intersects}");
    println!("  Möller f64 intersection hits            : {moller_intersects}");
    println!(
        "  parry primitive closest_points min     : {:.5} mm",
        parry_min * 1000.0
    );
    println!(
        "  exact f64 tri-tri min distance          : {:.5} mm",
        exact_min * 1000.0
    );
    println!(
        "  worst per-pair |parry-exact|            : {:.5} mm",
        worst_disagreement * 1000.0
    );
    Ok(())
}

/// Canonical Möller (1997) triangle-triangle overlap, f64 (non-coplanar path via
/// interval overlap on the plane-intersection line; coplanar treated as miss).
fn moller_tri_tri(p: &Triangle, q: &Triangle) -> bool {
    let v = [
        dvec(p.a.to_array()),
        dvec(p.b.to_array()),
        dvec(p.c.to_array()),
    ];
    let u = [
        dvec(q.a.to_array()),
        dvec(q.b.to_array()),
        dvec(q.c.to_array()),
    ];
    let n1 = cross(sub(v[1], v[0]), sub(v[2], v[0]));
    let d1 = -dot(n1, v[0]);
    let du: Vec<f64> = u
        .iter()
        .map(|&w| {
            let x = dot(n1, w) + d1;
            if x.abs() < 1e-12 {
                0.0
            } else {
                x
            }
        })
        .collect();
    if du.iter().all(|&x| x > 0.0) || du.iter().all(|&x| x < 0.0) {
        return false;
    }
    let n2 = cross(sub(u[1], u[0]), sub(u[2], u[0]));
    let d2 = -dot(n2, u[0]);
    let dv: Vec<f64> = v
        .iter()
        .map(|&w| {
            let x = dot(n2, w) + d2;
            if x.abs() < 1e-12 {
                0.0
            } else {
                x
            }
        })
        .collect();
    if dv.iter().all(|&x| x > 0.0) || dv.iter().all(|&x| x < 0.0) {
        return false;
    }
    let axis = cross(n1, n2);
    let index = (0..3)
        .max_by(|&a, &b| axis[a].abs().total_cmp(&axis[b].abs()))
        .unwrap();
    let interval = |p: [f64; 3], d: &[f64]| -> Option<(f64, f64)> {
        let mut out = Vec::new();
        for (i, j) in [(0usize, 1usize), (0, 2), (1, 2)] {
            if d[i] * d[j] < 0.0 {
                let t = d[i] / (d[i] - d[j]);
                out.push(p[i] + t * (p[j] - p[i]));
            }
        }
        for i in 0..3 {
            if d[i] == 0.0 {
                out.push(p[i]);
            }
        }
        if out.len() < 2 {
            return None;
        }
        Some((
            out.iter().cloned().fold(f64::INFINITY, f64::min),
            out.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
        ))
    };
    let pv = [v[0][index], v[1][index], v[2][index]];
    let pu = [u[0][index], u[1][index], u[2][index]];
    match (interval(pv, &dv), interval(pu, &du)) {
        (Some((lo1, hi1)), Some((lo2, hi2))) => lo1.max(lo2) <= hi1.min(hi2),
        _ => false,
    }
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn exact_tri_tri_dist(p: &Triangle, q: &Triangle) -> f64 {
    let pv = [
        dvec(p.a.to_array()),
        dvec(p.b.to_array()),
        dvec(p.c.to_array()),
    ];
    let qv = [
        dvec(q.a.to_array()),
        dvec(q.b.to_array()),
        dvec(q.c.to_array()),
    ];
    let mut best = f64::INFINITY;
    for &v in &pv {
        best = best.min(point_tri_dist(v, &qv));
    }
    for &v in &qv {
        best = best.min(point_tri_dist(v, &pv));
    }
    let edges = [(0, 1), (1, 2), (2, 0)];
    for &(a, b) in &edges {
        for &(c, d) in &edges {
            best = best.min(seg_seg_dist(pv[a], pv[b], qv[c], qv[d]));
        }
    }
    best
}

type V3 = [f64; 3];
fn dvec(v: [f32; 3]) -> V3 {
    [v[0] as f64, v[1] as f64, v[2] as f64]
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: V3) -> f64 {
    dot(a, a).sqrt()
}

fn point_tri_dist(p: V3, t: &[V3; 3]) -> f64 {
    let (a, b, c) = (t[0], t[1], t[2]);
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return norm(ap);
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return norm(bp);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return norm(sub(p, add(a, scale(ab, v))));
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return norm(cp);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return norm(sub(p, add(a, scale(ac, w))));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return norm(sub(p, add(b, scale(sub(c, b), w))));
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    norm(sub(p, add(a, add(scale(ab, v), scale(ac, w)))))
}

fn seg_seg_dist(p1: V3, q1: V3, p2: V3, q2: V3) -> f64 {
    let d1 = sub(q1, p1);
    let d2 = sub(q2, p2);
    let r = sub(p1, p2);
    let a = dot(d1, d1);
    let e = dot(d2, d2);
    let f = dot(d2, r);
    let (mut s, mut t);
    if a <= 1e-30 && e <= 1e-30 {
        return norm(r);
    }
    if a <= 1e-30 {
        s = 0.0;
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = dot(d1, r);
        if e <= 1e-30 {
            t = 0.0;
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = dot(d1, d2);
            let denom = a * e - b * b;
            s = if denom > 1e-30 {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            t = (b * s + f) / e;
            if t < 0.0 {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = ((b - c) / a).clamp(0.0, 1.0);
            }
        }
    }
    let c1 = add(p1, scale(d1, s));
    let c2 = add(p2, scale(d2, t));
    norm(sub(c1, c2))
}
