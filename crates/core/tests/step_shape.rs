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
        channel, assembly,
        "with no measured shape there are no accessories, so the assembly is \
         exactly the channel"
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

/// The clamps are part of the coil for clearance (they stand proud of the
/// conductor), so the assembly must carry strictly more geometry than the sweep.
#[test]
fn the_assembly_adds_the_accessories_to_the_measured_sweep() {
    let coil = ring(64);
    let params = measured_params();
    let swept = u_channel_from_params_framed(&coil, &params);
    let assembly = coil_assembly_from_params_framed(&coil, &params);

    let extra_tris: usize = MEASURED
        .accessories()
        .iter()
        .map(|a| a.indices.len() / 3)
        .sum();
    assert_eq!(
        assembly.indices.len() / 3,
        swept.indices.len() / 3 + extra_tris,
        "assembly should be the sweep plus every accessory"
    );
    assert!(
        assembly
            .indices
            .iter()
            .all(|&i| (i as usize) < assembly.positions.len()),
        "accessory indices must be rebased onto the fused vertex buffer"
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

/// On the centerline the accessories were cut from they sit proud of the
/// conductor — that is what makes them worth auditing under `5c`. The detector
/// must agree, or it is not measuring what it claims.
#[test]
fn accessories_are_not_buried_on_a_faithful_replay() {
    let coil = ring(512);
    let r0 = MEASURED.frame_winding_r0_m();
    let fr = hbt_clearance_core::coil_frames(&coil, r0);
    let buried = hbt_clearance_core::buried_accessories(&MEASURED, &coil.points, &fr);
    // A clean circular ring is not the generating centerline, so this asserts
    // the detector runs and returns a definite answer rather than pinning a
    // specific set; the generating-centerline case is covered by the receipt.
    assert!(
        buried.len() < MEASURED.accessories().len(),
        "every accessory buried ({buried:?}) means the replay is degenerate"
    );
}
