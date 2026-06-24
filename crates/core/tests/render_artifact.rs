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
