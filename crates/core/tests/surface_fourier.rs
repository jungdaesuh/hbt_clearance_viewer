use hbt_clearance_core::{
    decode_boozer_surface_json, decode_flux_surface_json, decode_flux_surface_render_artifact,
    decode_flux_surface_set_render_artifact, parse_boozer_render_artifact, FluxSurfaceInput,
};
use serde_json::json;

const RAW_BOOZER: &str = include_str!("fixtures/boozer_raw_edge_m13.json");

fn assert_point_close(got: [f64; 3], expected: [f64; 3], tolerance: f64) {
    for d in 0..3 {
        assert!(
            (got[d] - expected[d]).abs() < tolerance,
            "component {d}: got {}, expected {}",
            got[d],
            expected[d]
        );
    }
}

#[test]
fn wrapped_boozer_surface_tensor_gamma_matches_simsopt() {
    let surface =
        decode_flux_surface_json(RAW_BOOZER, "boozer_raw_edge_m13.json").expect("decode surface");

    assert_eq!(surface.surface.mpol(), 8);
    assert_eq!(surface.surface.ntor(), 8);
    assert_eq!(surface.surface.nfp(), 5);
    assert!(surface.surface.stellsym());
    assert!(
        (surface.volume_label.unwrap() - 0.049942614669338636).abs() < 1e-15,
        "targetlabel drifted"
    );

    for (phi, theta, expected) in [
        (0.0, 0.0, [0.975_892_935_628_584_3, 0.0, 0.0]),
        (
            0.025,
            0.125,
            [
                0.960_199_382_537_025_5,
                0.152_224_807_025_863_6,
                0.015626995450595985,
            ],
        ),
        (
            0.1375,
            0.375,
            [
                0.599_209_482_471_908_2,
                0.688_640_403_227_225_3,
                0.049_116_183_369_815_74,
            ],
        ),
        (
            0.4,
            0.75,
            [
                -0.772_203_822_193_060_7,
                0.556_508_340_641_207,
                -0.031_771_743_089_731_15,
            ],
        ),
    ] {
        assert_point_close(surface.surface.gamma(phi, theta), expected, 1e-9);
    }
}

#[test]
fn wrapped_boozer_decode_embeds_flux_surface_mesh() {
    let artifact = decode_boozer_surface_json(RAW_BOOZER, "boozer_raw_edge_m13.json")
        .expect("decode BoozerSurface");

    assert_eq!(
        artifact.source.conversion_mode,
        "centerline_with_flux_surfaces"
    );
    assert_eq!(artifact.source.source_sha256.len(), 64);
    assert_eq!(artifact.flux_surfaces.len(), 1);
    assert!(
        (artifact.flux_surfaces[0].volume_label.unwrap() - 0.049942614669338636).abs() < 1e-15,
        "targetlabel drifted"
    );

    let first = artifact.flux_surfaces[0].positions[0].map(f64::from);
    assert_point_close(first, [0.975_892_935_628_584_3, 0.0, 0.0], 1e-6);

    let serialized = serde_json::to_string(&artifact).expect("serialize decoded artifact");
    parse_boozer_render_artifact(&serialized).expect("decoded artifact validates as viewer JSON");
}

#[test]
fn bare_tensor_surface_decodes_without_biotsavart() {
    let raw = bare_surface_json(1.0, None).to_string();

    let surface = decode_flux_surface_json(&raw, "surf_init_inner.json")
        .expect("decode bare SurfaceXYZTensorFourier");
    assert_eq!(surface.volume_label, None);
    assert_point_close(surface.surface.gamma(0.0, 0.0), [1.2, 0.0, 0.0], 1e-12);
    assert_point_close(surface.surface.gamma(0.25, 0.25), [0.0, 1.0, 0.2], 1e-12);

    let artifact = decode_flux_surface_render_artifact(&raw, "surf_init_inner.json")
        .expect("decode bare surface render artifact");
    assert_eq!(artifact.coils.len(), 0);
    assert_eq!(artifact.flux_surfaces.len(), 1);
    assert_eq!(artifact.source.conversion_mode, "flux_surface_only");
    assert_eq!(artifact.source.source_sha256.len(), 64);

    let serialized = serde_json::to_string(&artifact).expect("serialize surface artifact");
    parse_boozer_render_artifact(&serialized).expect("surface artifact validates as viewer JSON");
}

#[test]
fn multi_surface_artifact_sorts_by_targetlabel_when_all_present() {
    let outer = boozer_wrapped_surface_json(1.3, 0.2).to_string();
    let inner = boozer_wrapped_surface_json(1.0, 0.1).to_string();

    let artifact = decode_flux_surface_set_render_artifact(&[
        FluxSurfaceInput {
            text: &outer,
            display_name: "outer.json",
        },
        FluxSurfaceInput {
            text: &inner,
            display_name: "inner.json",
        },
    ])
    .expect("decode nested surfaces");

    assert_eq!(artifact.flux_surfaces.len(), 2);
    assert_eq!(artifact.flux_surfaces[0].id, "flux_surface_001");
    assert_eq!(artifact.flux_surfaces[0].volume_label, Some(0.1));
    assert_eq!(artifact.flux_surfaces[1].volume_label, Some(0.2));
    assert_eq!(artifact.flux_surfaces[0].positions[0], [1.2, 0.0, 0.0]);
    assert_eq!(artifact.flux_surfaces[1].positions[0], [1.5, 0.0, 0.0]);
    assert_eq!(artifact.source.source_sha256.len(), 64);
}

#[test]
fn multi_surface_artifact_preserves_input_order_when_unlabeled() {
    let outer = bare_surface_json(1.3, None).to_string();
    let inner = bare_surface_json(1.0, None).to_string();

    let artifact = decode_flux_surface_set_render_artifact(&[
        FluxSurfaceInput {
            text: &outer,
            display_name: "outer.json",
        },
        FluxSurfaceInput {
            text: &inner,
            display_name: "inner.json",
        },
    ])
    .expect("decode unlabeled nested surfaces");

    assert_eq!(artifact.flux_surfaces.len(), 2);
    assert_eq!(artifact.flux_surfaces[0].id, "flux_surface_001");
    assert_eq!(artifact.flux_surfaces[1].id, "flux_surface_002");
    assert_eq!(artifact.flux_surfaces[0].volume_label, None);
    assert_eq!(artifact.flux_surfaces[1].volume_label, None);
    assert_eq!(artifact.flux_surfaces[0].positions[0], [1.5, 0.0, 0.0]);
    assert_eq!(artifact.flux_surfaces[1].positions[0], [1.2, 0.0, 0.0]);
}

fn bare_surface_json(major_radius: f64, label: Option<f64>) -> serde_json::Value {
    let surface = json!({
        "@class": "SurfaceXYZTensorFourier",
        "nfp": 1,
        "stellsym": true,
        "mpol": 1,
        "ntor": 1,
        "clamped_dims": [false, false, false],
        "dofs": {
            "@class": "DOFs",
            "names": ["x(0,0)", "x(1,0)", "z(2,0)"],
            "x": {
                "@class": "array",
                "data": [major_radius, 0.2, 0.2]
            }
        }
    });
    match label {
        Some(targetlabel) => json!({
            "simsopt_objs": {
                "SurfaceXYZTensorFourier1": surface,
                "BoozerSurface1": {
                    "@class": "BoozerSurface",
                    "surface": {"$type": "ref", "value": "SurfaceXYZTensorFourier1"},
                    "targetlabel": targetlabel
                }
            }
        }),
        None => json!({
            "simsopt_objs": {
                "SurfaceXYZTensorFourier1": surface
            }
        }),
    }
}

fn boozer_wrapped_surface_json(major_radius: f64, label: f64) -> serde_json::Value {
    bare_surface_json(major_radius, Some(label))
}
