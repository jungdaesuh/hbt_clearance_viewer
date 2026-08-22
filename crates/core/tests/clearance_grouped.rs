//! The analytic HUD clearance under the multi-design pair-audit rule: the same
//! predicate the swept-solid report uses, applied to the centerline `cc`
//! numbers so the two surfaces can never disagree about which pairs exist.

use hbt_clearance_core::{coil_frames, compute, compute_grouped, Coil, CoilSet, Params};

/// Two coils stacked almost on top of each other — the shape of a scene holding
/// two variants of one design.
fn stacked_pair(umbilic_second: bool) -> CoilSet {
    let ring = |z: f64| -> Vec<[f64; 3]> {
        (0..32)
            .map(|i| {
                let t = std::f64::consts::TAU * i as f64 / 32.0;
                [0.9 * t.cos(), 0.9 * t.sin(), z]
            })
            .collect()
    };
    let a = Coil::new("json1:banana_001".to_string(), ring(0.0));
    let mut b = Coil::new("json2:banana_001".to_string(), ring(0.002));
    if umbilic_second {
        b.frames = Some(coil_frames(&b, 0.903));
    }
    CoilSet::from_coils(vec![a, b])
}

/// `None` is the historical behavior, bit-for-bit: every pair measured.
#[test]
fn ungrouped_compute_is_the_historical_compute() {
    let coils = stacked_pair(false);
    let params = Params::default();
    assert_eq!(
        compute(&coils, &params),
        compute_grouped(&coils, &params, None)
    );
    assert!(
        compute(&coils, &params).cc_min < 3.0,
        "stacked variants measure ~2 mm apart when every pair is counted"
    );
}

/// Same-family coils in different design groups are not a pair: the report
/// keeps the no-neighbour sentinel instead of a meaningless negative as-built
/// number between a coil and its own stacked variant.
#[test]
fn stacked_variants_across_designs_are_not_a_pair() {
    let coils = stacked_pair(false);
    let report = compute_grouped(&coils, &Params::default(), Some(&[1, 2]));
    assert!(
        report.cc_min.is_infinite(),
        "cross-design banana pair must not be measured (got {})",
        report.cc_min
    );
    for (id, per) in &report.per {
        assert!(
            per.cc.is_infinite(),
            "{id} must keep the no-pair sentinel (got {})",
            per.cc
        );
    }
}

/// …but a banana↔umbilic pair across designs IS measured — coexistence between
/// one banana design and one umbilic design is the point of loading both.
#[test]
fn cross_family_pairs_stay_measured_across_designs() {
    let coils = stacked_pair(true);
    let report = compute_grouped(&coils, &Params::default(), Some(&[1, 2]));
    assert!(
        report.cc_min.is_finite() && report.cc_min < 3.0,
        "banana↔umbilic across designs must be measured (got {})",
        report.cc_min
    );
}
