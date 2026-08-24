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

    assert_eq!(params.winding_a, 0.21, "winding_surface_a_m -> winding_a");
    assert_eq!(params.vessel_a, 0.222, "vessel_a_m -> vessel_a");
    assert_eq!(
        params.bracket_w_mm, 46.1772,
        "missing bracket_width_mm preserves Type KK default"
    );
    assert_eq!(
        params.bracket_d_mm, 16.256,
        "missing bracket_depth_mm preserves Type KK default"
    );
    assert_eq!(params.tf_ka, Some(-80.0), "tf_current_kA -> tf_ka");
    assert_eq!(
        params.run_id, "box_lever_matrix_2026-05-28/mpol=10-ntor=10-650169b7",
        "run_id passthrough"
    );
}

#[test]
fn apply_meta_overlays_all_keys_with_non_default_values() {
    // Every key set to a value distinct from `Params::default()`, so a mis-mapped
    // or typo'd key (e.g. writing to the wrong field, or not writing at all) is
    // caught by the corresponding assert. Numeric values are in the metadata's
    // documented units: `*_a_m`/`*_r0_m` in metres, bracket sizes in mm, TF in kA.
    let meta: Vec<(&str, &str)> = vec![
        ("winding_surface_a_m", "0.300"),
        ("winding_surface_r0_m", "1.100"),
        ("vessel_a_m", "0.250"),
        ("vessel_r0_m", "1.050"),
        ("shell_a_m", "0.180"),
        ("shell_r0_m", "0.950"),
        ("bracket_width_mm", "31.0"),
        ("bracket_depth_mm", "22.0"),
        ("tf_current_kA", "75.5"),
        ("run_id", "abc123_run"),
    ];
    let mut params = Params::default();
    let before = Params::default();
    params.apply_meta(meta);

    assert_eq!(params.winding_a, 0.300, "winding_surface_a_m -> winding_a");
    assert_eq!(
        params.winding_r0, 1.100,
        "winding_surface_r0_m -> winding_r0"
    );
    assert_eq!(params.vessel_a, 0.250, "vessel_a_m -> vessel_a");
    assert_eq!(params.vessel_r0, 1.050, "vessel_r0_m -> vessel_r0");
    assert_eq!(params.shell_a, 0.180, "shell_a_m -> shell_a");
    assert_eq!(params.shell_r0, 0.950, "shell_r0_m -> shell_r0");
    assert_eq!(
        params.bracket_w_mm, 31.0,
        "bracket_width_mm -> bracket_w_mm"
    );
    assert_eq!(
        params.bracket_d_mm, 22.0,
        "bracket_depth_mm -> bracket_d_mm"
    );
    assert_eq!(params.tf_ka, Some(75.5), "tf_current_kA -> tf_ka");
    assert_eq!(params.run_id, "abc123_run", "run_id passthrough");

    // Sanity: every assert above used a value that differs from the default, so
    // a no-op key map could not have passed by coincidence.
    assert_ne!(params.winding_a, before.winding_a);
    assert_ne!(params.winding_r0, before.winding_r0);
    assert_ne!(params.vessel_a, before.vessel_a);
    assert_ne!(params.vessel_r0, before.vessel_r0);
    assert_ne!(params.shell_a, before.shell_a);
    assert_ne!(params.shell_r0, before.shell_r0);
    assert_ne!(params.bracket_w_mm, before.bracket_w_mm);
    assert_ne!(params.bracket_d_mm, before.bracket_d_mm);
    assert_ne!(params.tf_ka, before.tf_ka);
    assert_ne!(params.run_id, before.run_id);
}

#[test]
fn apply_meta_ignores_non_numeric_for_numeric_field() {
    // Documented contract: a non-numeric value for a numeric field leaves the
    // field at its prior value (rather than corrupting it with the raw string).
    let mut params = Params::default();
    let prior = params.vessel_a;
    params.apply_meta(vec![("vessel_a_m", "abc")]);
    assert_eq!(
        params.vessel_a, prior,
        "non-numeric value leaves vessel_a unchanged"
    );
}

#[test]
fn apply_meta_ignores_non_finite_numbers() {
    // `"nan"` and `"inf"` PARSE as f64, so the "leaves the field unchanged" contract
    // above only holds for them because of an explicit finiteness test. A NaN length
    // is worse than a wrong one: `Params` then compares unequal to itself, and the
    // viewer's display pipeline decides what to re-sweep by comparing the params a
    // mesh was built from against the ones now wanted — so a NaN header means no
    // coil mesh ever matches, and the pipeline rebuilds forever without ever
    // committing. An exporter writing `nan` for a missing value is the way in.
    let prior = Params::default();
    for spelling in ["nan", "NaN", "inf", "-inf", "infinity"] {
        let mut params = Params::default();
        params.apply_meta(vec![
            ("vessel_a_m", spelling),
            ("bracket_width_mm", spelling),
        ]);
        assert_eq!(
            params.vessel_a, prior.vessel_a,
            "'{spelling}' must leave vessel_a at its prior value"
        );
        assert_eq!(
            params.bracket_w_mm, prior.bracket_w_mm,
            "'{spelling}' must leave bracket_w_mm at its prior value"
        );
    }

    // The guard must not cost the ordinary case: a finite override still lands.
    let mut params = Params::default();
    params.apply_meta(vec![("vessel_a_m", "0.42")]);
    assert_eq!(params.vessel_a, 0.42, "a finite override still applies");
}

#[test]
fn sample_clearances_are_physical() {
    // The bundled sample is the box_lever_matrix run emitted by
    // tools/export_sample_coils.py (run_id box_lever_matrix_2026-05-28/...): 10
    // banana coils whose nearest centerline coil-coil approach is ~45.4 mm, and
    // whose Type KK outer channel still cannot sit purely outboard of that gap.
    let parsed = parse_coil_csv(SAMPLE).expect("sample parses");
    let mut params = Params::default();
    params.apply_meta(meta_pairs(&parsed));

    let report = compute(&parsed.coils, &params);
    assert!(
        (report.cc_min - 45.409).abs() < 0.01,
        "cc_min ~45.4 mm, got {}",
        report.cc_min
    );
    assert!(
        !report.outboard_fits,
        "Type KK outer channel can't sit outboard of the ~45 mm centerline coil-coil gap"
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
