//! The measured banana-coil shape: the committed table, its arc-length replay,
//! and the guarantee that opting in changes geometry while staying out changes
//! nothing.

use hbt_clearance_core::{
    arc_fractions, coil_assembly_from_params_framed, sweep_measured, u_channel_from_params_framed,
    winding_pack_from_params_framed, Coil, Params, SectionShape, MEASURED, STEP_52MM_DEPTH_MM,
    STEP_52MM_WIDTH_MM,
};

/// A closed coil that sits **off** the winding-axis ring, at the table's own
/// basis radius.
///
/// The offset matters. `geom::frames` builds its radial from `p - axis`, so a
/// loop lying exactly on the winding-axis circle normalizes a ~zero vector: the
/// frame is ill-conditioned and its radial flips sign as `r0` crosses the loop
/// radius. A fixture at `R = r0, z = 0` is therefore not a coil, it is a
/// singularity — and a test written on one silently exercises a degenerate
/// basis. Real banana coils sit a minor radius away from the axis, which is what
/// the `z` offset here stands in for.
fn ring(n: usize) -> Coil {
    let r0 = MEASURED.frame_winding_r0_m();
    let points = (0..n)
        .map(|i| {
            let t = std::f64::consts::TAU * i as f64 / n as f64;
            [r0 * t.cos(), r0 * t.sin(), 0.1]
        })
        .collect();
    Coil::new("banana_001".to_string(), points)
}

fn measured_params() -> Params {
    Params {
        bracket_w_mm: STEP_52MM_WIDTH_MM,
        bracket_d_mm: STEP_52MM_DEPTH_MM,
        section_shape: SectionShape::MeasuredStep52mm,
        // Sweep in the basis the table was measured in, so these tests isolate
        // the shape rather than mixing in a basis rotation.
        winding_r0: MEASURED.frame_winding_r0_m(),
        ..Params::default()
    }
}

/// The committed table has to actually be the thing it claims: enough stations
/// to resolve a feature, a consistent ring size, and the accessories the STEP
/// carries. A silently truncated table would still sweep, just wrongly.
#[test]
fn the_committed_table_is_well_formed() {
    let profile = &*MEASURED;
    assert!(
        profile.stations().len() >= 200,
        "only {} stations; too coarse to resolve the boss",
        profile.stations().len()
    );
    assert!(profile.vertex_count() >= 32);
    for station in profile.stations() {
        assert_eq!(station.uv_mm.len(), profile.vertex_count());
        assert!((0.0..1.0).contains(&station.s), "station s out of range");
    }
    assert!(
        profile.stations().windows(2).all(|w| w[0].s < w[1].s),
        "stations must be strictly increasing in s"
    );
    // Nine accessories: the inlet plus eight joint clamps. `smoothed_channel` is
    // a 0.03 mm3 sliver and is deliberately not among them.
    assert_eq!(profile.accessories().len(), 9, "expected inlet + 8 clamps");
    assert!(profile.accessories().iter().any(|a| a.name == "inlet"));
    assert_eq!(
        profile.parting_line().s.len(),
        2,
        "a closed loop split in two halves has two joints"
    );
}

/// The table is periodic. Sampling either side of the seam must not jump: a
/// discontinuity there would put a visible crease in every swept coil.
#[test]
fn the_section_table_is_continuous_across_the_seam() {
    let before = MEASURED.section_at(0.9999);
    let after = MEASURED.section_at(0.0001);
    assert_eq!(before.len(), after.len());
    let worst = before
        .iter()
        .zip(&after)
        .map(|(a, b)| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt())
        .fold(0.0_f64, f64::max);
    assert!(
        worst < 1.0e-3,
        "seam discontinuity of {:.4} m between s=0.9999 and s=0.0001",
        worst
    );
}

/// `s` is taken modulo 1, so a caller that hands over an unwrapped arc length
/// gets the same ring rather than a clamped endpoint.
#[test]
fn the_section_table_wraps_rather_than_clamping() {
    let base = MEASURED.section_at(0.37);
    for s in [1.37, -0.63, 2.37] {
        let aliased = MEASURED.section_at(s);
        // `rem_euclid` is exact in intent but not in bits, so compare by
        // distance: the point is that the ring is the same one, not that the
        // arithmetic round-tripped.
        let worst = base
            .iter()
            .zip(&aliased)
            .map(|(a, b)| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt())
            .fold(0.0_f64, f64::max);
        assert!(
            worst < 1.0e-9,
            "s={s} should alias to 0.37, off by {worst:.3e} m"
        );
    }
}

/// Arc fractions are the replay coordinate: they must start at 0, increase, stay
/// below 1, and — on an evenly-spaced loop — be evenly spaced.
#[test]
fn arc_fractions_span_the_closed_loop() {
    let coil = ring(64);
    let f = arc_fractions(&coil.points);
    assert_eq!(f.len(), 64);
    assert_eq!(f[0], 0.0);
    assert!(f.windows(2).all(|w| w[0] < w[1]), "must increase");
    assert!(*f.last().unwrap() < 1.0, "last point is not the seam");
    for (i, value) in f.iter().enumerate() {
        let expected = i as f64 / 64.0;
        assert!(
            (value - expected).abs() < 1.0e-12,
            "even loop should give even fractions at {i}"
        );
    }
}

/// The measured sweep must be a closed torus-topology surface of the same shape
/// as the parametric one — `2·n·m` triangles, no boundary — so everything
/// downstream (parry3d, the renderer) sees the topology it already handles.
#[test]
fn the_measured_sweep_is_a_closed_torus_of_the_expected_size() {
    let coil = ring(96);
    let params = measured_params();
    let fr = hbt_clearance_core::coil_frames(&coil, params.winding_r0);
    let mesh = sweep_measured(&MEASURED, &coil.points, &fr);

    let m = MEASURED.vertex_count();
    assert_eq!(mesh.positions.len(), 96 * m);
    assert_eq!(mesh.indices.len(), 2 * 96 * m * 3);

    // Every edge shared by exactly two triangles == no boundary.
    let mut edges = std::collections::HashMap::<(u32, u32), usize>::new();
    for f in mesh.indices.chunks_exact(3) {
        for (a, b) in [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
            *edges.entry((a.min(b), a.max(b))).or_default() += 1;
        }
    }
    assert!(
        edges.values().all(|&n| n == 2),
        "measured sweep is not a closed manifold"
    );
}

/// The point of the whole exercise: the measured shape is not the rectangle.
/// Its extents must match the measured section, and its cross-sectional area
/// must be far below a filled rectangle's — it is a hollow U-channel.
#[test]
fn the_measured_sweep_is_a_hollow_channel_not_a_filled_rectangle() {
    let section = MEASURED.section_at(0.05);
    let width_mm = 1000.0
        * (section.iter().map(|p| p.0).fold(f64::MIN, f64::max)
            - section.iter().map(|p| p.0).fold(f64::MAX, f64::min));
    let depth_mm = 1000.0
        * (section.iter().map(|p| p.1).fold(f64::MIN, f64::max)
            - section.iter().map(|p| p.1).fold(f64::MAX, f64::min));
    assert!(
        (width_mm - STEP_52MM_WIDTH_MM).abs() < 0.5,
        "run-of-path width {width_mm:.4} mm is not the measured {STEP_52MM_WIDTH_MM} mm"
    );
    assert!(
        (depth_mm - STEP_52MM_DEPTH_MM).abs() < 0.6,
        "run-of-path depth {depth_mm:.4} mm is not the measured {STEP_52MM_DEPTH_MM} mm"
    );

    // Shoelace area of the ring, in mm^2.
    let n = section.len();
    let area_mm2: f64 = 1.0e6
        * (0..n)
            .map(|i| {
                let (x0, y0) = section[i];
                let (x1, y1) = section[(i + 1) % n];
                x0 * y1 - x1 * y0
            })
            .sum::<f64>()
            .abs()
        / 2.0;
    let filled = STEP_52MM_WIDTH_MM * STEP_52MM_DEPTH_MM;
    assert!(
        area_mm2 < 0.6 * filled,
        "section area {area_mm2:.1} mm2 is not far enough below the filled \
         rectangle's {filled:.1} mm2 to be a channel"
    );
}

/// The boss is the feature a constant section cannot carry, and the reason the
/// table is station-indexed at all. Somewhere on the path the section must reach
/// materially deeper than the run-of-path depth.
#[test]
fn the_table_carries_a_boss_deeper_than_the_run_of_path_section() {
    let deepest = MEASURED
        .stations()
        .iter()
        .map(|s| s.depth_mm)
        .fold(f64::MIN, f64::max);
    assert!(
        deepest > STEP_52MM_DEPTH_MM + 3.0,
        "deepest station is {deepest:.4} mm; the boss should exceed the \
         {STEP_52MM_DEPTH_MM} mm run-of-path depth by several mm"
    );
}

/// Opting in has to change the audited solid, or none of this reaches a number.
#[test]
fn the_measured_shape_changes_the_audited_solid() {
    let coil = ring(64);
    let parametric = Params {
        bracket_w_mm: STEP_52MM_WIDTH_MM,
        bracket_d_mm: STEP_52MM_DEPTH_MM,
        ..Params::default()
    };
    let plain = u_channel_from_params_framed(&coil, &parametric);
    let measured = u_channel_from_params_framed(&coil, &measured_params());
    assert_ne!(
        plain.positions.len(),
        measured.positions.len(),
        "the measured outline should not have the parametric 8-vertex ring"
    );
}

/// …and staying out has to change nothing. Every historical audit runs through
/// `Parametric`, so this is the guard that keeps old receipts comparable.
#[test]
fn the_parametric_path_is_untouched_by_the_new_shape() {
    let coil = ring(64);
    let params = Params::default();
    let channel = u_channel_from_params_framed(&coil, &params);
    let assembly = coil_assembly_from_params_framed(&coil, &params);
    assert_eq!(
        channel, assembly.mesh,
        "with no measured shape there are no accessories, so the assembly is \
         exactly the channel"
    );
    assert!(
        assembly.clashing_accessories.is_empty(),
        "the parametric path has no accessories to clash"
    );
    assert!(
        assembly.oriented.is_none(),
        "no clash check ran, so there is no trimesh to reuse"
    );
    assert_eq!(channel.positions.len(), 64 * 8, "8-vertex U-channel ring");
}

/// Under the measured shape the viewer must draw exactly what it audits. This is
/// the promise the whole change rests on: display and clearance share one solid.
#[test]
fn display_and_clearance_sweep_the_same_measured_solid() {
    let coil = ring(64);
    let params = measured_params();
    assert_eq!(
        winding_pack_from_params_framed(&coil, &params),
        u_channel_from_params_framed(&coil, &params),
        "measured display and measured clearance must be the same mesh"
    );
}

/// The clamps join the audited solid only when they seat clear of the
/// conductor. On this fixture they do not (the ring-fixture positive control
/// below proves the detection), so the assembly must degrade to exactly the
/// conductor sweep and carry the clash verdict — the behavior that replaced
/// shipping a self-intersecting solid whose cc_min read 0.0 as an artifact.
#[test]
fn a_clashing_assembly_degrades_to_the_conductor_and_says_so() {
    let coil = ring(64);
    let params = measured_params();
    let swept = u_channel_from_params_framed(&coil, &params);
    let assembly = coil_assembly_from_params_framed(&coil, &params);

    assert_eq!(
        assembly.clashing_accessories.len(),
        MEASURED.accessories().len(),
        "this fixture is the known-clashing one; the verdict must say so"
    );
    assert_eq!(
        assembly.mesh, swept,
        "a clashing assembly must audit and render conductor-only, not fuse a \
         self-intersecting solid"
    );
    // The reuse invariant behind the audit cache: `oriented`, when present,
    // must BE the trimesh of `mesh`. If it were the conductor trimesh while
    // `mesh` was fused, the audit would run against a different solid than
    // the viewer draws — the exact divergence `CoilAssembly` exists to prevent.
    let oriented = assembly
        .oriented
        .expect("a degraded assembly carries its clash-check trimesh");
    assert_eq!(
        oriented.vertices().len(),
        assembly.mesh.positions.len(),
        "oriented trimesh must be built from the assembly's own mesh"
    );
}

/// An umbilic coil is a different part with its own section contract; the banana
/// table must never be applied to it, whatever `Params` says.
#[test]
fn an_umbilic_coil_never_takes_the_banana_shape() {
    // An umbilic coil is one that ships its own design frames -- that is the
    // family SSOT (`Coil::is_umbilic`), not the id.
    let mut coil = ring(64);
    coil.frames = Some(hbt_clearance_core::coil_frames(
        &coil,
        MEASURED.frame_winding_r0_m(),
    ));
    assert!(coil.is_umbilic(), "test fixture must be an umbilic coil");
    let measured = u_channel_from_params_framed(&coil, &measured_params());
    let parametric = u_channel_from_params_framed(&coil, &Params::default());
    assert_eq!(
        measured, parametric,
        "the measured banana shape must not leak onto an umbilic jacket"
    );
}

/// Replay is by arc-length *fraction*, so a coil sampled at a different
/// resolution puts the same feature in the same physical place.
#[test]
fn features_land_at_the_same_place_regardless_of_sampling() {
    /// The arc-length fraction at which this coil's swept section reaches
    /// furthest outboard — i.e. where the boss ends up on it.
    fn boss_fraction(coil: &Coil) -> f64 {
        let outboard_reach = |s: &f64| {
            MEASURED
                .section_at(*s)
                .iter()
                .map(|p| p.1)
                .fold(f64::MIN, f64::max)
        };
        let fractions = arc_fractions(&coil.points);
        *fractions
            .iter()
            .max_by(|a, b| outboard_reach(a).total_cmp(&outboard_reach(b)))
            .expect("a non-empty coil has a deepest station")
    }

    let coarse = boss_fraction(&ring(64));
    let fine = boss_fraction(&ring(256));
    assert!(
        (coarse - fine).abs() < 0.02,
        "boss landed at s={coarse:.4} on a 64-point coil but s={fine:.4} on a 256-point one"
    );
}

/// A delivered viewer JSON states the 52 mm contract but predates the
/// `section_shape` field. It is describing the very section that was measured,
/// so it must render as that section — otherwise "render the STEP's shape when a
/// viewer JSON is loaded" only works for files rewritten after the fact.
#[test]
fn a_52mm_contract_without_a_named_shape_gets_the_measured_outline() {
    let contract = hbt_clearance_core::RenderHardwareContract {
        contract_id: "step_52mm_run_of_path_c9794e82".to_string(),
        bracket_width_mm: STEP_52MM_WIDTH_MM,
        bracket_depth_mm: STEP_52MM_DEPTH_MM,
        bracket_depth_offset_mm: 0.0,
        orientation: None,
        section_shape: None,
    };
    assert_eq!(
        contract.resolved_section_shape(),
        SectionShape::MeasuredStep52mm
    );
}

/// …but a contract for a *different* section must not be dressed in this one's
/// fillets and boss. The Type KK 46.1772 x 16.256 mm channel is a different part.
#[test]
fn a_contract_for_another_section_keeps_the_parametric_outline() {
    let type_kk = hbt_clearance_core::RenderHardwareContract {
        contract_id: "type_kk_legacy".to_string(),
        bracket_width_mm: 46.1772,
        bracket_depth_mm: 16.256,
        bracket_depth_offset_mm: 0.0,
        orientation: None,
        section_shape: None,
    };
    assert_eq!(type_kk.resolved_section_shape(), SectionShape::Parametric);
}

/// An explicit request always wins over the size-based identification, in both
/// directions — including opting *out* of the measured shape at its own size.
#[test]
fn an_explicit_section_shape_overrides_identification() {
    let mut contract = hbt_clearance_core::RenderHardwareContract {
        contract_id: "explicit".to_string(),
        bracket_width_mm: STEP_52MM_WIDTH_MM,
        bracket_depth_mm: STEP_52MM_DEPTH_MM,
        bracket_depth_offset_mm: 0.0,
        orientation: None,
        section_shape: Some("parametric".to_string()),
    };
    assert_eq!(contract.resolved_section_shape(), SectionShape::Parametric);

    contract.bracket_width_mm = 46.1772;
    contract.section_shape = Some("measured_step_52mm".to_string());
    assert_eq!(
        contract.resolved_section_shape(),
        SectionShape::MeasuredStep52mm,
        "an explicit request is honoured even at an unmeasured size; the caller \
         owns that decision, not this function"
    );
}

/// A typo must not silently move a receipt's clearance numbers.
#[test]
fn an_unrecognised_shape_spelling_falls_back_to_parametric() {
    let contract = hbt_clearance_core::RenderHardwareContract {
        contract_id: "typo".to_string(),
        bracket_width_mm: STEP_52MM_WIDTH_MM,
        bracket_depth_mm: STEP_52MM_DEPTH_MM,
        bracket_depth_offset_mm: 0.0,
        orientation: None,
        section_shape: Some("measured-step-52".to_string()),
    };
    assert_eq!(contract.resolved_section_shape(), SectionShape::Parametric);
}

/// The raw Boozer path is the one the user drops a surface JSON onto: it carries
/// no hardware information, so the viewer's fallback must hand it the measured
/// shape, not a rectangle.
#[test]
fn the_raw_boozer_fallback_asks_for_the_measured_shape() {
    assert_eq!(
        hbt_clearance_core::step_52mm_hardware_contract().resolved_section_shape(),
        SectionShape::MeasuredStep52mm
    );
}

// --- review findings -------------------------------------------------------

/// One vocabulary, not two. The derived `Deserialize` renamed the measured
/// variant `measured_step52mm` while every hand-written path spells it
/// `measured_step_52mm`, so a `Params` JSON written with the spelling
/// `step_52mm_hardware_contract` emits could not be deserialized. Both spellings
/// must now round-trip through both doors.
#[test]
fn section_shape_has_a_single_vocabulary() {
    for spelling in [
        "measured_step_52mm",
        "measured_step52mm",
        "measured",
        "step52mm",
    ] {
        assert_eq!(
            SectionShape::parse(spelling),
            Some(SectionShape::MeasuredStep52mm),
            "parse rejected {spelling}"
        );
        let via_serde: SectionShape = serde_json::from_str(&format!("\"{spelling}\""))
            .unwrap_or_else(|e| {
                panic!("serde rejected {spelling}: {e}");
            });
        assert_eq!(via_serde, SectionShape::MeasuredStep52mm);
    }
    for spelling in ["parametric", "rect", "rectangle"] {
        assert_eq!(
            SectionShape::parse(spelling),
            Some(SectionShape::Parametric)
        );
        let via_serde: SectionShape = serde_json::from_str(&format!("\"{spelling}\"")).unwrap();
        assert_eq!(via_serde, SectionShape::Parametric);
    }
    // And the contract emits the canonical spelling, which must survive the trip.
    let emitted = hbt_clearance_core::step_52mm_hardware_contract()
        .section_shape
        .expect("the fallback contract names a shape");
    assert_eq!(emitted, SectionShape::MeasuredStep52mm.as_str());
    assert_eq!(
        serde_json::from_str::<SectionShape>(&format!("\"{emitted}\"")).unwrap(),
        SectionShape::MeasuredStep52mm
    );
}

/// A nonsense spelling must still be rejected by both doors — collapsing the
/// vocabularies must not have collapsed them into "accept anything".
#[test]
fn section_shape_still_rejects_nonsense() {
    assert_eq!(SectionShape::parse("measured-step-52"), None);
    assert!(serde_json::from_str::<SectionShape>("\"measured-step-52\"").is_err());
}

/// The table must carry the winding radius its basis was computed at. Without
/// it nothing can notice that the rings are being swept in a rotated frame.
#[test]
fn the_table_records_the_basis_it_was_measured_in() {
    let r0 = MEASURED.frame_winding_r0_m();
    assert!(
        (0.5..1.5).contains(&r0),
        "frame_winding_r0_m {r0} is not a plausible winding radius"
    );
    // Sweeping at the table's own basis must move nothing.
    let coil = ring(256);
    assert_eq!(
        hbt_clearance_core::basis_displacement_mm(&MEASURED, &coil.points, r0),
        0.0,
        "the table's own basis must be a fixed point"
    );
}

/// The basis mismatch is not academic: at the viewer's default winding radius it
/// exceeds the table's own ring fidelity, so it has to be measurable.
#[test]
fn a_different_winding_radius_visibly_rotates_the_section() {
    let coil = ring(256);
    let r0 = MEASURED.frame_winding_r0_m();
    let near = hbt_clearance_core::basis_displacement_mm(&MEASURED, &coil.points, r0 - 0.003);
    let far = hbt_clearance_core::basis_displacement_mm(&MEASURED, &coil.points, r0 - 0.006);
    assert!(near > 0.0, "a 3 mm radius change must move the section");
    assert!(
        far > near,
        "displacement must grow with the mismatch: {near:.4} then {far:.4} mm"
    );
}

/// The interpenetration detector must actually fire. On the circular ring
/// fixture the replayed accessories genuinely cut into the sweep (13–25
/// vertices each, established with an f64 ray-parity oracle independent of
/// parry), so all nine must be reported. Its predecessor passed a test like
/// this vacuously twice over: it demanded full burial — geometrically
/// impossible for a 35 mm block against a 3 mm wall — and it read `is_inside`
/// from parry's plain `project_local_point`, which never reports containment
/// on a TriMesh.
#[test]
fn the_interpenetration_detector_fires_on_the_ring_fixture() {
    let coil = ring(96);
    let fr = hbt_clearance_core::coil_frames(&coil, MEASURED.frame_winding_r0_m());
    let clash = hbt_clearance_core::interpenetrating_accessories(&MEASURED, &coil.points, &fr);
    assert_eq!(
        clash.len(),
        MEASURED.accessories().len(),
        "oracle says every accessory penetrates the sweep on this fixture; \
         detector reported only {clash:?}"
    );
    for (name, hits) in &clash {
        assert!(*hits > 0, "{name} reported with zero penetrating vertices");
    }
}

/// …and on real non-generating banana geometry it fires too — that is a
/// measured fact this test pins, not a defect it tolerates. The joint clamps
/// wrap the channel with millimetre clearance, so a rigid s/L replant onto a
/// path with different local curvature seats them *into* the conductor: on the
/// committed edge_m13 fixture every one of the nine accessories penetrates
/// every coil (11–25 vertices each on banana_001). Only the generating
/// centerline replays clean. Downstream meaning: on such designs the assembly
/// degrades to conductor-only (`coil_assembly_from_params_framed`), the report
/// carries the verdict (`InterferenceReport::degraded`), and gaps knowingly
/// exclude the ~31–36 mm-proud clamp bodies — the user-chosen alternative to
/// fabricating clamp positions the replay cannot justify.
#[test]
fn real_non_generating_coils_seat_the_clamps_into_the_conductor() {
    let artifact = hbt_clearance_core::decode_boozer_surface_json(
        include_str!("fixtures/boozer_raw_edge_m13.json"),
        "boozer_raw_edge_m13.json",
    )
    .expect("raw fixture should decode");
    let params = artifact.to_params();
    for coil in artifact.to_coil_set().iter() {
        let fr = hbt_clearance_core::coil_frames(coil, params.winding_r0);
        let clash = hbt_clearance_core::interpenetrating_accessories(&MEASURED, &coil.points, &fr);
        assert!(
            !clash.is_empty(),
            "coil {}: no accessory interpenetration reported. If a change made \
             real replays seat cleanly, celebrate — and update this pin plus the \
             self-intersection caveats in step_shape.rs and the docs.",
            coil.id
        );
    }
}

// --- suspicion 3: parry containment on multi-component assemblies -----------

/// Signed volume (×6) of a mesh via the divergence theorem: positive iff the
/// winding is globally outward — the invariant parry's pseudo-normal
/// containment classification rests on.
fn signed_volume_x6(mesh: &hbt_clearance_core::Mesh) -> f64 {
    mesh.indices
        .chunks_exact(3)
        .map(|f| {
            let p = |i: u32| {
                let v = mesh.positions[i as usize];
                [v[0] as f64, v[1] as f64, v[2] as f64]
            };
            let (a, b, c) = (p(f[0]), p(f[1]), p(f[2]));
            a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0])
                + a[2] * (b[0] * c[1] - b[1] * c[0])
        })
        .sum()
}

/// Every accessory must be wound outward once replayed into world space. The
/// sweep normalises its own winding; the accessories come from tessellated STL
/// via the extraction tool and are trusted as-is, so this is the invariant test
/// that keeps the depth-walk classification honest across table regenerations.
#[test]
fn accessories_are_wound_outward_in_world_space() {
    let coil = ring(96);
    let fr = hbt_clearance_core::coil_frames(&coil, MEASURED.frame_winding_r0_m());
    for (name, mesh) in hbt_clearance_core::accessory_meshes(&MEASURED, &coil.points, &fr) {
        let vol = signed_volume_x6(&mesh);
        assert!(
            vol > 0.0,
            "accessory {name} is wound inward (signed volume {vol:.3e}); parry's \
             pseudo-normals would classify its neighbourhood inside-out"
        );
    }
}

/// Ray-parity inside/outside oracle, independent of parry: count crossings of a
/// +X ray in f64. Returns `None` when a crossing is too close to a triangle
/// edge or to the probe itself to call — the caller jitters and retries.
fn ray_parity_inside(mesh: &hbt_clearance_core::Mesh, p: [f64; 3]) -> Option<bool> {
    let mut crossings = 0usize;
    for f in mesh.indices.chunks_exact(3) {
        let v = |i: u32| {
            let q = mesh.positions[i as usize];
            [q[0] as f64, q[1] as f64, q[2] as f64]
        };
        let (a, b, c) = (v(f[0]), v(f[1]), v(f[2]));
        let (ylo, yhi) = (a[1].min(b[1]).min(c[1]), a[1].max(b[1]).max(c[1]));
        let (zlo, zhi) = (a[2].min(b[2]).min(c[2]), a[2].max(b[2]).max(c[2]));
        if p[1] < ylo || p[1] > yhi || p[2] < zlo || p[2] > zhi {
            continue;
        }
        if a[0].max(b[0]).max(c[0]) < p[0] {
            continue;
        }
        // Möller–Trumbore specialised to dir = +X
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let det = e1[1] * (-e2[2]) + e1[2] * e2[1];
        if det.abs() < 1e-14 {
            continue; // ray parallel to the plane: no transversal crossing
        }
        let inv = 1.0 / det;
        let s = [p[0] - a[0], p[1] - a[1], p[2] - a[2]];
        let u = (s[1] * (-e2[2]) + s[2] * e2[1]) * inv;
        let q = [
            s[1] * e1[2] - s[2] * e1[1],
            s[2] * e1[0] - s[0] * e1[2],
            s[0] * e1[1] - s[1] * e1[0],
        ];
        let w = q[0] * inv;
        let t = (e2[0] * q[0] + e2[1] * q[1] + e2[2] * q[2]) * inv;
        const EDGE_EPS: f64 = 1e-7;
        if u < -EDGE_EPS || w < -EDGE_EPS || u + w > 1.0 + EDGE_EPS || t < -1e-9 {
            continue;
        }
        if u < EDGE_EPS || w < EDGE_EPS || u + w > 1.0 - EDGE_EPS || t < 1e-9 {
            return None; // grazing an edge or the probe itself: ambiguous
        }
        crossings += 1;
    }
    Some(crossings % 2 == 1)
}

/// The depth walk behind `PairContact::deepest_mm` classifies coil vertices
/// against the fused, ten-component assembly with parry's ORIENTED
/// pseudo-normals — topology the single-solid U-channel never exercised. This
/// pits `contains_local_point` against an independent f64 ray-parity oracle on
/// a fused mesh whose components are **disjoint by construction** (each
/// accessory lifted to its own z-shelf), and accepts zero disagreements away
/// from the surface.
///
/// Disjointness is the point of the fixture: on the naive replay the
/// accessories partially interpenetrate the sweep (13–25 vertices each, by the
/// same oracle), and on a self-intersecting mesh parity and pseudo-normals are
/// *both* ill-defined — a disagreement there indicts the fixture, not parry.
/// That situation on real inputs is what `interpenetrating_accessories` flags.
#[test]
fn parry_containment_matches_ray_parity_on_disjoint_components() {
    use parry3d::math::Vector;
    use parry3d::query::PointQuery;
    use parry3d::shape::{TriMesh, TriMeshFlags};

    let coil = ring(96);
    let params = measured_params();
    let sweep = u_channel_from_params_framed(&coil, &params);
    let fr = hbt_clearance_core::coil_frames(&coil, params.winding_r0);

    let mut fused = sweep.clone();
    for (i, (_, acc)) in hbt_clearance_core::accessory_meshes(&MEASURED, &coil.points, &fr)
        .into_iter()
        .enumerate()
    {
        let lift = 0.5 + 0.12 * i as f32;
        let base = fused.positions.len() as u32;
        fused
            .positions
            .extend(acc.positions.iter().map(|&[x, y, z]| [x, y, z + lift]));
        fused.indices.extend(acc.indices.iter().map(|&k| k + base));
    }
    let sweep_z_max = sweep
        .positions
        .iter()
        .map(|p| p[2])
        .fold(f32::MIN, f32::max);
    assert!(
        sweep_z_max < 0.45,
        "fixture broken: sweep reaches z={sweep_z_max}, accessories start at 0.5"
    );

    let vertices: Vec<Vector> = fused
        .positions
        .iter()
        .map(|&[x, y, z]| Vector::new(x, y, z))
        .collect();
    let indices: Vec<[u32; 3]> = fused
        .indices
        .chunks_exact(3)
        .map(|c| [c[0], c[1], c[2]])
        .collect();
    let tm = TriMesh::with_flags(vertices, indices, TriMeshFlags::ORIENTED)
        .expect("fused disjoint assembly must build an oriented TriMesh");

    // Probes: triangle centroids offset 1.5 mm inward along the outward
    // winding normal (interior of any wall thicker than that), the same
    // centroids offset 5 mm outward (free space near every component), and the
    // channel-cavity centerline (outside, concave). The oracle supplies every
    // verdict; the seeds only steer coverage.
    let mut probes: Vec<[f64; 3]> = Vec::new();
    for (stride, offset_m) in [(151usize, -0.0015f64), (157, 0.005)] {
        for f in fused.indices.chunks_exact(3).step_by(stride) {
            let v = |i: u32| {
                let q = fused.positions[i as usize];
                [q[0] as f64, q[1] as f64, q[2] as f64]
            };
            let (a, b, c) = (v(f[0]), v(f[1]), v(f[2]));
            let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let n = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if len < 1e-12 {
                continue;
            }
            probes.push(std::array::from_fn(|k| {
                (a[k] + b[k] + c[k]) / 3.0 + n[k] / len * offset_m
            }));
        }
    }
    for p in coil.points.iter().step_by(7) {
        probes.push(*p);
    }

    let (mut inside_seen, mut outside_seen, mut jitters) = (0usize, 0usize, 0usize);
    let mut disagreements = Vec::new();
    'probe: for mut p in probes {
        let truth = loop {
            match ray_parity_inside(&fused, p) {
                Some(t) => break t,
                None => {
                    p[1] += 1.7e-6;
                    p[2] += 2.3e-6;
                    jitters += 1;
                    if jitters > 100_000 {
                        continue 'probe;
                    }
                }
            }
        };
        let pv = Vector::new(p[0] as f32, p[1] as f32, p[2] as f32);
        // Projection only feeds the near-surface skip. The verdict comes from
        // contains_local_point: plain project_local_point never sets is_inside
        // on a TriMesh, even ORIENTED (measured on a unit cube, parry3d 0.28).
        let proj = tm.project_local_point(pv, true);
        if (pv - proj.point).length() < 1.0e-3 {
            continue;
        }
        if truth {
            inside_seen += 1;
        } else {
            outside_seen += 1;
        }
        if tm.contains_local_point(pv) != truth {
            disagreements.push((p, truth));
        }
    }
    assert!(
        inside_seen > 20 && outside_seen > 20,
        "probe seeding failed to sample both sides ({inside_seen} in / {outside_seen} out)"
    );
    assert!(
        disagreements.is_empty(),
        "parry disagrees with ray parity at {} of {} probes on DISJOINT components; first: {:?}",
        disagreements.len(),
        inside_seen + outside_seen,
        disagreements.first()
    );
}

/// The channel cavity is the concave case the pseudo-normals must get right:
/// every centerline point sits in the mouth, millimetres from material, and
/// must classify OUTSIDE — while a point pushed into the outboard wall at the
/// same station must classify INSIDE, which is what keeps this test from
/// passing vacuously the way its `project_local_point` predecessor did.
#[test]
fn the_channel_cavity_classifies_as_outside() {
    use parry3d::math::Vector;
    use parry3d::query::PointQuery;
    use parry3d::shape::{TriMesh, TriMeshFlags};

    let coil = ring(96);
    let params = measured_params();
    let mesh = u_channel_from_params_framed(&coil, &params);
    let vertices: Vec<Vector> = mesh
        .positions
        .iter()
        .map(|&[x, y, z]| Vector::new(x, y, z))
        .collect();
    let indices: Vec<[u32; 3]> = mesh
        .indices
        .chunks_exact(3)
        .map(|c| [c[0], c[1], c[2]])
        .collect();
    let tm = TriMesh::with_flags(vertices, indices, TriMeshFlags::ORIENTED).unwrap();
    let fr = hbt_clearance_core::coil_frames(&coil, params.winding_r0);

    let mut wall_hits = 0usize;
    for (p, f) in coil.points.iter().zip(&fr) {
        let pv = Vector::new(p[0] as f32, p[1] as f32, p[2] as f32);
        assert!(
            !tm.contains_local_point(pv),
            "centerline point {p:?} classified INSIDE the swept channel; the \
             cavity mouth has become interior to the pseudo-normal test"
        );
        // 5.5 mm outboard of the centerline lands in the outboard wall band
        let ov = Vector::new(
            (p[0] + f.radial[0] * 0.0055) as f32,
            (p[1] + f.radial[1] * 0.0055) as f32,
            (p[2] + f.radial[2] * 0.0055) as f32,
        );
        if tm.contains_local_point(ov) {
            wall_hits += 1;
        }
    }
    assert!(
        wall_hits > coil.points.len() / 2,
        "only {wall_hits} outboard wall probes classified inside; the \
         containment query looks vacuous again"
    );
}

/// The display path builds its mesh from a CACHED verdict
/// (`coil_assembly_mesh_with_verdict`) while the audit builds from the full
/// constructor; if the two ever diverged for the same inputs, the viewer would
/// draw a different solid than it audits — the exact divergence `CoilAssembly`
/// exists to prevent. Pinned on both reachable branches (parametric, and
/// measured-degraded via the ring fixture); the measured-fused branch has no
/// in-tree input that reaches it, which is recorded here rather than papered
/// over with a synthetic verdict that lies about its provenance.
#[test]
fn the_verdict_driven_mesh_matches_the_full_constructor() {
    for (coil, params) in [(ring(64), Params::default()), (ring(64), measured_params())] {
        let full = hbt_clearance_core::coil_assembly_from_params_framed(&coil, &params);
        let cheap = hbt_clearance_core::coil_assembly_mesh_with_verdict(
            &coil,
            &params,
            &full.clashing_accessories,
        );
        assert_eq!(
            cheap, full.mesh,
            "verdict-driven mesh must equal the constructor's for {:?}",
            params.section_shape
        );
    }
}
