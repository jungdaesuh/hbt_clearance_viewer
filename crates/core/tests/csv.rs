//! CSV ingest behavior, exercised against the real exported sample
//! (`assets/sample_coils.csv`) and a couple of focused edge cases.

use hbt_clearance_core::{compute, parse_coil_csv, CsvParseError, Params};

const SAMPLE: &str = include_str!("../../../assets/sample_coils.csv");

fn meta_pairs(parsed: &hbt_clearance_core::ParsedCsv) -> Vec<(&str, &str)> {
    parsed
        .meta
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

#[test]
fn parses_sample_into_ten_coils() {
    let parsed = parse_coil_csv(SAMPLE).expect("sample parses");
    assert_eq!(parsed.coils.len(), 10, "sample has 10 coils");
    for coil in parsed.coils.iter() {
        assert!(
            coil.points.len() > 100,
            "coil {} should be a dense centerline, got {} points",
            coil.id,
            coil.points.len()
        );
    }
}

#[test]
fn sample_metadata_overlays_params() {
    let parsed = parse_coil_csv(SAMPLE).expect("sample parses");
    let mut params = Params::default();
    params.apply_meta(meta_pairs(&parsed));

    assert_eq!(params.winding_a, 0.215, "winding_surface_a_m -> winding_a");
    assert_eq!(params.vessel_a, 0.222, "vessel_a_m -> vessel_a");
    assert_eq!(
        params.bracket_w_mm, 29.0,
        "bracket_width_mm -> bracket_w_mm"
    );
    assert_eq!(
        params.bracket_d_mm, 20.0,
        "bracket_depth_mm -> bracket_d_mm"
    );
    assert_eq!(params.tf_ka, Some(-80.0), "tf_current_kA -> tf_ka");
    assert_eq!(params.run_id, "5dg8x587_sample", "run_id passthrough");
}

#[test]
fn sample_clearances_are_physical() {
    // The sample is the same 5dg8x587 geometry as the golden set (ids "1".."10"
    // vs "01".."10"), so the headline numbers should land in the same place:
    // ~49 mm centerline coil-coil, frame does not fit purely outboard.
    let parsed = parse_coil_csv(SAMPLE).expect("sample parses");
    let mut params = Params::default();
    params.apply_meta(meta_pairs(&parsed));

    let report = compute(&parsed.coils, &params);
    assert!(
        (report.cc_min - 49.117).abs() < 0.01,
        "cc_min ~49.1 mm, got {}",
        report.cc_min
    );
    assert!(
        !report.outboard_fits,
        "20 mm frame can't sit outboard of a ~7 mm wall gap"
    );
}

#[test]
fn empty_input_is_a_loud_error() {
    assert_eq!(
        parse_coil_csv("# just a comment\n").unwrap_err(),
        CsvParseError::NoCoils
    );
}

#[test]
fn bare_four_column_rows_group_by_first_column() {
    // No header, ≥4 columns -> (coil_id, x, y, z).
    let parsed = parse_coil_csv("7,0.1,0.2,0.3\n7,0.4,0.5,0.6\n9,1.0,1.0,1.0\n").expect("parses");
    assert_eq!(parsed.coils.len(), 2);
    assert_eq!(parsed.coils.get("7").unwrap().points.len(), 2);
    assert_eq!(parsed.coils.get("9").unwrap().points, vec![[1.0, 1.0, 1.0]]);
}
