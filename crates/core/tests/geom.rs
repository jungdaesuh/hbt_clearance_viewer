//! Geometry parity + mesh-invariant tests for the `geom` module.
//!
//! `frames_coil10.json` is `frames(COILS["10"], PARAMS.winding_R0)` dumped
//! verbatim from the HTML by `tools/gen_golden.mjs`, so the frame test pins the
//! Rust port against the reference's own math. The mesh tests assert the
//! invariants the Phase-5 parry3d engine relies on: a closed, consistently-wound
//! (outward) U-channel and finite, correctly-counted vertices.

use std::collections::HashMap;

use hbt_clearance_core::{frames, tube, u_channel, u_channel_from_params, CoilSet, Mesh, Params};
use serde::Deserialize;

const COILS_JSON: &str = include_str!("golden/coils.json");
const PARAMS_JSON: &str = include_str!("golden/params.json");
const FRAMES_JSON: &str = include_str!("golden/frames_coil10.json");

/// One JS `frames()` entry; field names are the reference's (`T`/`tang`/`rad`).
#[derive(Deserialize)]
struct JsFrame {
    #[serde(rename = "T")]
    tangent: [f64; 3],
    tang: [f64; 3],
    rad: [f64; 3],
}

fn coil10() -> Vec<[f64; 3]> {
    let coils: CoilSet = serde_json::from_str(COILS_JSON).expect("coils.json");
    coils.get("10").expect("coil 10").points.clone()
}

#[test]
fn frames_match_js_golden_to_1e_minus_9() {
    let params: Params = serde_json::from_str(PARAMS_JSON).expect("params.json");
    let golden: Vec<JsFrame> = serde_json::from_str(FRAMES_JSON).expect("frames golden");
    let coil = coil10();

    let got = frames(&coil, params.winding_r0);
    assert_eq!(got.len(), golden.len(), "frame count");

    for (i, (r, j)) in got.iter().zip(&golden).enumerate() {
        for d in 0..3 {
            assert!(
                (r.tangent[d] - j.tangent[d]).abs() < 1e-9,
                "frame[{i}].tangent[{d}]: rust {} vs js {}",
                r.tangent[d],
                j.tangent[d]
            );
            assert!(
                (r.tangential[d] - j.tang[d]).abs() < 1e-9,
                "frame[{i}].tangential[{d}]: rust {} vs js {}",
                r.tangential[d],
                j.tang[d]
            );
            assert!(
                (r.radial[d] - j.rad[d]).abs() < 1e-9,
                "frame[{i}].radial[{d}]: rust {} vs js {}",
                r.radial[d],
                j.rad[d]
            );
        }
    }
}

/// Every directed edge appears in exactly one triangle and its reverse in
/// exactly one other — the necessary-and-sufficient condition for a closed,
/// consistently-oriented 2-manifold (no boundary, no flipped neighbour).
fn assert_closed_oriented_manifold(m: &Mesh) {
    let mut dir: HashMap<(u32, u32), i32> = HashMap::new();
    for f in m.indices.chunks_exact(3) {
        for &(a, b) in &[(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
            *dir.entry((a, b)).or_insert(0) += 1;
        }
    }
    for (&(a, b), &count) in &dir {
        assert_eq!(
            count, 1,
            "directed edge ({a},{b}) used {count} times (want 1)"
        );
        assert_eq!(
            dir.get(&(b, a)).copied().unwrap_or(0),
            1,
            "edge ({a},{b}) has no single opposing twin (open or non-orientable)"
        );
    }
}

/// Sum of triangle areas times outward-normal flux; >0 means net outward
/// winding (the orientation parry3d needs for a correct penetration sign).
fn signed_volume_x6(m: &Mesh) -> f64 {
    m.indices
        .chunks_exact(3)
        .map(|f| {
            let p = |k: u32| m.positions[k as usize].map(f64::from);
            let a = p(f[0]);
            let b = p(f[1]);
            let c = p(f[2]);
            a[0] * (b[1] * c[2] - b[2] * c[1])
                + a[1] * (b[2] * c[0] - b[0] * c[2])
                + a[2] * (b[0] * c[1] - b[1] * c[0])
        })
        .sum()
}

fn all_finite(m: &Mesh) -> bool {
    m.positions.iter().all(|p| p.iter().all(|c| c.is_finite()))
}

#[test]
fn u_channel_is_closed_outward_wound_manifold() {
    let coil = coil10();
    let n = coil.len();
    const M: usize = 8; // profile vertices

    let params = Params::default();
    let mesh = u_channel_from_params(&coil, &params);

    assert_eq!(mesh.positions.len(), n * M, "vertex count = n*m");
    assert_eq!(
        mesh.indices.len(),
        2 * n * M * 3,
        "index count = 2*n*m triangles * 3"
    );
    assert!(all_finite(&mesh), "all U-channel vertices finite");
    assert_closed_oriented_manifold(&mesh);
    assert!(
        signed_volume_x6(&mesh) > 0.0,
        "U-channel must be wound outward (positive signed volume)"
    );
}

#[test]
fn u_channel_explicit_args_match_params_helper() {
    let coil = coil10();
    let params = Params::default();
    let direct = u_channel(
        &coil,
        params.winding_r0,
        params.bracket_w_mm / 2000.0,
        params.bracket_d_mm / 2000.0,
        0.003,
    );
    assert_eq!(direct, u_channel_from_params(&coil, &params));
}

#[test]
fn tube_has_expected_counts_and_finite_vertices() {
    let coil = coil10();
    let n = coil.len();
    let segments = ((n as f64 * 1.5).round() as usize).max(160);
    let radial = 12usize;

    let mesh = tube(&coil, 0.006, radial);

    assert_eq!(
        mesh.positions.len(),
        segments * radial,
        "tube vertex count = segments * radial_segments"
    );
    assert_eq!(
        mesh.indices.len(),
        segments * radial * 2 * 3,
        "tube index count = segments*radial quads * 2 tris * 3"
    );
    assert!(all_finite(&mesh), "all tube vertices finite");
    // Closed sweep of a closed ring: also a boundary-free oriented manifold.
    assert_closed_oriented_manifold(&mesh);
}
