//! Parity of the in-process raw-JSON decoder against golden converter output.
//!
//! Each fixture pair is a raw Simsopt `BoozerSurface` file and the
//! `.viewer.json` the external Python converter produced from it. Decoding the
//! raw file must reproduce the golden banana centerlines and currents exactly;
//! this pins every simsopt geometry convention the decoder reimplements and
//! turns any future serialization or parametrization drift into a test failure.
//!
//! Converter-config provenance (winding surface, source hash, lineage flags) is
//! deliberately not asserted: those are converter inputs, not decoded geometry,
//! and legitimately vary between runs.

use hbt_clearance_core::{decode_boozer_surface_json, parse_boozer_render_artifact};

/// Largest Euclidean distance between matched centerline points, in metres.
fn max_point_offset_m(decoded: &[[f64; 3]], golden: &[[f64; 3]]) -> f64 {
    assert_eq!(decoded.len(), golden.len(), "centerline point count");
    decoded
        .iter()
        .zip(golden)
        .map(|(p, q)| {
            let d = [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
            (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
        })
        .fold(0.0, f64::max)
}

fn assert_parity(raw: &str, golden: &str, source_name: &str) {
    let decoded = decode_boozer_surface_json(raw, source_name).expect("decode raw Simsopt JSON");
    let golden = parse_boozer_render_artifact(golden).expect("parse golden viewer artifact");

    assert_eq!(
        decoded.coils.len(),
        golden.coils.len(),
        "decoded coil count must match golden"
    );

    for (decoded_coil, golden_coil) in decoded.coils.iter().zip(&golden.coils) {
        assert_eq!(
            decoded_coil.id, golden_coil.id,
            "coil id and ordering must match golden"
        );
        let offset = max_point_offset_m(&decoded_coil.points, &golden_coil.points);
        assert!(
            offset < 1e-9,
            "coil {} centerline diverges from golden by {offset:e} m (> 1e-9)",
            decoded_coil.id
        );
        match (decoded_coil.current_a, golden_coil.current_a) {
            (Some(decoded_a), Some(golden_a)) => assert!(
                (decoded_a - golden_a).abs() <= 1e-6 * golden_a.abs().max(1.0),
                "coil {} current {decoded_a} A diverges from golden {golden_a} A",
                decoded_coil.id
            ),
            (None, None) => {}
            _ => panic!(
                "coil {} current presence differs from golden",
                decoded_coil.id
            ),
        }
    }

    if let (Some(decoded_tf), Some(golden_tf)) = (decoded.tf_current_ka, golden.tf_current_ka) {
        assert!(
            (decoded_tf - golden_tf).abs() <= 1e-9 * golden_tf.abs().max(1.0),
            "tf current {decoded_tf} kA diverges from golden {golden_tf} kA"
        );
    }
}

#[test]
fn champion_seed_fb_decode_matches_golden() {
    assert_parity(
        include_str!("fixtures/boozer_raw_champion_seed_fb.json"),
        include_str!("fixtures/boozer_golden_champion_seed_fb.viewer.json"),
        "surf_opt_boozer_surface.json",
    );
}

#[test]
fn edge_m13_decode_matches_golden() {
    assert_parity(
        include_str!("fixtures/boozer_raw_edge_m13.json"),
        include_str!("fixtures/boozer_golden_edge_m13.viewer.json"),
        "surf_opt_boozer_surface.json",
    );
}

#[test]
fn slid_clean_xyz_banana_decode_matches_golden() {
    // A strict-vacuum control run with no CurveCWSFourierCPP coils: its banana
    // coils are stored as free-form CurveXYZFourier. The decoder must identify
    // them by manifest position (the trailing banana block) and reproduce the
    // converter's centerlines via the XYZ-Fourier gamma — the case that used to
    // fall through to the converter sidecar.
    assert_parity(
        include_str!("fixtures/boozer_raw_slid_clean_xyz.json"),
        include_str!("fixtures/boozer_golden_slid_clean_xyz.viewer.json"),
        "surf_opt_boozer_surface.json",
    );
}
