//! Surface-to-surface interference engine tests.
//!
//! Two layers:
//! 1. **Asset-free unit fixtures** — axis-aligned cube `geom::Mesh`es a *known*
//!    gap apart prove the parry3d wiring, the metres→mm unit conversion, and the
//!    witness-point correctness with no external file.
//! 2. **GLB integration sanity** — loads `../../../hbt_assembly.glb` (via the
//!    `gltf` dev-dependency), extracts the vessel + shell structures and the
//!    golden coil set, runs `interference`, and asserts physically plausible
//!    clearances: coils clear of each other and the shell, but their as-built
//!    brackets binding the tight vessel inner wall (the headline finding — see
//!    the coil↔vessel block). There is no JS golden for interference (it is the
//!    new capability), so these bands are generous but meaningful; the actual
//!    values are printed with `eprintln!` (visible under `--nocapture`).

use hbt_clearance_core::{
    coil_pair_contacts, hardware_contacts, hardware_violations, interference,
    parse_boozer_render_artifact, trimesh_from_mesh, CadDeviationError, Coil, CoilFamily,
    CoilPairFamily, CoilPairSeverity, CoilSet, Contact, Frame, HardwareGroup, HardwareTarget, Mesh,
    Params, COIL_COIL_NEAR_MISS_MM,
};

// ---------------------------------------------------------------------------
// Asset-free unit fixtures.
// ---------------------------------------------------------------------------

/// An axis-aligned cube `geom::Mesh` of side `size` (m), min-corner at `origin`,
/// wound outward, as 12 triangles over 8 vertices.
fn cube(origin: [f32; 3], size: f32) -> Mesh {
    cuboid(origin, [size, size, size])
}

/// An axis-aligned closed box `geom::Mesh` with per-axis extents `size` (m),
/// min-corner at `origin`, wound outward — `cube` with anisotropic extents,
/// for plate-like fixtures.
fn cuboid(origin: [f32; 3], size: [f32; 3]) -> Mesh {
    let [ox, oy, oz] = origin;
    let [sx, sy, sz] = size;
    let positions = vec![
        [ox, oy, oz],                // 0
        [ox + sx, oy, oz],           // 1
        [ox + sx, oy + sy, oz],      // 2
        [ox, oy + sy, oz],           // 3
        [ox, oy, oz + sz],           // 4
        [ox + sx, oy, oz + sz],      // 5
        [ox + sx, oy + sy, oz + sz], // 6
        [ox, oy + sy, oz + sz],      // 7
    ];
    // Outward-wound (CCW seen from outside) faces: -z, +z, -y, +y, -x, +x.
    let indices = vec![
        0, 3, 2, 0, 2, 1, // -z (bottom)
        4, 5, 6, 4, 6, 7, // +z (top)
        0, 1, 5, 0, 5, 4, // -y (front)
        3, 7, 6, 3, 6, 2, // +y (back)
        0, 4, 7, 0, 7, 3, // -x (left)
        1, 2, 6, 1, 6, 5, // +x (right)
    ];
    Mesh { positions, indices }
}

fn unit_frames(count: usize) -> Vec<Frame> {
    vec![
        Frame {
            tangent: [1.0, 0.0, 0.0],
            radial: [0.0, 1.0, 0.0],
            tangential: [0.0, 0.0, 1.0],
        };
        count
    ]
}

#[test]
fn coil_family_uses_supplied_frames_as_the_ssot() {
    let banana = Coil::new(
        "json1:banana_001".to_string(),
        vec![[0.0, 0.0, 0.0], [0.1, 0.0, 0.0], [0.2, 0.0, 0.0]],
    );
    let umbilic = Coil {
        id: "txt1:coil1".to_string(),
        points: banana.points.clone(),
        frames: Some(unit_frames(banana.points.len())),
        section: None,
    };

    assert!(!banana.is_umbilic());
    assert_eq!(banana.family(), CoilFamily::Banana);
    assert!(umbilic.is_umbilic());
    assert_eq!(umbilic.family(), CoilFamily::Umbilic);
    assert_eq!(
        CoilPairFamily::from_families(banana.family(), umbilic.family()),
        CoilPairFamily::CrossType
    );
    assert_eq!(
        CoilPairFamily::from_families(banana.family(), CoilFamily::Banana),
        CoilPairFamily::SameType(CoilFamily::Banana)
    );
}

#[test]
fn coil_pair_severity_buckets_contact_edges() {
    let hit = Contact {
        gap_mm: 0.0,
        witness: None,
        overlapping: false,
    };
    assert_eq!(CoilPairSeverity::from_contact(&hit), CoilPairSeverity::Hit);

    let overlap = Contact {
        gap_mm: 3.0,
        witness: None,
        overlapping: true,
    };
    assert_eq!(
        CoilPairSeverity::from_contact(&overlap),
        CoilPairSeverity::Hit
    );

    let near = Contact {
        gap_mm: COIL_COIL_NEAR_MISS_MM,
        witness: None,
        overlapping: false,
    };
    assert_eq!(
        CoilPairSeverity::from_contact(&near),
        CoilPairSeverity::Near
    );

    let clear = Contact {
        gap_mm: COIL_COIL_NEAR_MISS_MM + 0.1,
        witness: None,
        overlapping: false,
    };
    assert_eq!(
        CoilPairSeverity::from_contact(&clear),
        CoilPairSeverity::Clear
    );
}

#[test]
fn coil_pair_contacts_matches_interference_coil_coil_branch() {
    let coils = CoilSet::from_coils(vec![
        Coil::new(
            "json1:banana_001".to_string(),
            vec![[0.9, 0.4, 0.5], [1.0, 0.4, 0.5], [1.1, 0.4, 0.5]],
        ),
        Coil::new(
            "json1:banana_002".to_string(),
            vec![[0.9, 0.7, 0.5], [1.0, 0.7, 0.5], [1.1, 0.7, 0.5]],
        ),
        Coil {
            id: "txt1:coil1".to_string(),
            points: vec![[1.3, 0.4, 0.5], [1.4, 0.4, 0.5], [1.5, 0.4, 0.5]],
            frames: Some(unit_frames(3)),
            section: None,
        },
    ]);
    let params = Params::default();
    let vessel = cube([4.0, 0.0, 0.0], 1.0);
    let shell = cube([6.0, 0.0, 0.0], 1.0);

    let pairs = coil_pair_contacts(&coils, &params);
    let report = interference(&coils, &params, &vessel, &shell);

    assert_eq!(
        pairs, report.coil_coil,
        "machine-independent pair API must preserve interference().coil_coil exactly"
    );
    assert_eq!(pairs.len(), 3, "three coils produce C(3, 2) pair contacts");
    assert!(
        pairs
            .iter()
            .any(|pair| pair.a == "json1:banana_001" && pair.b == "txt1:coil1"),
        "mixed banana/umbilic fixture should include its cross-family pair"
    );
}

/// Asset-free proof of the gap/overlap/witness contract: the engine's coil
/// inputs are centerlines, so we exercise the same `geom::Mesh → TriMesh → parry
/// query` path the engine's private `contact_between` uses, via the public
/// [`hbt_clearance_core::trimesh_from_mesh`] helper plus parry's own queries.
/// This pins the parry wiring, the metres→mm conversion, and witness correctness
/// with no external asset.
mod parry_probe {
    use hbt_clearance_core::{trimesh_from_mesh, MeshToTriMeshError};
    use parry3d::math::Pose;
    use parry3d::query::{self, ClosestPoints};

    use super::cube;

    /// Two cubes a known 2 m gap apart: distance ≈ 2000 mm, not overlapping, and
    /// the witness points straddle the gap on facing faces.
    #[test]
    fn known_gap_cubes_report_exact_distance_mm_and_witness() {
        let a = trimesh_from_mesh(&cube([0.0, 0.0, 0.0], 1.0)).expect("cube a");
        // Cube b min-corner at x=3 → faces at x=1 (a) and x=3 (b) ⇒ 2 m gap.
        let b = trimesh_from_mesh(&cube([3.0, 0.0, 0.0], 1.0)).expect("cube b");
        let id = Pose::IDENTITY;

        let overlapping = query::intersection_test(&id, &a, &id, &b).expect("intersection_test");
        assert!(!overlapping, "2 m-apart cubes must not overlap");

        let gap_m = query::distance(&id, &a, &id, &b).expect("distance");
        let gap_mm = gap_m * 1000.0;
        assert!(
            (gap_mm - 2000.0).abs() < 1e-2,
            "expected ~2000 mm gap, got {gap_mm} mm"
        );

        match query::closest_points(&id, &a, &id, &b, 10.0).expect("closest_points") {
            ClosestPoints::WithinMargin(on_a, on_b) => {
                // Closest faces: a's +x face at x=1, b's -x face at x=3.
                assert!((on_a.x - 1.0).abs() < 1e-4, "witness on_a.x = {}", on_a.x);
                assert!((on_b.x - 3.0).abs() < 1e-4, "witness on_b.x = {}", on_b.x);
                let d = (on_b - on_a).length() * 1000.0;
                assert!(
                    (d - 2000.0).abs() < 1e-1,
                    "witness separation {d} mm != gap"
                );
            }
            other => panic!("expected WithinMargin, got {other:?}"),
        }
    }

    /// Overlapping cubes report `overlapping = true` and a touching/penetrating
    /// distance of 0 (no single closest pair).
    #[test]
    fn overlapping_cubes_report_overlap_and_zero_gap() {
        let a = trimesh_from_mesh(&cube([0.0, 0.0, 0.0], 1.0)).expect("cube a");
        // Min-corner at (0.5, 0.5, 0.5): interpenetrates the unit cube at origin.
        let b = trimesh_from_mesh(&cube([0.5, 0.5, 0.5], 1.0)).expect("cube b");
        let id = Pose::IDENTITY;

        let overlapping = query::intersection_test(&id, &a, &id, &b).expect("intersection_test");
        assert!(overlapping, "interpenetrating cubes must overlap");

        let gap_m = query::distance(&id, &a, &id, &b).expect("distance");
        assert!(
            gap_m.abs() < 1e-6,
            "overlap distance must be 0, got {gap_m} m"
        );

        let cp = query::closest_points(&id, &a, &id, &b, 10.0).expect("closest_points");
        assert!(
            matches!(cp, ClosestPoints::Intersecting),
            "overlap closest_points must be Intersecting, got {cp:?}"
        );
    }

    #[test]
    fn partial_triangle_index_buffer_is_rejected() {
        let mut mesh = cube([0.0, 0.0, 0.0], 1.0);
        mesh.indices.push(0);

        let err = match trimesh_from_mesh(&mesh) {
            Ok(_) => panic!("partial trailing triangle must not be silently dropped"),
            Err(err) => err,
        };
        assert!(
            matches!(
                err,
                MeshToTriMeshError::IncompleteTriangleIndex { index_count } if index_count == mesh.indices.len()
            ),
            "unexpected mesh conversion error: {err}"
        );
    }
}

/// `hardware_contacts` is the boolean contact-coloring query: each coil's as-built
/// U-channel vs one merged hardware surface. These asset-free fixtures pin the
/// per-coil overlap verdict (a U-channel crossing a cube face overlaps; one far
/// away does not) without an external GLB.
mod hardware_contact_probe {
    use hbt_clearance_core::{
        hardware_clearances_with_coil_meshes, hardware_contacts, hardware_violations,
        hardware_violations_with_coil_meshes, hardware_violations_with_threshold,
        u_channel_from_params, Coil, CoilSet, HardwareSeverity, HardwareTarget, Params,
        SignedClearance, HARDWARE_NEAR_MISS_MM,
    };

    use super::cube;

    /// A short straight coil centerline along x, centered at `cx` (y = z = 0.5).
    fn coil_along_x(id: &str, cx: f64) -> Coil {
        Coil::new(
            id.to_string(),
            vec![[cx - 0.1, 0.5, 0.5], [cx, 0.5, 0.5], [cx + 0.1, 0.5, 0.5]],
        )
    }

    #[test]
    fn coil_crossing_hardware_face_overlaps() {
        // Unit cube spanning [0,1]^3; the coil centerline crosses its +x face (x=1).
        let hardware = vec![("cube".to_string(), cube([0.0, 0.0, 0.0], 1.0))];
        let coils = CoilSet::from_coils(vec![coil_along_x("json1:binder", 1.0)]);

        let report = hardware_contacts(&coils, &Params::default(), &hardware);

        assert_eq!(report.len(), 1);
        assert_eq!(report[0].coil, "json1:binder");
        assert!(
            report[0].overlapping(),
            "a U-channel crossing the cube face must overlap"
        );
        assert_eq!(
            report[0].touching,
            vec!["cube".to_string()],
            "the touched target is named"
        );
    }

    #[test]
    fn coil_clear_of_hardware_does_not_overlap() {
        let hardware = vec![("cube".to_string(), cube([0.0, 0.0, 0.0], 1.0))];
        // 10 m away on +x: the U-channel cannot reach the cube.
        let coils = CoilSet::from_coils(vec![coil_along_x("json1:clear", 11.0)]);

        let report = hardware_contacts(&coils, &Params::default(), &hardware);

        assert_eq!(report.len(), 1);
        assert!(
            !report[0].overlapping(),
            "a coil 10 m clear of the cube must not overlap"
        );
        assert!(report[0].touching.is_empty(), "no target is named");
    }

    #[test]
    fn per_coil_verdicts_name_the_touched_target() {
        // Two named targets: the coil crosses cube_a's face only, so exactly one
        // target is named — proving the per-target breakdown, not just the boolean.
        let hardware = vec![
            ("cube_a".to_string(), cube([0.0, 0.0, 0.0], 1.0)),
            ("cube_b".to_string(), cube([20.0, 0.0, 0.0], 1.0)),
        ];
        let coils = CoilSet::from_coils(vec![
            coil_along_x("json1:binder", 1.0),
            coil_along_x("json2:clear", 11.0),
        ]);

        let report = hardware_contacts(&coils, &Params::default(), &hardware);

        let binder = report
            .iter()
            .find(|c| c.coil == "json1:binder")
            .expect("binder present");
        let clear = report
            .iter()
            .find(|c| c.coil == "json2:clear")
            .expect("clear coil present");
        assert_eq!(
            binder.touching,
            vec!["cube_a".to_string()],
            "binder touches exactly cube_a"
        );
        assert!(!clear.overlapping(), "clear coil must not overlap");
    }

    #[test]
    fn hardware_violations_report_near_miss_gap_and_marker() {
        let hardware = vec![HardwareTarget::new(
            "cube",
            "Cube",
            cube([0.0, 0.0, 0.0], 1.0),
        )];
        let coils = CoilSet::from_coils(vec![coil_along_x("json1:near", 1.5)]);

        let report =
            hardware_violations_with_threshold(&coils, &Params::default(), &hardware, 1000.0);

        assert_eq!(report.len(), 1);
        assert_eq!(report[0].coil, "json1:near");
        assert_eq!(report[0].severity(), HardwareSeverity::Near);
        assert_eq!(report[0].targets.len(), 1);
        assert_eq!(report[0].targets[0].target_key, "cube");
        assert!(!report[0].targets[0].contact.overlapping);
        assert!(report[0].targets[0].contact.gap_mm > 0.0);
        assert!(
            report[0].targets[0].marker.is_some(),
            "near misses should carry closest-points marker witnesses"
        );
    }

    /// Pins the *production* 5 mm Near/Clear cutoff (`HARDWARE_NEAR_MISS_MM`) —
    /// the near-miss test above sidesteps it with a 1000 mm threshold. A 4 mm gap
    /// is a Near record; a 6 mm gap is dropped, leaving the coil Clear with no
    /// target records. Also exercises the rich `HardwareViolation` Clear-path
    /// accessors that the app consumes (only the legacy boolean API tested them).
    #[test]
    fn production_near_miss_cutoff_is_five_mm_and_clear_path_accessors() {
        let target = vec![HardwareTarget::new(
            "cube",
            "Cube",
            cube([0.0, 0.0, 0.0], 1.0),
        )];
        // 20 mm coil cubes facing the target's x = 1 m face at known gaps.
        let near = vec![("coil:near".to_string(), cube([1.004, 0.4, 0.4], 0.02))]; // 4 mm
        let clear = vec![("coil:clear".to_string(), cube([1.006, 0.4, 0.4], 0.02))]; // 6 mm

        let near_report =
            hardware_violations_with_coil_meshes(&near, &target, HARDWARE_NEAR_MISS_MM);
        assert_eq!(near_report.len(), 1);
        assert_eq!(near_report[0].severity(), HardwareSeverity::Near);
        assert_eq!(near_report[0].targets.len(), 1);
        let rec = &near_report[0].targets[0];
        assert!(!rec.contact.overlapping);
        assert!(
            (rec.contact.gap_mm - 4.0).abs() < 0.05,
            "4 mm gap, got {} mm",
            rec.contact.gap_mm
        );
        assert!(rec.marker.is_some());

        let clear_report =
            hardware_violations_with_coil_meshes(&clear, &target, HARDWARE_NEAR_MISS_MM);
        assert_eq!(clear_report.len(), 1);
        let coil = &clear_report[0];
        assert!(
            coil.targets.is_empty(),
            "a 6 mm gap is past the 5 mm cutoff → Clear"
        );
        assert_eq!(coil.severity(), HardwareSeverity::Clear);
        assert!(!coil.overlapping());
        assert_eq!(coil.worst_gap_mm(), None);
        assert!(coil.touching_labels().is_empty());

        let exact_report = hardware_clearances_with_coil_meshes(&clear, &target);
        let exact_target = &exact_report[0].targets[0];
        assert_eq!(exact_target.severity(), HardwareSeverity::Clear);
        assert!(
            (exact_target.contact.gap_mm - 6.0).abs() < 0.05,
            "the all-pair API must retain the exact 6 mm gap beyond the reporting band"
        );
        assert!(matches!(
            exact_target.signed_clearance(),
            SignedClearance::ExactSeparation(gap_mm) if (gap_mm - 6.0).abs() < 0.05
        ));
    }

    #[test]
    fn hardware_violations_reports_hit_marker() {
        let hardware = vec![HardwareTarget::new(
            "cube",
            "Cube",
            cube([0.0, 0.0, 0.0], 1.0),
        )];
        let coils = CoilSet::from_coils(vec![coil_along_x("json1:binder", 1.0)]);

        let report = hardware_violations(&coils, &Params::default(), &hardware);

        assert_eq!(report[0].severity(), HardwareSeverity::Hit);
        assert!(
            report[0].targets[0].marker.is_some(),
            "hits should carry a contact marker witness"
        );
    }

    #[test]
    fn hardware_violations_accept_supplied_coil_envelope_meshes() {
        let hardware = vec![HardwareTarget::new(
            "cube",
            "Cube",
            cube([0.0, 0.0, 0.0], 1.0),
        )];
        let coils = CoilSet::from_coils(vec![coil_along_x("json1:binder", 1.0)]);
        let params = Params::default();
        let canonical = hardware_violations(&coils, &params, &hardware);
        let coil_meshes = coils
            .iter()
            .map(|coil| {
                (
                    coil.id.clone(),
                    u_channel_from_params(&coil.points, &params),
                )
            })
            .collect::<Vec<_>>();

        let supplied =
            hardware_violations_with_coil_meshes(&coil_meshes, &hardware, HARDWARE_NEAR_MISS_MM);

        assert_eq!(supplied, canonical);
    }
}

/// Per-region contact records on `HardwareTargetContact` (Phase 2 of the
/// hit-point enumeration plan): connected overlap regions with penetration
/// depths, pinned on asset-free closed, outward-wound fixtures whose region
/// count, locations, and depths are known analytically.
mod contact_region_probe {
    use hbt_clearance_core::{
        hardware_violations_with_coil_meshes, hardware_violations_with_threshold, tube, Coil,
        CoilSet, HardwareGroup, HardwareSeverity, HardwareTarget, Mesh, Params, SignedClearance,
    };

    use super::{cube, cuboid};

    fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    fn open_quad_plate() -> Mesh {
        Mesh {
            positions: vec![
                [-1.0, -0.2, 0.0],
                [1.0, -0.2, 0.0],
                [1.0, 0.2, 0.0],
                [-1.0, 0.2, 0.0],
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
        }
    }

    fn cuboid_with_minus_x_port(origin: [f32; 3], size: [f32; 3]) -> Mesh {
        let Mesh { positions, indices } = cuboid(origin, size);
        let indices = indices
            .chunks_exact(3)
            .filter(|tri| {
                tri.iter()
                    .any(|&idx| positions[idx as usize][0] != origin[0])
            })
            .flat_map(|tri| tri.iter().copied())
            .collect();
        Mesh { positions, indices }
    }

    fn ring_piercing_plate() -> Vec<(String, Mesh)> {
        let centerline: Vec<[f64; 3]> = (0..96)
            .map(|k| {
                let theta = k as f64 / 96.0 * std::f64::consts::TAU;
                [0.5 * theta.cos(), 0.0, 0.5 * theta.sin()]
            })
            .collect();
        vec![("json1:ring".to_string(), tube(&centerline, 0.05, 24))]
    }

    /// A closed tube ring piercing a thin plate twice must report exactly two
    /// contact regions, one per pass, each located at its analytic crossing.
    #[test]
    fn tube_crossing_plate_twice_yields_two_regions_at_the_crossings() {
        // Circular centerline of radius 0.5 m in the xz-plane swept into a
        // closed tube of radius 0.05 m; the plate spans z ∈ [-0.005, 0.005],
        // so the ring pierces it near (0.5, 0, 0) and (-0.5, 0, 0).
        let centerline: Vec<[f64; 3]> = (0..96)
            .map(|k| {
                let theta = k as f64 / 96.0 * std::f64::consts::TAU;
                [0.5 * theta.cos(), 0.0, 0.5 * theta.sin()]
            })
            .collect();
        let coil_meshes = vec![("json1:ring".to_string(), tube(&centerline, 0.05, 24))];
        let plate = cuboid([-1.0, -0.2, -0.005], [2.0, 0.4, 0.01]);
        let hardware = vec![HardwareTarget::new("plate", "Plate", plate)];

        let report = hardware_violations_with_coil_meshes(&coil_meshes, &hardware, 5.0);

        assert_eq!(report.len(), 1);
        assert_eq!(report[0].severity(), HardwareSeverity::Hit);
        let record = &report[0].targets[0];
        assert!(record.contact.overlapping);
        assert_eq!(
            record.regions.len(),
            2,
            "two plate passes must yield two regions, got {:?}",
            record.regions
        );
        // Exactly one region per analytic pierce point, within a tube radius
        // plus the crossing band's axial extent (≤ 0.1 m).
        for expected in [[0.5_f32, 0.0, 0.0], [-0.5, 0.0, 0.0]] {
            let near = record
                .regions
                .iter()
                .filter(|region| distance(region.representative, expected) < 0.1)
                .count();
            assert_eq!(
                near, 1,
                "expected exactly one region near {expected:?}, got {:?}",
                record.regions
            );
        }
        // Full pierce through the 10 mm plate: the deepest tube vertices sit
        // on the ring at the plate mid-plane, 5 mm from either face. The plate is
        // a closed box, so depth is reported (`Some`).
        for region in &record.regions {
            let depth = region.deepest_mm.expect("closed plate → trustworthy depth");
            assert!(
                (depth - 5.0).abs() < 0.2,
                "pierce depth should be ~plate half-thickness (5 mm), got {depth} mm"
            );
        }
        // The hit marker is anchored at one of the region representatives.
        let marker = record.marker.expect("hit carries a marker");
        assert!(
            record
                .regions
                .iter()
                .any(|region| region.representative == marker.on_a),
            "hit marker must sit on a region representative"
        );
    }

    /// A 20 mm coil cube penetrating 3 mm into the unit target cube reports a
    /// single region whose depth matches the analytic 3 mm overlap.
    #[test]
    fn cube_overlap_depth_matches_analytic_three_mm() {
        // Coil cube x ∈ [0.997, 1.017] vs target x ∈ [0, 1]: 3 mm overlap slab,
        // so the deepest coil vertices sit 3 mm inside the target's x = 1 face.
        let coil_meshes = vec![("json1:probe".to_string(), cube([0.997, 0.4, 0.4], 0.02))];
        let hardware = vec![HardwareTarget::new(
            "cube",
            "Cube",
            cube([0.0, 0.0, 0.0], 1.0),
        )];

        let report = hardware_violations_with_coil_meshes(&coil_meshes, &hardware, 5.0);

        let record = &report[0].targets[0];
        assert!(record.contact.overlapping);
        assert_eq!(
            record.regions.len(),
            1,
            "one overlap slab must yield one region, got {:?}",
            record.regions
        );
        let depth = record
            .deepest_mm()
            .expect("closed cube target → trustworthy depth");
        assert!(
            (depth - 3.0).abs() < 0.05,
            "expected ~3 mm penetration, got {depth} mm"
        );
        assert_eq!(Some(depth), record.regions[0].deepest_mm);
        assert!(matches!(
            record.signed_clearance(),
            SignedClearance::ExactPenetration(signed_mm)
                if (signed_mm + 3.0).abs() < 0.05
        ));
    }

    /// Near misses never carry regions — region extraction is hit-only.
    #[test]
    fn near_miss_record_keeps_regions_empty() {
        let coils = CoilSet::from_coils(vec![Coil {
            id: "json1:near".to_string(),
            points: vec![[1.4, 0.5, 0.5], [1.5, 0.5, 0.5], [1.6, 0.5, 0.5]],
            frames: None,
            section: None,
        }]);
        let hardware = vec![HardwareTarget::new(
            "cube",
            "Cube",
            cube([0.0, 0.0, 0.0], 1.0),
        )];

        let report =
            hardware_violations_with_threshold(&coils, &Params::default(), &hardware, 1000.0);

        let record = &report[0].targets[0];
        assert_eq!(record.severity(), HardwareSeverity::Near);
        assert!(!record.contact.overlapping);
        assert!(
            record.regions.is_empty(),
            "near misses must not carry regions: {:?}",
            record.regions
        );
        assert_eq!(record.deepest_mm(), None);
        assert!(matches!(
            record.signed_clearance(),
            SignedClearance::ExactSeparation(gap_mm) if gap_mm > 0.0
        ));
    }

    /// Penetration depth is claimed only for closed-manifold targets. A ring
    /// piercing an **open** plate (a 2-triangle quad — all four edges are
    /// boundaries) is still a Hit with regions, but each region's depth is `None`:
    /// the inside/outside test the depth relies on is a containment predicate only
    /// on a closed surface, so the empirically-reproduced 0.5–0.85 m artifact is
    /// not fabricated. The same ring vs a CLOSED plate of equal span reports a
    /// real depth (≈ half-thickness). Guards the open-surface failure mode that
    /// the production vessel (port rims, thin shells) actually is.
    #[test]
    fn open_target_hit_claims_no_depth_closed_target_does() {
        let ring = ring_piercing_plate();

        // OPEN plate: a single z = 0 quad, 2 triangles, 4 boundary edges.
        let open_plate = open_quad_plate();
        let report = hardware_violations_with_coil_meshes(
            &ring,
            &[HardwareTarget::new("plate", "Plate", open_plate)],
            5.0,
        );
        let record = &report[0].targets[0];
        assert!(
            record.contact.overlapping,
            "the ring pierces the plate → Hit"
        );
        assert!(!record.regions.is_empty(), "a hit carries regions");
        assert!(
            record.regions.iter().all(|r| r.deepest_mm.is_none()),
            "an open (non-watertight) target must not claim a numeric depth: {:?}",
            record.regions
        );
        assert_eq!(record.deepest_mm(), None);
        assert_eq!(
            record.signed_clearance(),
            SignedClearance::PenetrationDepthUnavailable
        );

        // CLOSED plate of the same span (10 mm box) reports a real depth.
        let closed_plate = cuboid([-1.0, -0.2, -0.005], [2.0, 0.4, 0.01]);
        let report = hardware_violations_with_coil_meshes(
            &ring,
            &[HardwareTarget::new("plate", "Plate", closed_plate)],
            5.0,
        );
        let record = &report[0].targets[0];
        assert!(
            record.regions.iter().all(|r| r.deepest_mm.is_some()),
            "a closed target reports a trustworthy depth"
        );
        let depth = record.deepest_mm().expect("closed target → depth");
        assert!(
            (depth - 5.0).abs() < 0.2,
            "closed plate pierce depth ≈ half-thickness (5 mm), got {depth} mm"
        );
    }

    /// The CAD vessel is non-watertight because of ports, but it is still a
    /// volume around the bracket-wall contact. A missing far face must not suppress
    /// the local wall penetration when the target is the vessel key.
    #[test]
    fn non_watertight_vessel_reports_bounded_lower_bound_depth() {
        let coil_meshes = vec![("json1:probe".to_string(), cube([0.997, 0.4, 0.4], 0.02))];
        let vessel_with_port = cuboid_with_minus_x_port([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        let report = hardware_violations_with_coil_meshes(
            &coil_meshes,
            &[HardwareTarget::new(
                HardwareGroup::Vessel.key(),
                "Vacuum vessel",
                vessel_with_port,
            )],
            5.0,
        );

        let record = &report[0].targets[0];
        assert!(record.contact.overlapping);
        assert!(
            !record.target_convex,
            "bounded non-watertight vessel depths are lower bounds"
        );
        let depth = record
            .deepest_mm()
            .expect("vessel wall penetration below the cap should be reported");
        assert!(
            (depth - 3.0).abs() < 0.05,
            "expected the same local 3 mm wall penetration, got {depth} mm"
        );
        assert!(
            record.depth_is_lower_bound(),
            "non-watertight vessel depth must be qualified as a lower bound"
        );
        assert!(matches!(
            record.signed_clearance(),
            SignedClearance::PenetrationDepthLowerBoundOnly(lower_bound_mm)
                if (lower_bound_mm - 3.0).abs() < 0.05
        ));
    }

    /// The vessel exception is capped: target-keying the synthetic open-sheet
    /// failure as `vessel` must still suppress the runaway rather than report the
    /// far vertex distance as a penetration depth.
    #[test]
    fn open_vessel_sheet_artifact_still_claims_no_depth() {
        let ring = ring_piercing_plate();
        let report = hardware_violations_with_coil_meshes(
            &ring,
            &[HardwareTarget::new(
                HardwareGroup::Vessel.key(),
                "Vacuum vessel",
                open_quad_plate(),
            )],
            5.0,
        );

        let record = &report[0].targets[0];
        assert!(
            record.contact.overlapping,
            "the ring pierces the open sheet"
        );
        assert!(!record.regions.is_empty(), "a hit still carries regions");
        assert!(
            record.regions.iter().all(|r| r.deepest_mm.is_none()),
            "open-sheet runaway must be suppressed even under the vessel key: {:?}",
            record.regions
        );
        assert_eq!(record.deepest_mm(), None);
    }

    /// The depth a hit reports is qualified by the target's convexity (`is_convex`,
    /// run at build on watertight targets): exact on a convex target, a conservative
    /// lower bound on a non-convex one. The SAME overlapping coil slab — identical
    /// contact, identical depth — against a convex cube vs a non-convex target (two
    /// disjoint cubes, each closed so the union is still watertight): both report a
    /// real depth, but only the non-convex target flags it a lower bound.
    #[test]
    fn hit_depth_is_exact_on_a_convex_target_and_a_lower_bound_on_a_nonconvex_one() {
        let coil_meshes = vec![("json1:probe".to_string(), cube([0.997, 0.4, 0.4], 0.02))];

        let convex_report = hardware_violations_with_coil_meshes(
            &coil_meshes,
            &[HardwareTarget::new(
                "cube",
                "Cube",
                cube([0.0, 0.0, 0.0], 1.0),
            )],
            5.0,
        );
        let convex = &convex_report[0].targets[0];
        assert!(convex.target_convex, "a single cube is convex");
        assert!(
            convex.deepest_mm().is_some(),
            "closed convex target → trustworthy depth"
        );
        assert!(
            !convex.depth_is_lower_bound(),
            "a convex target's depth is exact, not a lower bound"
        );

        // Same near cube + a second cube a clear gap away, in one mesh buffer. The
        // coil still overlaps only the near cube (identical contact), but the target
        // is non-convex as a whole, so the identical depth becomes a lower bound.
        let near = cube([0.0, 0.0, 0.0], 1.0);
        let far = cube([5.0, 0.0, 0.0], 1.0);
        let base = near.positions.len() as u32;
        let split = Mesh {
            positions: near
                .positions
                .iter()
                .chain(&far.positions)
                .copied()
                .collect(),
            indices: near
                .indices
                .iter()
                .copied()
                .chain(far.indices.iter().map(|&i| i + base))
                .collect(),
        };
        let nonconvex_report = hardware_violations_with_coil_meshes(
            &coil_meshes,
            &[HardwareTarget::new("split", "Split", split)],
            5.0,
        );
        let nonconvex = &nonconvex_report[0].targets[0];
        assert!(
            !nonconvex.target_convex,
            "two disjoint cubes are not convex as a whole"
        );
        assert!(
            nonconvex.deepest_mm().is_some(),
            "each cube is closed → target watertight → depth still reported"
        );
        assert!(
            nonconvex.depth_is_lower_bound(),
            "a non-convex target's depth is a conservative lower bound"
        );
    }

    /// A CONNECTED concave part — a cube with one corner dented inward — driven
    /// through the real report path. The other depth tests use only convex targets;
    /// this proves `region_depth_mm`'s pseudo-normal containment + nearest-surface
    /// walk still yields a trustworthy depth on a non-convex closed manifold, and
    /// that the engine flags it a lower bound. The coil pierces the **un-dented**
    /// `x = 0` face (the dent is at the far `[1,1,1]` corner), so the depth there is
    /// the same analytic 3 mm as the convex case — the point is the concave solid
    /// flowing through `oriented_target_trimesh → is_convex → region_depth_mm`.
    #[test]
    fn connected_concave_target_reports_a_real_depth_flagged_as_a_lower_bound() {
        let coil_meshes = vec![("json1:probe".to_string(), cube([-0.017, 0.4, 0.4], 0.02))];
        let mut dimpled = cube([0.0, 0.0, 0.0], 1.0);
        // Pull the [1,1,1] corner (vertex 6) inward → a reflex vertex, non-convex.
        dimpled.positions[6] = [0.8, 0.8, 0.8];

        let report = hardware_violations_with_coil_meshes(
            &coil_meshes,
            &[HardwareTarget::new("dimpled", "Dimpled cube", dimpled)],
            5.0,
        );
        let record = &report[0].targets[0];
        assert!(
            record.contact.overlapping,
            "the coil pierces the dimpled cube"
        );
        assert!(!record.target_convex, "a dented cube is not convex");
        let depth = record
            .deepest_mm()
            .expect("a closed (watertight) concave target still reports a depth");
        assert!(
            (depth - 3.0).abs() < 0.05,
            "depth at the un-dented face equals the convex 3 mm, got {depth} mm"
        );
        assert!(
            record.depth_is_lower_bound(),
            "a non-convex target's depth is flagged a lower bound"
        );
    }
}

/// Quantified coil↔coil penetration depth on [`PairContact`] — the coil-pair
/// analogue of `contact_region_probe`'s hardware depths, driven through the
/// prebuilt-envelope entry point (`coil_pair_contacts_with_coil_meshes`) so the
/// overlap is an exact analytic slab. The depth machinery is the same
/// `contact_regions` / `region_depth_mm` the hardware path already validates; these
/// pin that it is wired into the coil-pair path and that both sweep directions are
/// unioned. Every depth assertion here is *new* behavior: the old `PairContact`
/// carried no regions and no depth at all, so `deepest_mm() == Some(_)` cannot pass
/// against the prior code — compile-level newness is the proof it exercises the
/// added capability.
mod coil_pair_depth_probe {
    use hbt_clearance_core::interference::coil_pair_contacts_with_coil_meshes;
    use hbt_clearance_core::{Mesh, SignedClearance};

    use super::{cube, cuboid};

    /// An open two-triangle sheet spanning `corner → corner + du + dv`: no volume,
    /// boundary edges everywhere — deliberately NOT a closed manifold.
    fn open_sheet(corner: [f32; 3], du: [f32; 3], dv: [f32; 3]) -> Mesh {
        let p = |s: f32, t: f32| {
            [
                corner[0] + s * du[0] + t * dv[0],
                corner[1] + s * du[1] + t * dv[1],
                corner[2] + s * du[2] + t * dv[2],
            ]
        };
        Mesh {
            positions: vec![p(0.0, 0.0), p(1.0, 0.0), p(1.0, 1.0), p(0.0, 1.0)],
            indices: vec![0, 1, 2, 0, 2, 3],
        }
    }

    /// Two overlapping closed cubes through the coil-pair entry point: a 20 mm coil
    /// cube penetrating 3 mm through the unit cube's `x = 1` face. The overlapping
    /// pair reports a depth matching the analytic 3 mm slab, flagged a lower bound.
    #[test]
    fn overlapping_pair_reports_analytic_penetration_depth() {
        // Cube A = unit cube [0,1]^3; cube B = 20 mm cube x ∈ [0.997, 1.017], so the
        // slab x ∈ [0.997, 1.0] is the 3 mm overlap and B's deepest vertices sit
        // 3 mm inside A's x = 1 face.
        let coil_meshes = vec![
            ("json1:a".to_string(), cube([0.0, 0.0, 0.0], 1.0)),
            ("json2:b".to_string(), cube([0.997, 0.4, 0.4], 0.02)),
        ];

        let pairs = coil_pair_contacts_with_coil_meshes(&coil_meshes);

        assert_eq!(pairs.len(), 1, "C(2, 2) = one pair, got {}", pairs.len());
        let pair = &pairs[0];
        assert!(
            pair.contact.overlapping,
            "the 3 mm-overlap cubes must report an overlap"
        );
        let depth = pair
            .deepest_mm()
            .expect("an overlapping closed-cube pair must carry a depth");
        assert!(
            (depth - 3.0).abs() < 0.05,
            "expected ~3 mm coil↔coil penetration, got {depth} mm"
        );
        assert!(
            pair.depth_is_lower_bound(),
            "a present coil↔coil depth is always a lower bound (coil envelopes are never convex)"
        );
        assert!(
            matches!(
                pair.signed_clearance(),
                SignedClearance::PenetrationDepthLowerBoundOnly(signed_mm)
                    if (signed_mm - 3.0).abs() < 0.05
            ),
            "coil↔coil hits with a depth stay lower-bound-only, never ExactPenetration"
        );
        assert!(
            !pair.signed_clearance().meets_threshold(0.0),
            "a lower-bound hit must not satisfy a >= 0 mm gate"
        );
    }

    /// A near-miss pair (a 6 mm gap, within the witness margin but disjoint) carries
    /// no regions, no depth, and is not flagged a lower bound.
    #[test]
    fn near_miss_pair_carries_no_depth() {
        let coil_meshes = vec![
            ("json1:a".to_string(), cube([0.0, 0.0, 0.0], 1.0)),
            ("json2:b".to_string(), cube([1.006, 0.4, 0.4], 0.02)),
        ];

        let pairs = coil_pair_contacts_with_coil_meshes(&coil_meshes);

        let pair = &pairs[0];
        assert!(
            !pair.contact.overlapping,
            "a 6 mm-gap pair must not overlap"
        );
        assert!(matches!(
            pair.signed_clearance(),
            SignedClearance::ExactSeparation(gap_mm) if (gap_mm - 6.0).abs() < 0.05
        ));
        assert!(pair.signed_clearance().meets_threshold(0.0));
        assert!(pair.signed_clearance().meets_threshold(2.0));
        assert!(
            pair.regions.is_empty(),
            "a disjoint pair carries no regions: {:?}",
            pair.regions
        );
        assert_eq!(pair.deepest_mm(), None, "no overlap → no depth");
        assert!(
            !pair.depth_is_lower_bound(),
            "no depth → nothing to qualify as a lower bound"
        );
    }

    /// The reported depth is the max over BOTH sweep directions, so an asymmetric
    /// pair reports the DEEPER intrusion. A thin rod pierces 60 mm into a unit cube:
    /// the rod's deep vertices sit 60 mm inside the cube (direction rod→cube), while
    /// the cube's own vertices are all outside the thin rod (direction cube→rod ≈ 0).
    /// The rod is the SECOND coil, so a single-direction `contact_regions(a, b)`
    /// implementation would measure only cube→rod and report ~0 mm; the symmetric max
    /// reports 60 mm. This asserts the two-direction union — it fails against a
    /// single-direction implementation.
    #[test]
    fn asymmetric_pair_reports_the_deeper_direction() {
        // Cube a = unit cube [0,1]^3 (coil 0). Rod b = 20 mm-square section, 100 mm
        // long on x, x ∈ [0.94, 1.04] (coil 1): it straddles the x = 1 face, so its
        // innermost vertices at x = 0.94 sit 60 mm inside, nearest to that face.
        let coil_meshes = vec![
            ("json1:cube".to_string(), cube([0.0, 0.0, 0.0], 1.0)),
            (
                "json2:rod".to_string(),
                cuboid([0.94, 0.49, 0.49], [0.1, 0.02, 0.02]),
            ),
        ];

        let pairs = coil_pair_contacts_with_coil_meshes(&coil_meshes);

        let pair = &pairs[0];
        assert!(
            pair.contact.overlapping,
            "the rod pierces the cube → overlap"
        );
        let depth = pair
            .deepest_mm()
            .expect("an overlapping closed pair must carry a depth");
        assert!(
            (depth - 60.0).abs() < 0.5,
            "symmetric max must be the deep rod→cube 60 mm, not the shallow cube→rod ~0 mm \
             (a single-direction contact_regions(a, b) here would report ~0); got {depth} mm"
        );
    }

    /// The pair path derives each direction's depth policy from the target's
    /// MEASURED watertightness rather than assuming a closed manifold: two crossing
    /// open sheets (boundary edges everywhere, so the pseudo-normal "inside" is only
    /// a local winding sign and an assumed-closed walk runs away toward a far
    /// vertex's full surface distance) still report their hit, but claim no depth in
    /// either direction. Fails against a pair path that hard-codes
    /// `DepthPolicy::ClosedManifold`, which fabricates a depth here.
    #[test]
    fn open_envelope_hit_claims_no_depth() {
        // Sheet a spans the z = 0.5 plane over [0,1]²; sheet b spans the y = 0.5
        // plane over x ∈ [0.2, 0.8], z ∈ [0.2, 0.8] — they cross along a line.
        let coil_meshes = vec![
            (
                "json1:sheet_xy".to_string(),
                open_sheet([0.0, 0.0, 0.5], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
            ),
            (
                "json2:sheet_xz".to_string(),
                open_sheet([0.2, 0.5, 0.2], [0.6, 0.0, 0.0], [0.0, 0.0, 0.6]),
            ),
        ];

        let pairs = coil_pair_contacts_with_coil_meshes(&coil_meshes);

        let pair = &pairs[0];
        assert!(
            pair.contact.overlapping,
            "crossing sheets must still report their hit"
        );
        assert!(
            !pair.regions.is_empty(),
            "the hit still carries its contact regions"
        );
        assert_eq!(
            pair.deepest_mm(),
            None,
            "no direction may claim a depth against an open (non-watertight) envelope"
        );
        assert!(
            !pair.depth_is_lower_bound(),
            "no depth → nothing to qualify as a lower bound"
        );
        assert_eq!(
            pair.signed_clearance(),
            SignedClearance::PenetrationDepthUnavailable
        );
        assert!(
            !pair.signed_clearance().meets_threshold(0.0),
            "an overlap with no depth must not collapse to -0.0 and pass a >= 0 mm gate"
        );
    }

    /// A MIXED pair — closed cube + open sheet piercing its `x = 1` face — locks the
    /// per-direction policy pairing to the TARGET mesh: only the sheet→cube direction
    /// (closed target) may claim a depth, and it is the analytic 60 mm intrusion.
    /// Fails if `depth_policies[i]`/`[j]` are ever swapped onto the wrong direction:
    /// the swap suppresses the real 60 mm and instead walks the cube's vertices
    /// against the open sheet under an assumed-closed policy, fabricating a runaway
    /// figure — homogeneous-policy fixtures cannot see that swap.
    #[test]
    fn mixed_pair_claims_depth_only_against_the_closed_target() {
        // Cube = [0,1]^3 (closed). Sheet spans y = 0.5, x ∈ [0.94, 1.04],
        // z ∈ [0.4, 0.6]: its innermost edge at x = 0.94 sits 60 mm inside the
        // cube, nearest to the pierced x = 1 face.
        let coil_meshes = vec![
            ("json1:cube".to_string(), cube([0.0, 0.0, 0.0], 1.0)),
            (
                "json2:sheet".to_string(),
                open_sheet([0.94, 0.5, 0.4], [0.1, 0.0, 0.0], [0.0, 0.0, 0.2]),
            ),
        ];

        let pairs = coil_pair_contacts_with_coil_meshes(&coil_meshes);

        let pair = &pairs[0];
        assert!(
            pair.contact.overlapping,
            "the sheet pierces the cube face → overlap"
        );
        let depth = pair
            .deepest_mm()
            .expect("the closed-target direction must still claim its depth");
        assert!(
            (depth - 60.0).abs() < 0.5,
            "depth must be the sheet's 60 mm intrusion into the CLOSED cube — a \
             policy-index swap suppresses it or fabricates a runaway; got {depth} mm"
        );
    }
}

/// Fail-closed signed-clearance arithmetic used by reporters and pair_audit_batch.
/// These do not need geometry: they pin that inexact penetration cannot look like
/// a passing millimetre, including the old `unwrap_or(0.0)` false YES.
mod signed_clearance_probe {
    use std::cmp::Ordering;

    use hbt_clearance_core::SignedClearance;

    #[test]
    fn unresolved_penetration_never_meets_a_zero_or_two_mm_gate() {
        let unavailable = SignedClearance::PenetrationDepthUnavailable;
        assert_eq!(unavailable.exact_mm(), None);
        assert_eq!(unavailable.ranking_mm(), None);
        assert!(!unavailable.meets_threshold(0.0));
        assert!(!unavailable.meets_threshold(2.0));
        assert_eq!(unavailable.status_name(), "PENETRATION_DEPTH_UNAVAILABLE");
    }

    #[test]
    fn lower_bound_penetration_never_meets_a_clearance_gate() {
        let lower_bound = SignedClearance::PenetrationDepthLowerBoundOnly(3.0);
        assert_eq!(lower_bound.exact_mm(), None);
        assert_eq!(lower_bound.ranking_mm(), Some(-3.0));
        assert!(!lower_bound.meets_threshold(0.0));
        assert!(!lower_bound.meets_threshold(-2.0));
        assert_eq!(
            lower_bound.status_name(),
            "PENETRATION_DEPTH_LOWER_BOUND_ONLY"
        );
    }

    #[test]
    fn exact_separation_meets_gates_by_the_gap() {
        let gap = SignedClearance::ExactSeparation(6.0);
        assert_eq!(gap.exact_mm(), Some(6.0));
        assert_eq!(gap.ranking_mm(), Some(6.0));
        assert!(gap.meets_threshold(0.0));
        assert!(gap.meets_threshold(2.0));
        assert!(!gap.meets_threshold(6.1));
        assert_eq!(gap.status_name(), "EXACT_SEPARATION");
    }

    #[test]
    fn min_fail_closed_poisons_exact_separation_with_inexact_hits() {
        let clear = SignedClearance::ExactSeparation(5.0);
        assert_eq!(
            clear.min_fail_closed(SignedClearance::PenetrationDepthUnavailable),
            SignedClearance::PenetrationDepthUnavailable
        );
        assert_eq!(
            clear.min_fail_closed(SignedClearance::PenetrationDepthLowerBoundOnly(1.0)),
            SignedClearance::PenetrationDepthLowerBoundOnly(1.0)
        );
        assert!(
            !clear
                .min_fail_closed(SignedClearance::PenetrationDepthUnavailable)
                .meets_threshold(0.0),
            "ExactSeparation(5) mixed with an unknown hit must not pass >= 0"
        );
    }

    #[test]
    fn min_fail_closed_keeps_the_worse_exact_value() {
        assert_eq!(
            SignedClearance::ExactSeparation(5.0)
                .min_fail_closed(SignedClearance::ExactSeparation(1.5)),
            SignedClearance::ExactSeparation(1.5)
        );
        assert_eq!(
            SignedClearance::ExactSeparation(5.0)
                .min_fail_closed(SignedClearance::ExactPenetration(-2.0)),
            SignedClearance::ExactPenetration(-2.0)
        );
        assert_eq!(
            SignedClearance::PenetrationDepthLowerBoundOnly(1.0)
                .min_fail_closed(SignedClearance::PenetrationDepthLowerBoundOnly(4.0)),
            SignedClearance::PenetrationDepthLowerBoundOnly(4.0)
        );
        assert_eq!(
            SignedClearance::PenetrationDepthLowerBoundOnly(1.0)
                .min_fail_closed(SignedClearance::ExactPenetration(-50.0)),
            SignedClearance::PenetrationDepthLowerBoundOnly(50.0),
            "a 50 mm exact hole must not be dropped for a 1 mm lower bound"
        );
    }

    #[test]
    fn safer_cmp_ranks_unknown_hits_below_exact_separations() {
        let clear = SignedClearance::ExactSeparation(0.1);
        let unknown = SignedClearance::PenetrationDepthUnavailable;
        assert_eq!(clear.safer_cmp(unknown), Ordering::Greater);
        assert_eq!(
            SignedClearance::PenetrationDepthLowerBoundOnly(0.1).safer_cmp(unknown),
            Ordering::Greater
        );
        assert_eq!(
            SignedClearance::ExactSeparation(6.0).safer_cmp(SignedClearance::ExactSeparation(2.0)),
            Ordering::Greater
        );
        assert_eq!(
            SignedClearance::ExactPenetration(-50.0)
                .safer_cmp(SignedClearance::PenetrationDepthLowerBoundOnly(0.1)),
            Ordering::Less,
            "a 50 mm exact hole must rank less safe than a 0.1 mm lower bound"
        );
    }
}

/// `MachineShapes::machine_report` is the combined entry point the viewer uses:
/// one shared coil-trimesh build, vessel/shell contacts feeding both the
/// interference report and the hardware violations. These fixtures pin that it
/// produces *exactly* what the standalone engines produce, plus its loud
/// missing-structure errors and the beyond-margin exact-gap contract.
mod machine_report_probe {
    use hbt_clearance_core::{
        hardware_violations_with_threshold, interference, CoilSet, HardwareTarget, MachineShapes,
        MachineShapesError, Params,
    };

    use super::cube;

    /// Two short coils along x: one crossing the vessel cube's face (hit), one
    /// near the shells cube (near/clear depends on threshold).
    fn fixture_coils() -> CoilSet {
        CoilSet::from_coils(vec![
            super::Coil::new(
                "json1:binder".to_string(),
                vec![[0.9, 0.5, 0.5], [1.0, 0.5, 0.5], [1.1, 0.5, 0.5]],
            ),
            super::Coil::new(
                "json1:near".to_string(),
                vec![[2.9, 0.5, 0.5], [3.0, 0.5, 0.5], [3.1, 0.5, 0.5]],
            ),
        ])
    }

    /// Vessel cube the first coil crosses, shells cube ~0.55 m from the second
    /// coil, and a sensors cube far beyond every threshold (always clear).
    fn fixture_targets() -> Vec<HardwareTarget> {
        vec![
            HardwareTarget::new("vessel", "Vacuum vessel", cube([0.0, 0.0, 0.0], 1.0)),
            HardwareTarget::new("shells", "Conducting shells", cube([3.65, 0.0, 0.0], 1.0)),
            HardwareTarget::new("sensors", "Sensor arrays", cube([8.0, 0.0, 0.0], 1.0)),
        ]
    }

    #[test]
    fn machine_report_matches_standalone_engines() {
        let coils = fixture_coils();
        let params = Params::default();
        let targets = fixture_targets();
        let threshold_mm = 600.0;

        let shapes = MachineShapes::build(&targets).expect("fixture targets build");
        let combined = shapes.machine_report(&coils, &params, threshold_mm);

        let standalone_interference =
            interference(&coils, &params, &targets[0].mesh, &targets[1].mesh);
        assert_eq!(
            combined.interference, standalone_interference,
            "combined interference must equal the standalone engine's report"
        );

        let standalone_hardware =
            hardware_violations_with_threshold(&coils, &params, &targets, threshold_mm);
        assert_eq!(
            combined.hardware, standalone_hardware,
            "combined hardware violations must equal the standalone engine's"
        );

        // The fixture exercises all three severities so the equality above is
        // meaningful: a vessel hit, a shells near miss, and a clear sensors
        // target that must appear in neither engine's violation targets.
        assert!(combined.hardware[0]
            .targets
            .iter()
            .any(|t| t.target_key == "vessel" && t.contact.overlapping));
        assert!(combined.hardware[1]
            .targets
            .iter()
            .any(|t| t.target_key == "shells" && !t.contact.overlapping));
        assert!(combined
            .hardware
            .iter()
            .all(|v| v.targets.iter().all(|t| t.target_key != "sensors")));
    }

    #[test]
    fn machine_shapes_require_vessel_and_shells_targets() {
        let only_sensors = vec![HardwareTarget::new(
            "sensors",
            "Sensor arrays",
            cube([0.0, 0.0, 0.0], 1.0),
        )];
        assert!(matches!(
            MachineShapes::build(&only_sensors),
            Err(MachineShapesError::MissingTarget { key: "vessel" })
        ));

        let no_shells = vec![HardwareTarget::new(
            "vessel",
            "Vacuum vessel",
            cube([0.0, 0.0, 0.0], 1.0),
        )];
        assert!(matches!(
            MachineShapes::build(&no_shells),
            Err(MachineShapesError::MissingTarget { key: "shells" })
        ));
    }

    /// A structure farther away than the 10 m witness margin still reports its
    /// exact gap (with no witness) — the documented contract the merged
    /// single-query path must preserve through its distance fallback.
    #[test]
    fn interference_reports_exact_gap_beyond_witness_margin() {
        let coils = CoilSet::from_coils(vec![super::Coil {
            id: "json1:lonely".to_string(),
            points: vec![[0.9, 0.5, 0.5], [1.0, 0.5, 0.5], [1.1, 0.5, 0.5]],
            frames: None,
            section: None,
        }]);
        // Vessel ~14 m out on +x (beyond the margin); shell adjacent (within).
        let vessel = cube([15.0, 0.0, 0.0], 1.0);
        let shell = cube([2.0, 0.0, 0.0], 1.0);

        let report = interference(&coils, &Params::default(), &vessel, &shell);

        let far = &report.coil_vessel[0].contact;
        assert!(!far.overlapping, "14 m-away vessel cannot overlap");
        assert!(
            far.witness.is_none(),
            "beyond the witness margin there is no closest-point pair to report"
        );
        assert!(
            (13_000.0..15_000.0).contains(&far.gap_mm),
            "beyond-margin gap must stay exact, got {} mm",
            far.gap_mm
        );
        assert_eq!(report.vessel_min_mm, far.gap_mm);

        let close = &report.coil_shell[0].contact;
        assert!(
            close.witness.is_some() && close.gap_mm < 1_500.0,
            "the in-margin shell keeps its witness and exact gap"
        );
    }
}

// ---------------------------------------------------------------------------
// GLB integration sanity (uses the `gltf` dev-dependency).
// ---------------------------------------------------------------------------

const GLB_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../hbt_assembly.glb");
const BANANAS_GLB_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../app/assets/bananas_from_step.glb"
);
const GENERATED_GLB_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../app/assets/bananas_generated.glb"
);
const LIMITER_AXISYM_GLB_PATH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/assets/limiters_axisym.glb");
const FRAME_CONTRACT_JSON: &str = include_str!("../../app/assets/frame_contract.json");
const COILS_JSON: &str = include_str!("golden/coils.json");
const BOOZER_ARTIFACT_JSON: &str = include_str!("fixtures/boozer_render_artifact.json");

/// Combine a `gltf` node's world transform with the primitive vertex/index data
/// into a [`Mesh`], appending into `out`. World transform is the product of the
/// node's local matrix along the scene graph; this asset uses identity nodes, but
/// we apply it for correctness against any future re-export.
fn append_node_meshes(
    node: &gltf::Node,
    parent: glam::Mat4,
    buffers: &[gltf::buffer::Data],
    out: &mut Mesh,
) {
    let local = glam::Mat4::from_cols_array_2d(&node.transform().matrix());
    let world = parent * local;
    if let Some(mesh) = node.mesh() {
        for prim in mesh.primitives() {
            let reader = prim.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
            let positions: Vec<[f32; 3]> = reader
                .read_positions()
                .expect("primitive has POSITION")
                .map(|p| {
                    let w = world.transform_point3(glam::Vec3::from(p));
                    w.to_array()
                })
                .collect();
            let base = out.positions.len() as u32;
            let indices: Vec<u32> = reader
                .read_indices()
                .expect("primitive has indices")
                .into_u32()
                .map(|i| i + base)
                .collect();
            out.positions.extend(positions);
            out.indices.extend(indices);
        }
    }
    for child in node.children() {
        append_node_meshes(&child, world, buffers, out);
    }
}

/// Merge *every* mesh in the document into one surface (world frame) — a test-only
/// "everything" target. This is a superset of the app's real static-hardware
/// surface: the assembly GLB's 27 nodes include the context-only `umbilic`, which
/// the app excludes from the contact set (`is_static_hardware` is false for it).
/// The merge is still valid here because this test only asserts vessel binding.
fn extract_all_meshes(document: &gltf::Document, buffers: &[gltf::buffer::Data]) -> Mesh {
    let mut out = Mesh {
        positions: Vec::new(),
        indices: Vec::new(),
    };
    let scene = document.default_scene().expect("default scene");
    for node in scene.nodes() {
        append_node_meshes(&node, glam::Mat4::IDENTITY, buffers, &mut out);
    }
    assert!(!out.positions.is_empty(), "no hardware vertices extracted");
    out
}

/// Extract and merge the named meshes into a single [`Mesh`] (world frame).
fn extract_meshes(
    document: &gltf::Document,
    buffers: &[gltf::buffer::Data],
    names: &[&str],
) -> Mesh {
    let mut out = Mesh {
        positions: Vec::new(),
        indices: Vec::new(),
    };
    let scene = document.default_scene().expect("default scene");
    for node in scene.nodes() {
        collect_named(&node, glam::Mat4::IDENTITY, buffers, names, &mut out);
    }
    assert!(
        !out.positions.is_empty(),
        "no vertices extracted for {names:?}"
    );
    out
}

/// Walk the graph, appending only meshes whose owning node name is in `names`.
fn collect_named(
    node: &gltf::Node,
    parent: glam::Mat4,
    buffers: &[gltf::buffer::Data],
    names: &[&str],
    out: &mut Mesh,
) {
    let local = glam::Mat4::from_cols_array_2d(&node.transform().matrix());
    let world = parent * local;
    let wanted = node.name().is_some_and(|n| names.contains(&n));
    if wanted {
        // Append this node's own mesh + descendants under the matched node.
        append_node_meshes(node, parent, buffers, out);
        return;
    }
    for child in node.children() {
        collect_named(&child, world, buffers, names, out);
    }
}

/// Cylindrical-radius extent (about the Z axis, the machine's toroidal axis) of a
/// mesh's vertices, in metres — used to sanity-check the vessel is a real torus.
fn cyl_radius_extent(m: &Mesh) -> (f32, f32) {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for &[x, y, _z] in &m.positions {
        let r = (x * x + y * y).sqrt();
        lo = lo.min(r);
        hi = hi.max(r);
    }
    (lo, hi)
}

fn bbox_extent(points: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    for point in points {
        for axis in 0..3 {
            lo[axis] = lo[axis].min(point[axis]);
            hi[axis] = hi[axis].max(point[axis]);
        }
    }
    (lo, hi)
}

fn assert_bbox_in_metre_machine_band(label: &str, points: &[[f32; 3]]) {
    assert!(!points.is_empty(), "{label} has no points");
    let (lo, hi) = bbox_extent(points);
    for axis in 0..3 {
        assert!(
            lo[axis].is_finite() && hi[axis].is_finite(),
            "{label} bbox axis {axis} is not finite: {lo:?}..{hi:?}"
        );
        assert!(
            (-2.0..=2.0).contains(&lo[axis]) && (-2.0..=2.0).contains(&hi[axis]),
            "{label} bbox axis {axis} outside HBT metre frame: {lo:?}..{hi:?}"
        );
    }
    let max_abs_component = points
        .iter()
        .flat_map(|point| point.iter().copied())
        .map(f32::abs)
        .fold(0.0, f32::max);
    assert!(
        (0.05..=2.0).contains(&max_abs_component),
        "{label} max coordinate {max_abs_component} m should be HBT metre-scale"
    );
}

#[test]
fn limiter_asset_is_owned_by_the_standalone_repository() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("crate manifest directory must exist");
    let asset = std::path::Path::new(LIMITER_AXISYM_GLB_PATH)
        .canonicalize()
        .expect("limiter asset must exist");
    assert!(
        asset.starts_with(&manifest),
        "limiter reporter must not depend on a parent-repository asset: {}",
        asset.display()
    );

    let (document, buffers, _images) =
        gltf::import(&asset).expect("the committed limiter asset must load in a standalone clone");
    let limiter = extract_meshes(&document, &buffers, &["limiters_axisym"]);
    assert!(
        !limiter.indices.is_empty(),
        "limiters_axisym must contain indexed surface geometry"
    );
}

#[test]
fn banana_step_overlay_asset_has_registered_nodes() {
    let (document, _buffers, _images) =
        gltf::import(BANANAS_GLB_PATH).expect("import bananas_from_step.glb");
    // build123d/trimesh-exported (Fusion-free, tools/build_bananas_from_step.py): a
    // 'world' root frame plus the 10 banana_coil_* the viewer maps to Group::CadCoil
    // — same structure as the sibling bananas_generated.glb, so filter + sort.
    let mut names: Vec<_> = document
        .nodes()
        .filter_map(|node| node.name().map(str::to_string))
        .filter(|n| n.starts_with("banana_coil_"))
        .collect();
    names.sort();
    let mut expected: Vec<_> = (1..=10).map(|i| format!("banana_coil_{i}")).collect();
    expected.sort();
    assert_eq!(
        names, expected,
        "CAD banana GLB must expose the 10 banana_coil_* nodes"
    );

    let triangle_count: usize = document
        .meshes()
        .flat_map(|mesh| mesh.primitives())
        .map(|primitive| {
            primitive
                .indices()
                .expect("banana primitive has indices")
                .count()
                / 3
        })
        .sum();
    assert_eq!(
        triangle_count, 35_600,
        "build123d as-drawn banana tessellation density changed (--tol-mm/--ang-rad knob)"
    );

    let contract: serde_json::Value =
        serde_json::from_str(FRAME_CONTRACT_JSON).expect("frame_contract.json parses");
    assert_eq!(contract["schema_version"], 1);
    assert_eq!(
        contract["generated_glb"]["node_count"], 10,
        "contract must describe the same 10 GLB nodes"
    );
    assert_eq!(
        contract["generated_glb"]["mesh_triangles_total"], 35_600,
        "contract triangle count must match the GLB validation target"
    );
    assert_eq!(
        contract["converter"]["centerline_extraction_from_step"], false,
        "STEP converter must not derive centerlines"
    );
}

#[test]
fn generated_coil_overlay_asset_has_registered_nodes() {
    let (document, _buffers, _images) =
        gltf::import(GENERATED_GLB_PATH).expect("import bananas_generated.glb");
    // The trimesh exporter adds a 'world' root frame; the coil nodes are the
    // generated_coil_* children the viewer maps to Group::GeneratedCoil.
    let mut names: Vec<_> = document
        .nodes()
        .filter_map(|node| node.name().map(str::to_string))
        .filter(|n| n.starts_with("generated_coil_"))
        .collect();
    names.sort();
    let mut expected: Vec<_> = (1..=10).map(|i| format!("generated_coil_{i}")).collect();
    expected.sort();
    assert_eq!(
        names, expected,
        "generated coil GLB must expose the 10 generated_coil_* nodes"
    );

    let triangle_count: usize = document
        .meshes()
        .flat_map(|mesh| mesh.primitives())
        .map(|primitive| {
            primitive
                .indices()
                .expect("generated primitive has indices")
                .count()
                / 3
        })
        .sum();
    assert_eq!(
        triangle_count, 51_200,
        "generated display-mesh density changed (--corner-pts knob)"
    );
}

/// Coverage regression guard — the persistent half of the structural fix for the
/// Fusion dropped-solid bug class (the as-shipped `sensors_TA` carried only 10 of its
/// 40 solids, silently missing every sensor mounting tab). For each assembly node with
/// a pinned source geometry, the *displayed* GLB AABB span must equal that source's
/// span in metres within tolerance. A dropped perimeter solid (the `sensors_TA` case
/// was 1.06 % short on X/Y), a wrong umbilic STL, or any mm→m unit error trips this.
/// Internal-only dropped solids that do not move the envelope are caught at *build*
/// time instead, where `tools/build_hbt_assembly.py` asserts the imported STEP solid
/// count equals the expected count — defense in depth.
#[test]
fn assembly_nodes_cover_full_step_extent() {
    // node -> source span (metres). SSOT: tools/build_hbt_assembly.py STEP_PARTS table
    // plus UMBILIC_SWEEP_SPAN_MM. Keep in lockstep with those constants.
    const EXPECTED_SPAN_M: &[(&str, [f32; 3])] = &[
        ("vessel_large_ports", [2.4500, 2.2341, 0.6350]),
        ("vessel_small_ports", [2.4500, 2.5297, 0.5899]),
        ("shells", [2.1694, 2.1688, 0.3295]),
        ("sensors_PA", [1.6501, 1.4400, 0.3206]),
        ("sensors_TA", [1.5019, 1.4881, 0.0572]),
        ("mounts_HFS_sol", [1.6080, 1.5960, 0.3446]),
        ("mounts_LFS_sol", [2.1089, 2.0143, 0.3691]),
        ("remc_end_flange", [2.3551, 2.4287, 0.4826]),
        ("remc_mid_chamber", [1.6961, 1.6170, 0.3912]),
        ("remc_shaft_collars", [1.7085, 1.7032, 0.3622]),
        ("sample_HFS_angled", [0.0635, 0.0762, 0.0294]),
        ("sample_HFS_flat", [0.0699, 0.0368, 0.0064]),
        ("sample_LFS_angled", [0.0635, 0.0940, 0.0294]),
        ("limiter_sections", [2.0054, 1.4921, 0.6096]),
        ("quartz_spools_generic", [2.3936, 2.4795, 0.5334]),
        ("quartz_spools_thick", [2.3936, 0.2741, 0.5334]),
        ("umbilic", [1.8783235, 1.8605296, 0.3256928]),
    ];
    let (document, buffers, _images) = gltf::import(GLB_PATH).expect("import hbt_assembly.glb");
    for (node, expected) in EXPECTED_SPAN_M {
        let mesh = extract_meshes(&document, &buffers, &[node]);
        let (lo, hi) = bbox_extent(&mesh.positions);
        for axis in 0..3 {
            let span = hi[axis] - lo[axis];
            // 0.5 % relative (well under the 1.06 % sensors_TA dropped-tab signature) or
            // 2 mm absolute — loose enough to survive a tessellation-tolerance change
            // (current match is <= 0.06 %), tight enough to catch a dropped solid.
            let tol = (expected[axis] * 0.005).max(0.002);
            assert!(
                (span - expected[axis]).abs() <= tol,
                "{node} axis {axis} GLB span {span:.4} m != source span {:.4} m (tol {tol:.4}) \
                 — the source geometry may have been under-covered",
                expected[axis]
            );
        }
    }
}

#[test]
fn shared_static_hardware_targets_cover_assembly_glb() {
    let (document, buffers, _images) = gltf::import(GLB_PATH).expect("import hbt_assembly.glb");
    let mesh_nodes: Vec<_> = document
        .nodes()
        .filter(|node| node.mesh().is_some())
        .map(|node| node.name().unwrap_or("<unnamed>").to_string())
        .collect();

    for name in &mesh_nodes {
        assert!(
            HardwareGroup::from_node_name(name).is_some(),
            "assembly mesh node must be present in shared hardware inventory: {name}"
        );
    }

    for group in HardwareGroup::STATIC_HARDWARE {
        let mesh = extract_meshes(&document, &buffers, group.exact_node_names());
        assert!(
            !mesh.indices.is_empty(),
            "{} target should extract real GLB triangles",
            group.key()
        );
        // Counts for the in-repo build123d/OpenCASCADE assembly (tools/build_hbt_assembly.py),
        // which replaced the opaque Fusion export. FramePieces is unchanged (9_868, 12_000) —
        // it is carried over byte-for-byte (no STEP source). The span-level coverage guard
        // `assembly_nodes_cover_full_step_extent` is the meaningful invariant; these exact
        // counts are a tessellation-density tripwire (re-pin if --tol-mm/--ang-rad changes).
        let (expected_vertices, expected_triangles) = match group {
            HardwareGroup::Vessel => (27_346, 54_992),
            HardwareGroup::Shells => (6_110, 12_940),
            HardwareGroup::Sensors => (3_192, 6_048),
            HardwareGroup::Solenoid => (18_400, 36_832),
            HardwareGroup::Remc => (68_884, 143_432),
            HardwareGroup::FramePieces => (9_868, 12_000),
            HardwareGroup::Sample => (26_509, 27_830),
            HardwareGroup::LimiterSections => (2_584, 5_192),
            HardwareGroup::QuartzSpoolsGeneric => (3_200, 6_400),
            HardwareGroup::QuartzSpoolsThick => (1_200, 2_400),
            HardwareGroup::Banana
            | HardwareGroup::Umbilic
            | HardwareGroup::CadCoil
            | HardwareGroup::GeneratedCoil => unreachable!(),
        };
        assert_eq!(
            mesh.positions.len(),
            expected_vertices,
            "{} vertex count drifted",
            group.key()
        );
        assert_eq!(
            mesh.indices.len() / 3,
            expected_triangles,
            "{} triangle count drifted",
            group.key()
        );
    }
}

#[test]
fn viewer_artifact_generated_solids_and_hardware_share_identity_metre_frame() {
    let artifact =
        parse_boozer_render_artifact(BOOZER_ARTIFACT_JSON).expect("viewer artifact parses");
    assert_eq!(artifact.units, "m");
    assert_eq!(artifact.coordinate_frame, "simsopt_xyz_m");

    let coil_points: Vec<[f32; 3]> = artifact
        .coils
        .iter()
        .flat_map(|coil| {
            coil.points
                .iter()
                .map(|point| [point[0] as f32, point[1] as f32, point[2] as f32])
        })
        .collect();
    assert_bbox_in_metre_machine_band("viewer-artifact coils", &coil_points);

    let generated = artifact
        .generated_meshes
        .first()
        .expect("fixture carries a generated solid mesh");
    assert_bbox_in_metre_machine_band("viewer-artifact generated solid", &generated.positions);

    let (document, buffers, _images) = gltf::import(GLB_PATH).expect("import hbt_assembly.glb");
    let vessel = extract_meshes(
        &document,
        &buffers,
        HardwareGroup::Vessel.exact_node_names(),
    );
    assert_bbox_in_metre_machine_band("static vessel hardware", &vessel.positions);

    let hardware: Vec<HardwareTarget> = HardwareGroup::STATIC_HARDWARE
        .iter()
        .map(|group| {
            let mesh = extract_meshes(&document, &buffers, group.exact_node_names());
            assert_bbox_in_metre_machine_band(group.key(), &mesh.positions);
            HardwareTarget::new(group.key(), group.label(), mesh)
        })
        .collect();
    let violations = hardware_violations(&artifact.to_coil_set(), &artifact.to_params(), &hardware);
    assert_eq!(
        violations.len(),
        artifact.coils.len(),
        "identity-pose hardware query should produce one verdict per artifact coil"
    );
    for violation in &violations {
        for target in &violation.targets {
            assert!(
                target.contact.gap_mm.is_finite(),
                "{}↔{} gap should be finite in shared metre frame",
                violation.coil,
                target.target_key
            );
        }
    }

    let generated_tm =
        trimesh_from_mesh(&generated.to_geom_mesh()).expect("generated solid fixture trimesh");
    let vessel_tm = trimesh_from_mesh(&vessel).expect("vessel trimesh");
    let identity = parry3d::math::Pose::IDENTITY;
    let generated_to_vessel_m =
        parry3d::query::distance(&identity, &generated_tm, &identity, &vessel_tm)
            .expect("generated solid vs vessel identity query is supported");
    assert!(
        generated_to_vessel_m.is_finite() && (0.0..=3.0).contains(&generated_to_vessel_m),
        "generated solid/vessel identity distance {generated_to_vessel_m} m outside machine scale"
    );
}

#[test]
fn viewer_artifact_report_path_excludes_render_only_hardware() {
    let artifact =
        parse_boozer_render_artifact(BOOZER_ARTIFACT_JSON).expect("viewer artifact parses");
    let (document, buffers, _images) = gltf::import(GLB_PATH).expect("import hbt_assembly.glb");
    let hardware: Vec<HardwareTarget> = HardwareGroup::STATIC_HARDWARE
        .iter()
        .map(|group| {
            HardwareTarget::new(
                group.key(),
                group.label(),
                extract_meshes(&document, &buffers, group.exact_node_names()),
            )
        })
        .collect();

    let report_keys: Vec<&str> = hardware.iter().map(|target| target.key.as_str()).collect();
    assert_eq!(
        report_keys,
        [
            "vessel",
            "shells",
            "sensors",
            "solenoid",
            "remc",
            "frame",
            "sample",
            "limiter",
            "quartz-spools-generic",
            "quartz-spools-thick"
        ],
        "report-style hardware groups must be exactly the static contact inventory"
    );
    assert!(
        !report_keys.contains(&"banana-frame"),
        "banana-frame is render-only context and must not appear in reporter hardware_groups"
    );

    let contacts = hardware_violations(&artifact.to_coil_set(), &artifact.to_params(), &hardware);
    for contact in &contacts {
        assert!(
            contact
                .targets
                .iter()
                .all(|target| target.target_key != "banana-frame"),
            "{} must not report banana-frame contact targets",
            contact.coil
        );
    }
}

#[test]
fn banana_step_overlay_deviation_preserves_coil_assignment() {
    let (document, buffers, _images) =
        gltf::import(BANANAS_GLB_PATH).expect("import bananas_from_step.glb");
    let cad: Vec<_> = (1..=10)
        .map(|i| {
            let name = format!("banana_coil_{i}");
            let mesh = extract_meshes(&document, &buffers, &[name.as_str()]);
            (name, mesh)
        })
        .collect();
    let coils: CoilSet = serde_json::from_str(COILS_JSON).expect("golden coils.json");

    let report =
        hbt_clearance_core::cad_surface_deviation(&coils, &cad).expect("assigned CAD deviation");
    eprintln!(
        "CAD deviation: mean_mm={:.2}, max_mm={:.2}, max_coil={}",
        report.mean_mm, report.max_mm, report.max_coil
    );

    assert!(
        report.mean_mm > 85.0 && report.mean_mm < 100.0,
        "CAD centerline-to-surface mean {:.2} mm outside expected assigned-coil band",
        report.mean_mm
    );
    assert!(
        report.max_mm > 220.0 && report.max_mm < 240.0,
        "CAD centerline-to-surface max {:.2} mm outside expected assigned-coil band",
        report.max_mm
    );
    assert_eq!(report.per_coil.len(), 10);
}

#[test]
fn cad_deviation_fails_closed_on_missing_assigned_surface() {
    let coils = CoilSet::from_coils(vec![Coil {
        id: "2".to_string(),
        points: vec![[0.5, 0.5, 0.5]],
        frames: None,
        section: None,
    }]);
    let cad = vec![("banana_coil_1".to_string(), cube([0.0, 0.0, 0.0], 1.0))];

    let err =
        hbt_clearance_core::cad_surface_deviation(&coils, &cad).expect_err("missing CAD surface");
    assert_eq!(
        err,
        CadDeviationError::MissingCadSurface {
            coil: "2".to_string()
        }
    );
}

#[test]
fn cad_deviation_accepts_boozer_sidecar_banana_ids() {
    let coils = CoilSet::from_coils(vec![Coil {
        id: "banana_001".to_string(),
        points: vec![[0.5, 0.5, 0.0]],
        frames: None,
        section: None,
    }]);
    let cad = vec![("banana_coil_1".to_string(), cube([0.0, 0.0, 0.0], 1.0))];

    let report =
        hbt_clearance_core::cad_surface_deviation(&coils, &cad).expect("sidecar coil id matches");

    assert_eq!(report.max_coil, "banana_001");
    assert_eq!(report.per_coil.len(), 1);
    assert_eq!(report.per_coil[0].coil, "banana_001");
    assert_eq!(report.per_coil[0].mean_mm, 0.0);
}

#[test]
fn cad_deviation_accepts_prefixed_viewer_banana_ids() {
    let coils = CoilSet::from_coils(vec![Coil {
        id: "json1:banana_001".to_string(),
        points: vec![[0.5, 0.5, 0.0]],
        frames: None,
        section: None,
    }]);
    let cad = vec![("banana_coil_1".to_string(), cube([0.0, 0.0, 0.0], 1.0))];

    let report =
        hbt_clearance_core::cad_surface_deviation(&coils, &cad).expect("prefixed coil id matches");

    assert_eq!(report.max_coil, "json1:banana_001");
    assert_eq!(report.per_coil.len(), 1);
    assert_eq!(report.per_coil[0].coil, "json1:banana_001");
    assert_eq!(report.per_coil[0].mean_mm, 0.0);
}

#[test]
fn interference_on_designed_set_is_clear_and_physical() {
    let (document, buffers, _images) = gltf::import(GLB_PATH).expect("import hbt_assembly.glb");

    // Vessel = the two vessel-port shells combined; shell = the conducting shell.
    let vessel = extract_meshes(
        &document,
        &buffers,
        &["vessel_large_ports", "vessel_small_ports"],
    );
    let shell = extract_meshes(&document, &buffers, &["shells"]);

    // Sanity-check the vessel is a physical torus about R0≈0.976, a≈0.222:
    // cylindrical radius about Z must lie in a generous physical band.
    let (v_lo, v_hi) = cyl_radius_extent(&vessel);
    eprintln!("vessel cyl-radius extent: [{v_lo:.3}, {v_hi:.3}] m");
    assert!(
        v_lo > 0.5 && v_lo < 0.9,
        "vessel inner cyl-radius {v_lo:.3} m not physical (expect ~0.65–0.85)"
    );
    assert!(
        v_hi > 1.0 && v_hi < 1.4,
        "vessel outer cyl-radius {v_hi:.3} m not physical (expect ~1.1–1.3)"
    );

    let coils: CoilSet = serde_json::from_str(COILS_JSON).expect("golden coils.json");
    assert_eq!(coils.len(), 10, "golden set has 10 coils");
    let params = Params::default();

    let report = interference(&coils, &params, &vessel, &shell);

    eprintln!(
        "interference: cc_min_mm={:.2} (pair {:?}), vessel_min_mm={:.2}, shell_min_mm={:.2}",
        report.cc_min_mm, report.cc_min_pair, report.vessel_min_mm, report.shell_min_mm
    );

    // coil↔coil: the designed coils are spaced apart, so no pair interpenetrates.
    let cc_overlaps: Vec<_> = report
        .coil_coil
        .iter()
        .filter(|p| p.contact.overlapping)
        .map(|p| (p.a.as_str(), p.b.as_str()))
        .collect();
    assert!(
        cc_overlaps.is_empty(),
        "coil↔coil overlaps: {cc_overlaps:?}"
    );

    // Every coil↔coil pair is disjoint, so each gap is finite-positive with a
    // witness (the headline capability: real surface points, not centerlines).
    for p in &report.coil_coil {
        assert!(
            p.contact.gap_mm.is_finite() && p.contact.gap_mm > 0.0,
            "coil↔coil {}↔{} gap {} mm not finite-positive",
            p.a,
            p.b,
            p.contact.gap_mm
        );
        assert!(
            p.contact.witness.is_some(),
            "coil↔coil {}↔{} disjoint pair must have a witness",
            p.a,
            p.b
        );
    }

    // coil↔coil: the as-built surface min must be positive, physically plausible,
    // and tighter than the centerline 49 mm worst case. The wider Type KK outer
    // channel nearly closes the tightest golden-set gap but still stays disjoint.
    assert!(
        report.cc_min_mm > 0.0 && report.cc_min_mm < 49.0,
        "cc_min_mm {} mm should be in (0, 49) — surfaces tighter than centerline",
        report.cc_min_mm
    );
    assert!(
        (0.5..=35.0).contains(&report.cc_min_mm),
        "cc_min_mm {} mm outside the expected Type KK ~0.5–35 mm band",
        report.cc_min_mm
    );
    assert_ne!(
        report.cc_min_pair,
        [String::new(), String::new()],
        "cc_min_pair must name two coils"
    );

    // coil↔shell: the conducting shell sits inboard of the coils, so there is a
    // real positive, finite gap (this Type KK default reports a few mm) and a
    // witness for it.
    assert!(
        report.shell_min_mm.is_finite() && report.shell_min_mm > 0.0,
        "shell_min_mm {} mm must be finite-positive",
        report.shell_min_mm
    );
    for c in &report.coil_shell {
        assert!(!c.contact.overlapping, "coil {} overlaps the shell", c.coil);
        assert!(
            c.contact.gap_mm.is_finite() && c.contact.gap_mm > 0.0 && c.contact.witness.is_some(),
            "coil {} ↔ shell gap not finite-positive-with-witness ({} mm)",
            c.coil,
            c.contact.gap_mm
        );
    }

    // coil↔vessel: this is the engine's whole reason to exist. The coil winding
    // surface leaves little room inside the vacuum-vessel inner wall, and the
    // Type KK outer-channel radial half-depth is 8.128 mm. The swept-solid engine
    // confirms it by surface: the as-built frames bind / cross the vessel inner
    // wall, so `vessel_min_mm == 0` and at least one coil is flagged `overlapping`. This is
    // a true as-built interference, NOT an engine fault — the headline capability
    // detecting what the centerline heuristic could only warn about.
    let vessel_binders = report
        .coil_vessel
        .iter()
        .filter(|c| c.contact.overlapping)
        .count();
    eprintln!(
        "coil↔vessel: {vessel_binders}/{} coils bind the vessel inner wall (expected by design)",
        report.coil_vessel.len()
    );
    assert!(
        vessel_binders > 0,
        "the as-built brackets are expected to bind the tight vessel inner wall"
    );
    assert_eq!(
        report.vessel_min_mm, 0.0,
        "a binding coil↔vessel pair makes the min gap exactly 0 (touching/penetrating)"
    );
    // Every coil↔vessel contact is well-formed: a binder reports gap 0 + no
    // witness; a clearing coil (if any) reports finite-positive gap + witness.
    for c in &report.coil_vessel {
        assert!(
            c.contact.gap_mm.is_finite(),
            "vessel gap NaN for {}",
            c.coil
        );
        if c.contact.overlapping {
            assert_eq!(c.contact.gap_mm, 0.0, "binder {} gap must be 0", c.coil);
            assert!(
                c.contact.witness.is_none(),
                "binder {} has no witness",
                c.coil
            );
        } else {
            assert!(
                c.contact.gap_mm > 0.0 && c.contact.witness.is_some(),
                "clearing coil {} must have a positive gap + witness",
                c.coil
            );
        }
    }
}

#[test]
fn hardware_contacts_flag_vessel_binding_coils() {
    // The boolean contact-triage query against the assembly's static hardware on
    // the golden coils, split into the vessel target vs everything else. The
    // as-built U-channels bind the tight vessel inner wall (see
    // `interference_on_designed_set_*`'s vessel binders), so the vessel target must
    // be named for at least one coil, with exactly one verdict per coil.
    let (document, buffers, _images) = gltf::import(GLB_PATH).expect("import hbt_assembly.glb");
    let vessel = extract_meshes(
        &document,
        &buffers,
        &["vessel_large_ports", "vessel_small_ports"],
    );
    let rest = extract_all_meshes(&document, &buffers);
    let hardware = vec![
        ("vessel".to_string(), vessel),
        ("assembly".to_string(), rest),
    ];
    let coils: CoilSet = serde_json::from_str(COILS_JSON).expect("golden coils.json");
    assert_eq!(coils.len(), 10, "golden set has 10 coils");

    let contacts = hardware_contacts(&coils, &Params::default(), &hardware);

    assert_eq!(contacts.len(), 10, "one verdict per golden coil");
    for (coil, contact) in coils.iter().zip(&contacts) {
        assert_eq!(contact.coil, coil.id, "verdicts stay in coil order");
    }
    let hits = contacts.iter().filter(|c| c.overlapping()).count();
    let vessel_hits = contacts
        .iter()
        .filter(|c| c.touching.iter().any(|t| t == "vessel"))
        .count();
    eprintln!(
        "hardware_contacts: {hits}/10 golden coils touch static hardware ({vessel_hits} touch the vessel)"
    );
    assert!(
        vessel_hits > 0,
        "as-built brackets binding the vessel inner wall must name the vessel target"
    );
}

/// The reliable per-triangle engine ([`crate::tri_geom`]) must flag every golden
/// coil↔vessel crossing and must never under-report relative to parry 0.28's composite
/// `closest_points` query (the engine's old gatekeeper, which collapses the vessel to one
/// AABB per BVH leaf and can miss shallow crossings).
///
/// History: with the prior **Fusion** vessel mesh this test demonstrated a *live*
/// under-report — the composite query dropped real shallow crossings the per-triangle
/// engine caught (`composite_hits` < `reliable_hits`). The in-repo build123d rebuild
/// (`tools/build_hbt_assembly.py`) removed the ~8.4 mm Fusion port-lip chord error that
/// pulled the vessel surface inward and produced those shallow crossings, so on the golden
/// set the composite query now matches the engine. The per-triangle engine is retained as
/// defense-in-depth (parry can still miss shallow crossings on other meshes/poses); the
/// no-under-report invariant below is the durable guarantee, not the presence of the bug.
#[test]
fn reliable_engine_flags_every_vessel_binder_and_never_under_reports() {
    use parry3d::math::Pose;
    use parry3d::query::{self, ClosestPoints};

    let (document, buffers, _images) = gltf::import(GLB_PATH).expect("import hbt_assembly.glb");
    let vessel = extract_meshes(
        &document,
        &buffers,
        &["vessel_large_ports", "vessel_small_ports"],
    );
    let coils: CoilSet = serde_json::from_str(COILS_JSON).expect("golden coils.json");
    let params = Params::default();

    let hardware = vec![HardwareTarget::new(
        "vessel",
        "Vacuum vessel",
        vessel.clone(),
    )];
    let reliable = hardware_violations(&coils, &params, &hardware);

    let vessel_tm = trimesh_from_mesh(&vessel).expect("vessel trimesh");
    let id = Pose::IDENTITY;

    let mut reliable_hits = 0usize;
    let mut composite_hits = 0usize;
    let mut composite_missed_a_real_hit = false;
    for (coil, violation) in coils.iter().zip(&reliable) {
        let reliable_hit = violation
            .targets
            .iter()
            .any(|t| t.target_key == "vessel" && t.contact.overlapping);

        let uchannel = trimesh_from_mesh(&hbt_clearance_core::u_channel_from_params(
            &coil.points,
            &params,
        ))
        .expect("coil U-channel trimesh");
        let composite_hit = matches!(
            query::closest_points(&id, &uchannel, &id, &vessel_tm, 10.0)
                .expect("composite closest_points is dispatched"),
            ClosestPoints::Intersecting
        );

        reliable_hits += reliable_hit as usize;
        composite_hits += composite_hit as usize;
        // No regression: anything the broken query did catch, the engine still catches.
        if composite_hit {
            assert!(
                reliable_hit,
                "coil {} overlaps the vessel under parry but not the reliable engine",
                coil.id
            );
        }
        if reliable_hit && !composite_hit {
            composite_missed_a_real_hit = true;
        }
    }
    eprintln!(
        "vessel overlaps — reliable engine: {reliable_hits}/10, parry composite: {composite_hits}/10 \
         (composite dropped a real hit: {composite_missed_a_real_hit})"
    );
    // Load-bearing safety property: the per-triangle engine flags every golden coil↔vessel
    // crossing (all 10 golden coils bind the vessel inner wall via their as-built brackets;
    // see `hardware_contacts_flag_vessel_binding_coils`).
    assert_eq!(
        reliable_hits, 10,
        "the reliable per-triangle engine must flag every golden vessel binder"
    );
    // Durable no-under-report invariant: the engine never catches fewer vessel hits than
    // parry's composite query. (With the old Fusion vessel `composite_missed_a_real_hit`
    // was true — a live under-report; the build123d rebuild removed the chord error that
    // caused it, so the composite query now matches on this golden set. The engine remains
    // the gatekeeper because parry can still miss shallow crossings on other meshes/poses.)
    assert!(
        reliable_hits >= composite_hits,
        "the per-triangle engine must never under-report vs the composite query \
         (reliable={reliable_hits}, composite={composite_hits})"
    );
}

/// Asset-independent guard that the engine's overlap detection is wired to the
/// exact f64 geometry, not parry's primitive `intersection_test`. The vertices
/// below are a real banana_001 coil-U-channel triangle and vacuum-vessel
/// triangle (extracted once from the current assembly GLB) that genuinely
/// cross — exact-f64 Möller and python-fcl agree — yet parry 0.28's
/// `intersection_test` reports them disjoint on the vessel's sliver
/// tessellation. Baked in, so this holds regardless of which GLB ships: the
/// engine must still flag the overlap, and would not if it reverted to the parry
/// query. This is the durable bite the golden-set test above lost when the
/// build123d rebuild stopped that mesh from exhibiting the under-report.
#[test]
fn engine_overlap_is_wired_to_exact_geometry_not_parry() {
    let coil_tri = [
        [0.4049982, 0.6499527, 0.016468886],
        [0.39222458, 0.6424222, 0.017445086],
        [0.3983078, 0.6390212, 0.019854456],
    ];
    let target_tri = [
        [0.38582623, 0.647701, 1.2532382e-17],
        [0.39584327, 0.6426042, 0.029085837],
        [0.39473906, 0.64108443, 1.1888162e-17],
    ];
    let one_tri = |p: [[f32; 3]; 3]| Mesh {
        positions: p.to_vec(),
        indices: vec![0, 1, 2],
    };

    // parry's primitive query misses this real crossing — the reason the engine
    // cannot rely on it. (If a future parry release fixes this, the assertion
    // fires: a deliberate prompt to re-evaluate the in-house geometry.)
    let id = parry3d::math::Pose::IDENTITY;
    let coil_tm = trimesh_from_mesh(&one_tri(coil_tri)).expect("coil triangle trimesh");
    let target_tm = trimesh_from_mesh(&one_tri(target_tri)).expect("target triangle trimesh");
    assert!(
        !parry3d::query::intersection_test(&id, &coil_tm, &id, &target_tm)
            .expect("intersection_test dispatched"),
        "fixture stale: parry now detects this crossing — re-evaluate whether the in-house \
         geometry is still needed"
    );

    // The engine must detect it anyway.
    let coil_meshes = vec![("coil-001".to_string(), one_tri(coil_tri))];
    let hardware = vec![HardwareTarget::new(
        "vessel",
        "Vacuum vessel",
        one_tri(target_tri),
    )];
    let report =
        hbt_clearance_core::hardware_violations_with_coil_meshes(&coil_meshes, &hardware, 5.0);

    let vessel = report
        .first()
        .and_then(|v| v.targets.iter().find(|t| t.target_key == "vessel"))
        .expect("vessel contact present");
    assert!(
        vessel.contact.overlapping,
        "engine must flag the real crossing parry misses — overlap detection is not wired to \
         the exact geometry"
    );
}

/// The multi-design pair-audit rule: a coil↔coil pair exists in the report only
/// when the coils share a design or their families differ. Two alternative
/// banana designs are never installed together, so auditing a coil against its
/// own variant from another design produced phantom hits (and paid a worst-case
/// penetration walk for each). Coil↔hardware probes are per-coil and must be
/// unaffected.
mod audit_pair_rule {
    use hbt_clearance_core::{
        oriented_coil_trimesh, AuditCoil, CoilAuditKey, CoilFamily, HardwareTarget, MachineShapes,
    };
    use std::sync::Arc;

    use super::cube;

    fn audit_coil(id: &str, center: [f32; 3], design: u32, family: CoilFamily) -> AuditCoil {
        AuditCoil {
            id: id.to_string(),
            trimesh: Arc::new(
                oriented_coil_trimesh(&cube(center, 1.0)).expect("cube trimesh builds"),
            ),
            key: CoilAuditKey { design, family },
            clashing_accessories: Vec::new(),
        }
    }

    fn shapes() -> MachineShapes {
        MachineShapes::build(&[
            HardwareTarget::new("vessel", "Vacuum vessel", cube([20.0, 0.0, 0.0], 1.0)),
            HardwareTarget::new("shells", "Conducting shells", cube([24.0, 0.0, 0.0], 1.0)),
        ])
        .expect("fixture targets build")
    }

    #[test]
    fn the_rule_is_same_design_or_different_family() {
        let key = |design, family| CoilAuditKey { design, family };
        let banana = CoilFamily::Banana;
        let umbilic = CoilFamily::Umbilic;
        assert!(CoilAuditKey::pair_audited(key(0, banana), key(0, banana)));
        assert!(CoilAuditKey::pair_audited(key(0, banana), key(1, umbilic)));
        assert!(CoilAuditKey::pair_audited(key(0, umbilic), key(1, banana)));
        assert!(
            !CoilAuditKey::pair_audited(key(0, banana), key(1, banana)),
            "two banana designs are never installed together"
        );
        assert!(
            !CoilAuditKey::pair_audited(key(0, umbilic), key(1, umbilic)),
            "the rule is family-symmetric, not banana-specific"
        );
    }

    /// Two overlapping coils: audited when they share a design, absent — and
    /// leaving the no-pair sentinel — when they are same-family cross-design.
    #[test]
    fn cross_design_same_family_pairs_drop_out_of_the_report() {
        let shapes = shapes();
        let overlapping = |a_design, b_design, b_family| {
            vec![
                audit_coil("a", [0.0, 0.0, 0.0], a_design, CoilFamily::Banana),
                audit_coil("b", [0.5, 0.0, 0.0], b_design, b_family),
            ]
        };

        let same_design =
            shapes.machine_report_with_audit_coils(&overlapping(0, 0, CoilFamily::Banana), 5.0);
        assert_eq!(same_design.interference.coil_coil.len(), 1);
        assert!(same_design.interference.coil_coil[0].contact.overlapping);

        let cross_design =
            shapes.machine_report_with_audit_coils(&overlapping(0, 1, CoilFamily::Banana), 5.0);
        assert!(
            cross_design.interference.coil_coil.is_empty(),
            "a banana pair from two designs is not a pair"
        );
        assert!(
            cross_design.interference.cc_min_mm.is_infinite(),
            "no audited pair leaves the no-pair sentinel, not a phantom hit"
        );

        let cross_family =
            shapes.machine_report_with_audit_coils(&overlapping(0, 1, CoilFamily::Umbilic), 5.0);
        assert_eq!(
            cross_family.interference.coil_coil.len(),
            1,
            "banana↔umbilic across designs is exactly the coexistence check \
             multi-design loading exists for"
        );

        // Hardware probes are per-coil: the pair rule must not touch them.
        assert_eq!(cross_design.hardware.len(), 2);
        assert_eq!(same_design.hardware, cross_design.hardware);
    }
}
