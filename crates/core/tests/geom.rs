//! Geometry parity + mesh-invariant tests for the `geom` module.
//!
//! `frames_coil10.json` is `frames(COILS["10"], PARAMS.winding_R0)` dumped
//! verbatim from the HTML by `tools/gen_golden.mjs`, so the frame test pins the
//! Rust port against the reference's own math. The mesh tests assert the
//! invariants the Phase-5 parry3d engine relies on: a closed, consistently-wound
//! (outward) U-channel and finite, correctly-counted vertices.

use std::collections::HashMap;

use hbt_clearance_core::{
    frames, tube, u_channel, u_channel_from_params, u_channel_from_params_framed,
    u_channel_inboard_relief, u_channel_inboard_relief_from_params_framed, winding_pack,
    winding_pack_from_params, winding_pack_from_params_framed, wrapped_grid_mesh, Coil, CoilSet,
    Frame, Mesh, Params, SectionExtents, UmbilicSection, WireLayout,
};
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

fn connected_component_count(m: &Mesh) -> usize {
    fn root(parent: &mut [usize], index: usize) -> usize {
        if parent[index] != index {
            parent[index] = root(parent, parent[index]);
        }
        parent[index]
    }

    fn union(parent: &mut [usize], a: u32, b: u32) {
        let ra = root(parent, a as usize);
        let rb = root(parent, b as usize);
        if ra != rb {
            parent[rb] = ra;
        }
    }

    let mut parent: Vec<usize> = (0..m.positions.len()).collect();
    for f in m.indices.chunks_exact(3) {
        union(&mut parent, f[0], f[1]);
        union(&mut parent, f[1], f[2]);
        union(&mut parent, f[2], f[0]);
    }

    let mut seen = vec![false; m.positions.len()];
    let mut count = 0usize;
    for i in 0..m.positions.len() {
        let r = root(&mut parent, i);
        if !seen[r] {
            seen[r] = true;
            count += 1;
        }
    }
    count
}

#[test]
fn wrapped_grid_mesh_builds_closed_torus_topology() {
    let mesh = wrapped_grid_mesh(12, 8, |u, v| {
        let phi = std::f64::consts::TAU * u as f64 / 12.0;
        let theta = std::f64::consts::TAU * v as f64 / 8.0;
        let major = 1.0;
        let minor = 0.2;
        let r = major + minor * theta.cos();
        [r * phi.cos(), r * phi.sin(), minor * theta.sin()]
    });

    assert_eq!(mesh.positions.len(), 12 * 8);
    assert_eq!(mesh.indices.len(), 12 * 8 * 2 * 3);
    assert!(all_finite(&mesh));
    assert_closed_oriented_manifold(&mesh);
    assert!(
        signed_volume_x6(&mesh) > 0.0,
        "wrapped grid must be wound outward"
    );
}

fn assert_same_point(a: [f32; 3], b: [f32; 3], label: &str) {
    for d in 0..3 {
        assert!(
            (a[d] - b[d]).abs() < 1e-7,
            "{label}[{d}] changed: {} vs {}",
            a[d],
            b[d]
        );
    }
}

fn point_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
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
fn u_channel_inboard_relief_matches_symmetric_profile_when_relief_is_zero() {
    let coil = coil10();
    let params = Params::default();
    let half_w = params.bracket_w_mm / 2000.0;
    let half_d = params.bracket_d_mm / 2000.0;

    let direct = u_channel(&coil, params.winding_r0, half_w, half_d, 0.003);
    let relieved = u_channel_inboard_relief(
        &coil,
        params.winding_r0,
        SectionExtents {
            half_w,
            half_d,
            radial_offset: 0.0,
        },
        half_d,
        None,
        0.003,
    );

    assert_eq!(direct, relieved);
}

#[test]
fn u_channel_inboard_relief_moves_only_inboard_profile_vertices() {
    let coil = coil10();
    let params = Params::default();
    let half_w = params.bracket_w_mm / 2000.0;
    let half_d = params.bracket_d_mm / 2000.0;
    let relief_m = 0.001;
    let regular = u_channel(&coil, params.winding_r0, half_w, half_d, 0.003);
    let relieved = u_channel_inboard_relief(
        &coil,
        params.winding_r0,
        SectionExtents {
            half_w,
            half_d,
            radial_offset: 0.0,
        },
        half_d - relief_m,
        None,
        0.003,
    );
    let fr = frames(&coil, params.winding_r0);
    const PROFILE_VERTEX_COUNT: usize = 8;

    for (ring, point) in coil.iter().enumerate() {
        let cylindrical_radius = (point[0] * point[0] + point[1] * point[1]).sqrt();
        let cylindrical_outward = [
            point[0] / cylindrical_radius,
            point[1] / cylindrical_radius,
            0.0,
        ];
        let radial = fr[ring].radial;
        let radial_points_inboard =
            radial[0] * -cylindrical_outward[0] + radial[1] * -cylindrical_outward[1] >= 0.0;
        let inboard_vertices = if radial_points_inboard {
            [2usize, 3, 6, 7]
        } else {
            [0usize, 1, 4, 5]
        };

        for profile_index in 0..PROFILE_VERTEX_COUNT {
            let mesh_index = ring * PROFILE_VERTEX_COUNT + profile_index;
            let before = regular.positions[mesh_index];
            let after = relieved.positions[mesh_index];
            if inboard_vertices.contains(&profile_index) {
                let moved = point_distance(before, after);
                assert!(
                    (moved - relief_m as f32).abs() < 1e-6,
                    "ring {ring} profile vertex {profile_index} moved {moved} m"
                );
            } else {
                assert_same_point(before, after, "outboard profile vertex");
            }
        }
    }
    assert_closed_oriented_manifold(&relieved);
    assert!(
        signed_volume_x6(&relieved) > 0.0,
        "relieved U-channel must remain outward-wound"
    );
}

#[test]
fn u_channel_inboard_relief_respects_cylindrical_radius_selector() {
    let coil = coil10();
    let params = Params::default();
    let half_w = params.bracket_w_mm / 2000.0;
    let half_d = params.bracket_d_mm / 2000.0;

    let direct = u_channel(&coil, params.winding_r0, half_w, half_d, 0.003);
    let relieved = u_channel_inboard_relief(
        &coil,
        params.winding_r0,
        SectionExtents {
            half_w,
            half_d,
            radial_offset: 0.0,
        },
        half_d - 0.001,
        Some(0.0),
        0.003,
    );

    assert_eq!(direct, relieved);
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

#[test]
fn winding_pack_is_closed_manifold_with_expected_counts() {
    let coil = coil10();
    let n = coil.len();
    let params = Params::default();
    let half_w = params.bracket_w_mm / 2000.0;
    let half_d = params.bracket_d_mm / 2000.0;

    let mesh = winding_pack(&coil, params.winding_r0, half_w, half_d);

    // One 4-corner rectangle ring swept per centerline point.
    assert_eq!(
        mesh.positions.len(),
        n * 4,
        "winding-pack vertex count = n * 4 rectangle corners"
    );
    assert_eq!(
        mesh.indices.len(),
        n * 4 * 2 * 3,
        "winding-pack index count = n*4 quads * 2 tris * 3"
    );
    assert!(all_finite(&mesh), "all winding-pack vertices finite");
    // Closed sweep of a closed ring: a boundary-free oriented manifold.
    assert_closed_oriented_manifold(&mesh);
}

/// A 4-point umbilic test coil with an explicit unit frame (tangential = +X,
/// radial = +Y, tangent = +Z) on the z-axis, so every swept cross-section
/// vertex's x is purely its tangential offset — the pack's x-extent then equals
/// the umbilic jacket half-width exactly, independent of the centerline shape.
fn umbilic_unit_frame_coil() -> Coil {
    let points = vec![
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 0.1],
        [0.0, 0.0, 0.2],
        [0.0, 0.0, 0.3],
    ];
    let frame = Frame {
        tangent: [0.0, 0.0, 1.0],
        radial: [0.0, 1.0, 0.0],
        tangential: [1.0, 0.0, 0.0],
    };
    Coil {
        frames: Some(vec![frame; points.len()]),
        id: "umbilic_test".to_string(),
        points,
        section: None,
    }
}

/// Inches -> metres for drawing-derived umbilic figures in this test.
const INCH_M: f64 = 0.0254;
/// The umbilic jacket outer half-width, m — 1.086 in / 2. Mirrors the private
/// `geom` constant so the test pins the drawing figure independently of the code.
const UMBILIC_JACKET_HALF_WIDTH_M: f64 = 1.086 * INCH_M / 2.0;
/// The umbilic jacket outer half-depth, m — 0.640 in / 2.
const UMBILIC_JACKET_HALF_DEPTH_M: f64 = 0.640 * INCH_M / 2.0;
/// Number of conductor filaments shown by the as-built umbilic cross-section.
const UMBILIC_FILAMENT_COUNT: usize = 7;

fn max_abs_axis(m: &Mesh, axis: usize) -> f64 {
    m.positions
        .iter()
        .map(|p| p[axis].abs() as f64)
        .fold(0.0, f64::max)
}

/// Largest absolute tangential (x) coordinate over a mesh's vertices.
fn max_abs_x(m: &Mesh) -> f64 {
    max_abs_axis(m, 0)
}

#[test]
fn umbilic_winding_pack_matches_jacket_envelope_and_seven_filaments() {
    let coil = umbilic_unit_frame_coil();
    let params = Params::default();

    let umbilic = winding_pack_from_params_framed(&coil, &params);
    // The bare rectangular bracket sweep of the same centerline, for comparison.
    let bare_rect = winding_pack_from_params(&coil.points, &params);

    assert!(all_finite(&umbilic), "all umbilic-pack vertices finite");
    assert!(
        (max_abs_x(&umbilic) - UMBILIC_JACKET_HALF_WIDTH_M).abs() < 1e-6,
        "umbilic pack tangential extent must equal the umbilic jacket half-width, \
         not the wider banana bracket"
    );
    assert!(
        (max_abs_axis(&umbilic, 1) - UMBILIC_JACKET_HALF_DEPTH_M).abs() < 1e-6,
        "umbilic pack radial extent must equal the 0.640 in jacket depth"
    );
    assert_eq!(
        connected_component_count(&umbilic),
        2 + UMBILIC_FILAMENT_COUNT,
        "umbilic as-built pack should contain the outer jacket, cavity wall, and \
         seven independent filament tubes"
    );
    assert!(
        umbilic.positions.len() > bare_rect.positions.len(),
        "umbilic pack adds a trapezoidal cavity wall and seven filament tubes beyond \
         the bare rectangle ring"
    );
}

#[test]
fn umbilic_u_channel_is_narrower_than_the_banana_bracket() {
    let coil = umbilic_unit_frame_coil();
    let params = Params::default();
    let banana_bracket_half_w = params.bracket_w_mm / 2000.0;

    let mesh = u_channel_from_params_framed(&coil, &params);

    assert!(
        (max_abs_x(&mesh) - UMBILIC_JACKET_HALF_WIDTH_M).abs() < 1e-6,
        "umbilic clearance envelope must sweep the narrower umbilic jacket width"
    );
    assert!(
        UMBILIC_JACKET_HALF_WIDTH_M < banana_bracket_half_w,
        "the umbilic jacket must be narrower than the banana bracket (per-family \
         width regression guard)"
    );
}

#[test]
fn umbilic_relief_probe_preserves_jacket_width_and_supplied_frame() {
    let coil = umbilic_unit_frame_coil();
    let params = Params::default();
    let inboard_half_depth_mm = params.bracket_d_mm / 2.0 - 1.0;

    let mesh =
        u_channel_inboard_relief_from_params_framed(&coil, &params, inboard_half_depth_mm, None);

    assert!(all_finite(&mesh), "all framed relief vertices finite");
    assert!(
        (max_abs_x(&mesh) - UMBILIC_JACKET_HALF_WIDTH_M).abs() < 1e-6,
        "report-only relief probes must keep umbilic coils at the supplied-frame \
         jacket width instead of falling back to the banana winding-axis channel"
    );
}

/// [`umbilic_unit_frame_coil`] carrying an explicit file-supplied cross-section.
fn umbilic_coil_with_section(section: UmbilicSection) -> Coil {
    Coil {
        section: Some(section),
        ..umbilic_unit_frame_coil()
    }
}

#[test]
fn supplied_section_drives_the_swept_envelope_not_the_legacy_jacket() {
    // floor143's audited jacket: 24 × 7 mm, five strands single-layer — the case
    // that motivated per-coil sections (its 7 mm depth is <½ the legacy 16.256 mm).
    let section = UmbilicSection {
        jacket_w_m: 0.024,
        jacket_d_m: 0.007,
        wire_layout: WireLayout::SingleLayer,
        wire_count: 5,
    };
    let coil = umbilic_coil_with_section(section);
    let params = Params::default();

    // This coil's frame puts tangential on x and radial on y, so the swept mesh's
    // x-extent is the jacket half-width and its y-extent the jacket half-depth.
    let clearance = u_channel_from_params_framed(&coil, &params);
    assert!(
        (max_abs_x(&clearance) - 0.012).abs() < 1e-6,
        "clearance envelope must sweep the section's 24 mm width (half 12 mm), not \
         the legacy 27.58 mm jacket"
    );
    assert!(
        (max_abs_axis(&clearance, 1) - 0.0035).abs() < 1e-6,
        "clearance envelope must sweep the section's 7 mm depth (half 3.5 mm), not \
         the legacy 16.256 mm jacket"
    );

    // The as-built pack tracks the same outer section, plus its five-filament bundle.
    let pack = winding_pack_from_params_framed(&coil, &params);
    assert!(
        (max_abs_x(&pack) - 0.012).abs() < 1e-6,
        "as-built pack outer width must match the section, not the legacy jacket"
    );
    assert_eq!(
        connected_component_count(&pack),
        2 + 5,
        "as-built pack is the jacket, cavity wall, and five section filaments"
    );
}

#[test]
fn params_override_takes_precedence_over_the_supplied_umbilic_section() {
    let section = UmbilicSection {
        jacket_w_m: 0.024,
        jacket_d_m: 0.007,
        wire_layout: WireLayout::SingleLayer,
        wire_count: 5,
    };
    let coil = umbilic_coil_with_section(section);
    let params = Params {
        umb_jacket_w_mm: Some(41.0),
        umb_jacket_d_mm: Some(11.3),
        ..Params::default()
    };

    let clearance = u_channel_from_params_framed(&coil, &params);
    assert!(
        (max_abs_x(&clearance) - 0.0205).abs() < 1e-6,
        "what-if width override must replace the file-supplied 24 mm section"
    );
    assert!(
        (max_abs_axis(&clearance, 1) - 0.00565).abs() < 1e-6,
        "what-if depth override must replace the file-supplied 7 mm section"
    );

    let pack = winding_pack_from_params_framed(&coil, &params);
    assert!(
        (max_abs_x(&pack) - 0.0205).abs() < 1e-6,
        "display pack and clearance envelope must share the width override"
    );
    assert!(
        (max_abs_axis(&pack, 1) - 0.00565).abs() < 1e-6,
        "display pack and clearance envelope must share the depth override"
    );
}

#[test]
fn banana_relief_probe_matches_legacy_centerline_sweep() {
    let params = Params::default();
    let banana = Coil::new("banana_test".to_string(), coil10());
    let half_w = params.bracket_w_mm / 2000.0;
    let half_d = params.bracket_d_mm / 2000.0;
    let inboard_half_d = half_d - 0.001;

    let direct = u_channel_inboard_relief(
        &banana.points,
        params.winding_r0,
        SectionExtents {
            half_w,
            half_d,
            radial_offset: params.bracket_d_offset_mm / 1000.0,
        },
        inboard_half_d,
        Some(0.0),
        0.003,
    );
    let framed = u_channel_inboard_relief_from_params_framed(
        &banana,
        &params,
        inboard_half_d * 1000.0,
        Some(0.0),
    );

    assert_eq!(
        framed, direct,
        "frame-aware relief must be byte-identical for frame-less banana coils"
    );
}

#[test]
fn winding_pack_framed_is_unchanged_for_banana_coils() {
    let params = Params::default();
    let banana = Coil::new("banana_test".to_string(), coil10());

    // A frame-less coil must still get the plain rectangular bracket sweep.
    assert_eq!(
        winding_pack_from_params_framed(&banana, &params),
        winding_pack_from_params(&banana.points, &params),
        "banana as-built pack must stay identical to the pre-umbilic rect sweep"
    );
}

/// A raw Boozer-surface JSON carries no hardware information, so the section it
/// is rendered and audited at is a decision the viewer makes on its behalf. That
/// decision used to be the Type KK 46.1772 x 16.256 mm pack; it is now the
/// measured run-of-path section of the corrected 52 mm customer sweep. Pin it,
/// because nothing else in the suite did — this change was invisible to all 391
/// existing tests.
#[test]
fn raw_boozer_json_renders_at_the_measured_52mm_section() {
    let artifact = hbt_clearance_core::decode_boozer_surface_json(
        include_str!("fixtures/boozer_raw_edge_m13.json"),
        "boozer_raw_edge_m13.json",
    )
    .expect("raw fixture should decode");

    let params = artifact.to_params();
    assert_eq!(params.bracket_w_mm, hbt_clearance_core::STEP_52MM_WIDTH_MM);
    assert_eq!(params.bracket_d_mm, hbt_clearance_core::STEP_52MM_DEPTH_MM);
    assert_eq!(
        params.bracket_d_offset_mm, 0.0,
        "the run-of-path section is centred on the centerline to 0.001 mm rms"
    );
    assert_ne!(
        params.bracket_d_mm, 16.256,
        "must no longer fall back to the Type KK depth"
    );
}

/// The fallback is a fallback: an artifact that states its own contract keeps it.
/// Guards against the decode default leaking onto the viewer-JSON path, which
/// would silently restate every delivered receipt's envelope.
#[test]
fn a_stated_hardware_contract_still_beats_the_52mm_fallback() {
    let mut artifact = hbt_clearance_core::decode_boozer_surface_json(
        include_str!("fixtures/boozer_raw_edge_m13.json"),
        "boozer_raw_edge_m13.json",
    )
    .expect("raw fixture should decode");

    artifact.hardware_contract = Some(hbt_clearance_core::RenderHardwareContract {
        contract_id: "type_kk_legacy".to_string(),
        bracket_width_mm: 46.1772,
        bracket_depth_mm: 16.256,
        bracket_depth_offset_mm: 0.0,
        orientation: None,
        section_shape: None,
    });

    let params = artifact.to_params();
    assert_eq!(params.bracket_w_mm, 46.1772);
    assert_eq!(params.bracket_d_mm, 16.256);
    assert_eq!(
        params.section_shape,
        hbt_clearance_core::SectionShape::Parametric,
        "a contract that names no shape keeps the parametric outline; the \
         measured 52 mm shape belongs to the 52 mm section, not to this one"
    );
}

/// A zero offset must reproduce the historical symmetric sweep bit-for-bit, and a
/// non-zero offset must actually move the solid radially by that amount — not
/// resize it. Asserted on the swept mesh, not on the parameter that produced it.
#[test]
fn radial_offset_translates_the_pack_without_resizing_it() {
    let coil = [
        [0.9, 0.0, 0.0],
        [0.0, 0.9, 0.0],
        [-0.9, 0.0, 0.0],
        [0.0, -0.9, 0.0],
    ];
    let fr = frames(&coil, 0.903);
    let (half_w, half_d) = (0.0262782, 0.00654105);
    let offset = 0.0025;

    let centred = hbt_clearance_core::winding_pack_with_frames(&coil, &fr, half_w, half_d);
    let same = hbt_clearance_core::winding_pack_with_frames_offset(
        &coil,
        &fr,
        SectionExtents {
            half_w,
            half_d,
            radial_offset: 0.0,
        },
    );
    assert_eq!(
        centred.positions, same.positions,
        "offset 0.0 must be bit-identical to the symmetric sweep"
    );

    let shifted = hbt_clearance_core::winding_pack_with_frames_offset(
        &coil,
        &fr,
        SectionExtents {
            half_w,
            half_d,
            radial_offset: offset,
        },
    );
    assert_eq!(shifted.positions.len(), centred.positions.len());
    assert_eq!(
        shifted.indices, centred.indices,
        "topology must be unchanged"
    );

    // The offset shifts both radial faces by the same amount, so the sweep is a
    // pure translation along each station's own radial direction: every vertex
    // must move by exactly `offset`, and none may move by any other distance.
    // (Cylindrical radius is the wrong probe here -- a corner's radius mixes in
    // the tangential half-width, which is why the span test it replaces failed.)
    let displacements: Vec<f64> = centred
        .positions
        .iter()
        .zip(shifted.positions.iter())
        .map(|(a, b)| {
            let d = [
                (b[0] - a[0]) as f64,
                (b[1] - a[1]) as f64,
                (b[2] - a[2]) as f64,
            ];
            (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
        })
        .collect();
    let worst = displacements
        .iter()
        .map(|d| (d - offset).abs())
        .fold(0.0_f64, f64::max);
    // Mesh positions are stored as f32, so at a ~0.9 m radius the representable
    // resolution is ~1e-7 m. 1e-6 m is comfortably above that noise floor and
    // 2500x below the 2.5 mm offset being asserted, so it still fails loudly if
    // the sweep scales instead of translating.
    assert!(
        worst < 1e-6,
        "every vertex must translate by exactly the offset; worst deviation {worst:e} m"
    );
}

/// `coil_outer_half_extents` documents itself as "the single source of truth for
/// how big is this coil's envelope, shared by the clearance U-channel and the
/// as-built pack so display and clearance never disagree". The inboard-relief
/// probe resolves its size through that same function, so it must honour the
/// radial offset too — otherwise the relief mesh is built centred while the pack
/// it is probing is displaced, and `hardware_contact_report` reports a clearance
/// for a coil that is not where the viewer draws it.
///
/// Relief is switched OFF here (`Some(0.0)`: no ring has cylindrical radius <= 0)
/// so the probe reduces to the plain framed U-channel. That isolates the offset:
/// with relief active the section is deliberately NOT a translation, because
/// `inboard_half_d` is an absolute inboard extent the caller owns.
#[test]
fn the_inboard_relief_probe_honours_the_radial_offset() {
    use hbt_clearance_core::{Coil, Params};

    let points = vec![
        [0.9, 0.0, 0.0],
        [0.0, 0.9, 0.0],
        [-0.9, 0.0, 0.0],
        [0.0, -0.9, 0.0],
    ];
    let coil = Coil::new("banana_001".to_string(), points);

    let mut params = Params {
        bracket_w_mm: 52.5564,
        bracket_d_mm: 13.0821,
        bracket_d_offset_mm: 0.0,
        ..Params::default()
    };

    let nominal_half_d_mm = params.bracket_d_mm / 2.0;
    let centred =
        u_channel_inboard_relief_from_params_framed(&coil, &params, nominal_half_d_mm, Some(0.0));

    params.bracket_d_offset_mm = 2.5;
    let offset =
        u_channel_inboard_relief_from_params_framed(&coil, &params, nominal_half_d_mm, Some(0.0));

    let worst = centred
        .positions
        .iter()
        .zip(offset.positions.iter())
        .map(|(a, b)| {
            let d = [
                (b[0] - a[0]) as f64,
                (b[1] - a[1]) as f64,
                (b[2] - a[2]) as f64,
            ];
            (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
        })
        .fold(0.0_f64, f64::max);

    assert!(
        (worst - 0.0025).abs() < 1e-6,
        "the relief probe must translate with the offset like every other sweep; \
         largest vertex movement was {worst:e} m, expected 2.5e-3 m"
    );

    // And with relief actually applied the offset must still reach the OUTBOARD
    // face, so the probe never silently reports on a centred coil.
    let relieved_centred =
        u_channel_inboard_relief_from_params_framed(&coil, &params, 4.0, Some(10.0));
    let mut flat = Params::clone(&params);
    flat.bracket_d_offset_mm = 0.0;
    let relieved_flat = u_channel_inboard_relief_from_params_framed(&coil, &flat, 4.0, Some(10.0));
    assert_ne!(
        relieved_centred.positions, relieved_flat.positions,
        "a relieved ring must still track the offset on its outboard face"
    );
}
