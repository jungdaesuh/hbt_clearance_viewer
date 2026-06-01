//! Parity test: the Rust clearance engine must reproduce the original viewer's
//! `clearances()` output. Inputs (`coils.json`, `params.json`) and the oracle
//! (`clearances_golden.json`) are generated verbatim from the HTML by
//! `tools/gen_golden.mjs`, so this pins the port against the reference's own math.

use hbt_clearance_core::{compute, CoilSet, Params};
use serde::Deserialize;
use std::collections::HashMap;

const COILS_JSON: &str = include_str!("golden/coils.json");
const PARAMS_JSON: &str = include_str!("golden/params.json");
const GOLDEN_JSON: &str = include_str!("golden/clearances_golden.json");

/// Tolerance in mm: orders of magnitude below any porting-bug-scale difference
/// (a wrong formula moves results by whole mm), but above f64 round-off noise.
const TOL: f64 = 1e-9;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoldenPer {
    cc: f64,
    cc_with: String,
    wall: f64,
    shell: f64,
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    cc_min: f64,
    cc_pair: [String; 2],
    cc_loc: Option<[[f64; 3]; 2]>,
    cc_asbuilt: f64,
    wall_min: f64,
    outboard_fits: bool,
    shell_min: f64,
    shell_asbuilt: f64,
    per: HashMap<String, GoldenPer>,
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < TOL
}

#[test]
fn clearance_report_matches_js_golden() {
    let coils: CoilSet = serde_json::from_str(COILS_JSON).expect("coils.json");
    let params: Params = serde_json::from_str(PARAMS_JSON).expect("params.json");
    let golden: Golden = serde_json::from_str(GOLDEN_JSON).expect("golden.json");

    let report = compute(&coils, &params);

    assert!(
        close(report.cc_min, golden.cc_min),
        "cc_min: rust {} vs js {}",
        report.cc_min,
        golden.cc_min
    );
    assert_eq!(report.cc_pair, golden.cc_pair, "cc_pair (order-sensitive)");
    assert!(close(report.cc_asbuilt, golden.cc_asbuilt), "cc_asbuilt");
    assert!(close(report.wall_min, golden.wall_min), "wall_min");
    assert_eq!(report.outboard_fits, golden.outboard_fits, "outboard_fits");
    assert!(close(report.shell_min, golden.shell_min), "shell_min");
    assert!(
        close(report.shell_asbuilt, golden.shell_asbuilt),
        "shell_asbuilt"
    );

    match (&report.cc_loc, &golden.cc_loc) {
        (Some(rust), Some(js)) => {
            for k in 0..2 {
                for d in 0..3 {
                    assert!(
                        close(rust[k][d], js[k][d]),
                        "cc_loc[{k}][{d}]: rust {} vs js {}",
                        rust[k][d],
                        js[k][d]
                    );
                }
            }
        }
        (None, None) => {}
        _ => panic!("cc_loc presence mismatch"),
    }

    assert_eq!(report.per.len(), golden.per.len(), "per-coil count");
    for (id, pc) in &report.per {
        let g = golden
            .per
            .get(id)
            .unwrap_or_else(|| panic!("missing golden coil {id}"));
        assert!(
            close(pc.cc, g.cc),
            "coil {id} cc: rust {} vs js {}",
            pc.cc,
            g.cc
        );
        assert_eq!(pc.cc_with, g.cc_with, "coil {id} cc_with");
        assert!(close(pc.wall, g.wall), "coil {id} wall");
        assert!(close(pc.shell, g.shell), "coil {id} shell");
        assert_eq!(pc.status.as_str(), g.status, "coil {id} status");
    }
}
