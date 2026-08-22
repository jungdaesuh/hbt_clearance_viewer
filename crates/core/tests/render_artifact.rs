use hbt_clearance_core::{parse_boozer_render_artifact, RenderArtifactError};
use serde_json::{json, Value};

const FIXTURE: &str = include_str!("fixtures/boozer_render_artifact.json");

#[test]
fn parse_viewer_artifact_fixture() {
    let artifact = parse_boozer_render_artifact(FIXTURE).expect("fixture should parse");

    assert_eq!(artifact.schema_version, 1);
    assert_eq!(artifact.source.contract_family, "baseline_original_vacuum");
    assert_eq!(artifact.source.source_object_class, "BoozerSurface");
    assert_eq!(artifact.coils.len(), 2);
    assert_eq!(artifact.mesh_triangle_count(), 1);
    assert!(artifact.flux_surfaces.is_empty());

    let coil_set = artifact.to_coil_set();
    assert_eq!(coil_set.len(), 2);
    assert_eq!(coil_set.get("banana_001").unwrap().points.len(), 4);

    let params = artifact.to_params();
    assert_eq!(params.run_id, "surf_opt_boozer_surface.json");
    assert_eq!(params.winding_r0, 0.976);
    assert_eq!(params.winding_a, 0.215);
    assert_eq!(params.tf_ka, Some(-80.0));
}

#[test]
fn raw_simsopt_json_is_rejected() {
    let raw = json!({
        "@class": "SIMSON",
        "simsopt_objs": {
            "BoozerSurface1": {
                "@module": "simsopt.geo.boozersurface",
                "@class": "BoozerSurface"
            }
        }
    });

    let err = parse_boozer_render_artifact(&raw.to_string()).unwrap_err();
    assert!(matches!(err, RenderArtifactError::RawSimsoptJson));
}

#[test]
fn raw_simsopt_json_with_nonstandard_numbers_is_rejected_as_raw() {
    let raw = r#"{
        "@class": "SIMSON",
        "simsopt_objs": {
            "BoozerSurface1": {
                "@module": "simsopt.geo.boozersurface",
                "@class": "BoozerSurface"
            }
        },
        "lower_bounds": [-Infinity]
    }"#;

    let err = parse_boozer_render_artifact(raw).unwrap_err();
    assert!(matches!(err, RenderArtifactError::RawSimsoptJson));
}

#[test]
fn unsupported_units_are_rejected() {
    let mut payload = fixture_value();
    payload["units"] = json!("cm");

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(matches!(err, RenderArtifactError::UnsupportedUnits(units) if units == "cm"));
}

#[test]
fn out_of_range_retention_is_rejected() {
    // Retention is a fraction; a producer emitting >1 (or NaN/<0) is a bug surfaced
    // loudly, never rendered as a nonsensical "250%" badge.
    let mut payload = fixture_value();
    payload["source"]["retention_worst"] = json!(2.5);

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(
        matches!(err, RenderArtifactError::InvalidSource(message) if message.contains("retention_worst"))
    );
}

#[test]
fn in_range_retention_round_trips() {
    let mut payload = fixture_value();
    payload["source"]["retention_worst"] = json!(0.9976);

    let artifact =
        parse_boozer_render_artifact(&payload.to_string()).expect("a 0..=1 retention parses");
    assert_eq!(artifact.source.retention_worst, Some(0.9976));
}

/// Ten force entries whose `coil` indices are exactly `0..10`, each with a
/// distinguishable vector, so a round-trip can prove the pairing key survives.
fn ten_forces() -> Value {
    Value::Array(
        (0..10)
            .map(|i| json!({ "coil": i, "net_force_n": [i as f64, 0.0, 0.0] }))
            .collect(),
    )
}

#[test]
fn well_formed_forces_round_trip() {
    let mut payload = fixture_value();
    payload["source"]["forces"] = ten_forces();

    let artifact = parse_boozer_render_artifact(&payload.to_string())
        .expect("a full bijective force map parses");
    let forces = artifact.source.forces.expect("forces present");
    assert_eq!(forces.len(), 10);
    // The pairing key must survive the round-trip, not be reordered into array
    // position: coil 3 keeps its own vector.
    let coil3 = forces.iter().find(|f| f.coil == 3).expect("coil 3 present");
    assert_eq!(coil3.net_force_n, [3.0, 0.0, 0.0]);
}

#[test]
fn forces_with_wrong_count_are_rejected() {
    // Nine coils cannot cover the ten-banana topology; the overlay would leave a
    // coil unpaired, so the artifact is rejected at the boundary.
    let mut payload = fixture_value();
    payload["source"]["forces"] = Value::Array(
        (0..9)
            .map(|i| json!({ "coil": i, "net_force_n": [0.0, 0.0, 0.0] }))
            .collect(),
    );

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(
        matches!(err, RenderArtifactError::InvalidSource(message) if message.contains("forces"))
    );
}

#[test]
fn forces_with_out_of_range_coil_index_are_rejected() {
    // A coil index outside 0..10 cannot pair to any banana; caught, not silently
    // dropped.
    let mut payload = fixture_value();
    let mut forces = ten_forces();
    forces[9]["coil"] = json!(42);

    payload["source"]["forces"] = forces;
    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(
        matches!(err, RenderArtifactError::InvalidSource(message) if message.contains("42") && message.contains("outside"))
    );
}

#[test]
fn forces_with_duplicate_coil_index_are_rejected() {
    // Two entries keyed to the same coil would double-load one banana and leave
    // another unpaired — a broken bijection, rejected.
    let mut payload = fixture_value();
    let mut forces = ten_forces();
    forces[9]["coil"] = json!(0);

    payload["source"]["forces"] = forces;
    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(
        matches!(err, RenderArtifactError::InvalidSource(message) if message.contains("duplicated"))
    );
}

#[test]
fn duplicate_coil_ids_are_rejected() {
    let mut payload = fixture_value();
    payload["coils"][1]["id"] = json!("banana_001");

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(matches!(err, RenderArtifactError::DuplicateCoilId(id) if id == "banana_001"));
}

#[test]
fn invalid_mesh_indices_are_rejected() {
    let mut payload = fixture_value();
    payload["generated_meshes"][0]["indices"] = json!([0, 1, 3]);

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(
        matches!(err, RenderArtifactError::InvalidMesh(message) if message.contains("out-of-range"))
    );
}

#[test]
fn generated_mesh_without_triangles_is_rejected() {
    let mut payload = fixture_value();
    payload["generated_meshes"][0]["indices"] = json!([]);

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(
        matches!(err, RenderArtifactError::InvalidMesh(message) if message.contains("no triangles"))
    );
}

#[test]
fn surface_only_artifact_parses_without_coils() {
    let payload = json!({
        "artifact_type": "hbt_clearance_boozer_render_artifact",
        "schema_version": 1,
        "source": {
            "display_name": "surf_init_inner.json",
            "source_sha256": "abc123",
            "contract_family": "simsopt_surrogate_vacuum",
            "source_object_class": "SurfaceXYZTensorFourier",
            "conversion_mode": "flux_surface_only"
        },
        "units": "m",
        "coordinate_frame": "simsopt_xyz_m",
        "coils": [],
        "flux_surfaces": [{
            "id": "flux_surface_001",
            "volume_label": 0.05,
            "positions": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            "indices": [0, 1, 2]
        }]
    });

    let artifact = parse_boozer_render_artifact(&payload.to_string()).unwrap();
    assert_eq!(artifact.coils.len(), 0);
    assert_eq!(artifact.flux_surfaces.len(), 1);
    assert_eq!(artifact.flux_surface_triangle_count(), 1);
}

#[test]
fn eqdsk_lcfs_surface_artifact_parses_without_boozer_provenance() {
    let payload = eqdsk_lcfs_fixture_value();

    let artifact = parse_boozer_render_artifact(&payload.to_string()).unwrap();

    assert_eq!(artifact.source.contract_family, "hbt_ep_eqdsk_equilibrium");
    assert_eq!(artifact.source.source_object_class, "EQDSKLCFS");
    assert_eq!(artifact.source.conversion_mode, "flux_surface_only");
    assert_eq!(artifact.coils.len(), 0);
    assert_eq!(artifact.flux_surfaces.len(), 1);
    assert_eq!(artifact.flux_surfaces[0].volume_label, Some(0.43));
}

#[test]
fn eqdsk_lcfs_source_class_contract_is_enforced() {
    let mut payload = eqdsk_lcfs_fixture_value();
    payload["source"]["source_object_class"] = json!("SurfaceXYZTensorFourier");

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();

    assert!(
        matches!(err, RenderArtifactError::InvalidSource(message) if message.contains("EQDSKLCFS"))
    );
}

#[test]
fn eqdsk_lcfs_shape_contract_rejects_coil_payloads() {
    let mut payload = eqdsk_lcfs_fixture_value();
    payload["coils"] = json!([{
        "id": "banana_001",
        "points": [[1.0, 0.0, 0.0], [1.0, 0.1, 0.0]]
    }]);

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();

    assert!(
        matches!(err, RenderArtifactError::InvalidSource(message) if message.contains("must not contain coils"))
    );
}

#[test]
fn eqdsk_lcfs_shape_contract_requires_one_positive_volume_surface() {
    let mut multiple_surfaces = eqdsk_lcfs_fixture_value();
    let surface = multiple_surfaces["flux_surfaces"][0].clone();
    multiple_surfaces["flux_surfaces"]
        .as_array_mut()
        .unwrap()
        .push(surface);

    let err = parse_boozer_render_artifact(&multiple_surfaces.to_string()).unwrap_err();
    assert!(
        matches!(err, RenderArtifactError::InvalidSource(message) if message.contains("exactly one LCFS"))
    );

    let mut missing_volume = eqdsk_lcfs_fixture_value();
    missing_volume["flux_surfaces"][0]
        .as_object_mut()
        .unwrap()
        .remove("volume_label");

    let err = parse_boozer_render_artifact(&missing_volume.to_string()).unwrap_err();
    assert!(
        matches!(err, RenderArtifactError::InvalidFluxSurface(message) if message.contains("volume_label is required"))
    );
}

#[test]
fn malformed_flux_surface_is_rejected_as_flux_surface() {
    let mut payload = fixture_value();
    payload["source"]["conversion_mode"] = json!("centerline_with_flux_surfaces");
    payload["flux_surfaces"] = json!([{
        "id": "flux_surface_001",
        "positions": [[1.0, 0.0, 0.0]],
        "indices": [0, 1, 2]
    }]);

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(
        matches!(err, RenderArtifactError::InvalidFluxSurface(message) if message.contains("out-of-range"))
    );
}

fn fixture_value() -> Value {
    serde_json::from_str(FIXTURE).expect("fixture JSON should parse")
}

fn eqdsk_lcfs_fixture_value() -> Value {
    json!({
        "artifact_type": "hbt_clearance_boozer_render_artifact",
        "schema_version": 1,
        "source": {
            "display_name": "HBT_105995_06.eqdsk",
            "source_sha256": "abc123",
            "contract_family": "hbt_ep_eqdsk_equilibrium",
            "source_object_class": "EQDSKLCFS",
            "conversion_mode": "flux_surface_only",
            "vacuum_lineage_ok": false,
            "finite_current_lineage_ok": false,
            "promotion_eligible": false
        },
        "units": "m",
        "coordinate_frame": "simsopt_xyz_m",
        "coils": [],
        "flux_surfaces": [{
            "id": "eqdsk_lcfs",
            "volume_label": 0.43,
            "positions": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            "indices": [0, 1, 2]
        }],
        "validation": {
            "lcfs_boundary_points": 64,
            "toroidal_segments": 192,
            "pappus_volume_m3": 0.43
        }
    })
}

/// The section is swept along the conductor centerline, so it must contain it.
/// At |offset| >= depth/2 the inboard face reaches and then crosses the
/// centerline, leaving the conductor outside its own pack. The producer is told
/// loudly rather than the viewer auditing clearances for a coil whose metal does
/// not enclose its own conductor.
#[test]
fn a_hardware_contract_offset_that_leaves_the_centerline_outside_is_rejected() {
    let mut payload = fixture_value();
    payload["hardware_contract"] = json!({
        "contract_id": "centerline_outside",
        "bracket_width_mm": 52.5564,
        "bracket_depth_mm": 13.0821,
        "bracket_depth_offset_mm": 6.54105,
    });

    let err = parse_boozer_render_artifact(&payload.to_string()).unwrap_err();
    assert!(matches!(err, RenderArtifactError::InvalidHardwareContract));
}

/// The boundary case one step inside the bar must survive, so the guard rejects
/// a centerline left outside the section rather than merely rejecting asymmetry.
#[test]
fn a_hardware_contract_with_a_legal_offset_is_accepted() {
    let mut payload = fixture_value();
    payload["hardware_contract"] = json!({
        "contract_id": "boss_like",
        "bracket_width_mm": 52.5564,
        "bracket_depth_mm": 18.161,
        "bracket_depth_offset_mm": 2.535,
    });

    let artifact = parse_boozer_render_artifact(&payload.to_string())
        .expect("an off-centre but non-inverting section is legal");
    let params = artifact.to_params();
    assert_eq!(params.bracket_d_offset_mm, 2.535);
    assert_eq!(params.bracket_d_mm, 18.161);
}

/// A contract written before the offset field existed must keep meaning what its
/// author meant: a section centred on the centerline.
#[test]
fn a_contract_without_an_offset_field_stays_centred() {
    let mut payload = fixture_value();
    payload["hardware_contract"] = json!({
        "contract_id": "legacy_type_kk",
        "bracket_width_mm": 46.1772,
        "bracket_depth_mm": 16.256,
    });

    let artifact = parse_boozer_render_artifact(&payload.to_string())
        .expect("a legacy contract must still parse");
    assert_eq!(artifact.to_params().bracket_d_offset_mm, 0.0);
}
