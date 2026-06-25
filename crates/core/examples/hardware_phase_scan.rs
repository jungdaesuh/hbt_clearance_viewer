//! Analysis: can a rigid toroidal rotation of a loaded design dodge the static
//! hardware, or is a reshaped design needed?
//!
//! HBT-EP's background field is axisymmetric, so rotating the whole coil set by
//! Δφ about Z is physics-preserving; only the registration against the discrete
//! hardware (sensor stations, mounts, frame) changes. This scans Δφ over a full
//! turn and reports, per angle, how many coils touch hardware and which groups —
//! the same boolean parry query the viewer's contact coloring uses.
//!
//! Usage:
//!   cargo run --release -p hbt-clearance-core --example hardware_phase_scan -- \
//!     <viewer-artifact.json> [step_deg]
//!
//! Caveats (engineering, not geometry): a real re-phasing still needs mounting
//! and lead/feed port access at the new angle, and the segmented conducting
//! shells make rotation only first-order physics-equivalent.

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::{hardware_violations, parse_boozer_render_artifact, Coil, CoilSet};

fn main() {
    let mut args = std::env::args().skip(1);
    let artifact_path = args.expect_arg("viewer-artifact.json path");
    let step_deg: f64 = args.next().map_or(2.0, |s| {
        s.parse().expect("step_deg must be a number of degrees")
    });

    let text = std::fs::read_to_string(&artifact_path).expect("read viewer artifact");
    let artifact = parse_boozer_render_artifact(&text).expect("parse viewer artifact");
    let params = artifact.to_params();
    let coils = artifact.to_coil_set();
    println!(
        "design: {} ({} coils), hardware: {}, step: {step_deg}°",
        artifact.source.display_name,
        coils.len(),
        HARDWARE_GLB_PATH
    );

    let hardware = load_static_hardware(HARDWARE_GLB_PATH).expect("import hbt_assembly.glb");

    let mut clear_angles: Vec<f64> = Vec::new();
    let mut phi: f64 = 0.0;
    while phi < 360.0 {
        let rotated = rotate_about_z(&coils, phi.to_radians());
        let contacts = hardware_violations(&rotated, &params, &hardware);
        let hit_coils: Vec<&_> = contacts.iter().filter(|c| c.overlapping()).collect();
        let mut groups: Vec<&str> = hit_coils
            .iter()
            .flat_map(|c| {
                c.targets
                    .iter()
                    .filter(|target| target.contact.overlapping)
                    .map(|target| target.target_key.as_str())
            })
            .collect();
        groups.sort_unstable();
        groups.dedup();
        if hit_coils.is_empty() {
            clear_angles.push(phi);
            println!("Δφ = {phi:6.1}°  CLEAR");
        } else {
            println!(
                "Δφ = {phi:6.1}°  {:2}/{} coils touch [{}]",
                hit_coils.len(),
                contacts.len(),
                groups.join(", ")
            );
        }
        phi += step_deg;
    }

    println!();
    if clear_angles.is_empty() {
        println!(
            "NO clear toroidal phase exists at this step — rigid repositioning cannot \
             dodge the hardware; the coil shapes need re-optimization with keep-out \
             constraints."
        );
    } else {
        println!(
            "CLEAR phases ({} of {} sampled): {}",
            clear_angles.len(),
            (360.0 / step_deg) as usize,
            clear_angles
                .iter()
                .map(|a| format!("{a:.1}°"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

/// Rotate every coil centerline rigidly about the machine (Z) axis.
fn rotate_about_z(coils: &CoilSet, phi: f64) -> CoilSet {
    let (sin, cos) = phi.sin_cos();
    CoilSet::from_coils(
        coils
            .iter()
            .map(|coil| Coil {
                id: coil.id.clone(),
                frames: None,
                points: coil
                    .points
                    .iter()
                    .map(|&[x, y, z]| [x * cos - y * sin, x * sin + y * cos, z])
                    .collect(),
            })
            .collect(),
    )
}

trait ExpectArg {
    fn expect_arg(&mut self, what: &str) -> String;
}

impl ExpectArg for std::iter::Skip<std::env::Args> {
    fn expect_arg(&mut self, what: &str) -> String {
        self.next().unwrap_or_else(|| {
            eprintln!("missing argument: {what}");
            std::process::exit(2);
        })
    }
}
