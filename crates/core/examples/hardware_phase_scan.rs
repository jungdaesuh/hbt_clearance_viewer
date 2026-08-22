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
use hbt_clearance_core::{parse_boozer_render_artifact, Coil, CoilSet, Frame};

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
        let (contacts, degraded) = hbt_clearance_core::hardware_violations_with_degraded(
            &rotated,
            &params,
            &hardware,
            hbt_clearance_core::HARDWARE_NEAR_MISS_MM,
        );
        for (coil, clash) in &degraded {
            eprintln!(
                "WARNING {coil}: accessories replayed into the conductor {clash:?}; audited \
             conductor-only — hardware gaps exclude clamp bodies (~31-36 mm proud)"
            );
        }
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
                frames: coil.frames.as_ref().map(|frames| {
                    frames
                        .iter()
                        .map(|frame| Frame {
                            tangent: rotate_vector_about_z(frame.tangent, sin, cos),
                            radial: rotate_vector_about_z(frame.radial, sin, cos),
                            tangential: rotate_vector_about_z(frame.tangential, sin, cos),
                        })
                        .collect()
                }),
                points: coil
                    .points
                    .iter()
                    .map(|&point| rotate_vector_about_z(point, sin, cos))
                    .collect(),
                section: coil.section,
            })
            .collect(),
    )
}

fn rotate_vector_about_z([x, y, z]: [f64; 3], sin: f64, cos: f64) -> [f64; 3] {
    [x * cos - y * sin, x * sin + y * cos, z]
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

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f64, expected: f64, label: &str) {
        assert!(
            (actual - expected).abs() < 1e-12,
            "{label}: got {actual}, expected {expected}"
        );
    }

    fn assert_vec_close(actual: [f64; 3], expected: [f64; 3], label: &str) {
        for axis in 0..3 {
            assert_close(actual[axis], expected[axis], &format!("{label}[{axis}]"));
        }
    }

    #[test]
    fn toroidal_phase_scan_preserves_and_rotates_umbilic_frames() {
        let coil = Coil {
            id: "txt1:coil1".to_string(),
            points: vec![[1.0, 0.0, 2.0]],
            frames: Some(vec![Frame {
                tangent: [1.0, 0.0, 0.0],
                radial: [0.0, 1.0, 0.0],
                tangential: [0.0, 0.0, 1.0],
            }]),
            section: None,
        };
        let rotated = rotate_about_z(
            &CoilSet::from_coils(vec![coil]),
            std::f64::consts::FRAC_PI_2,
        );
        let rotated_coil = rotated.iter().next().expect("one rotated coil");
        let rotated_frame = rotated_coil
            .frames
            .as_ref()
            .expect("umbilic frame survives phase scan")[0];

        assert!(rotated_coil.is_umbilic());
        assert_vec_close(rotated_coil.points[0], [0.0, 1.0, 2.0], "point");
        assert_vec_close(rotated_frame.tangent, [0.0, 1.0, 0.0], "tangent");
        assert_vec_close(rotated_frame.radial, [-1.0, 0.0, 0.0], "radial");
        assert_vec_close(rotated_frame.tangential, [0.0, 0.0, 1.0], "tangential");
    }

    #[test]
    fn toroidal_phase_scan_keeps_banana_coils_frame_less() {
        let coil = Coil::new("banana_001".to_string(), vec![[1.0, 0.0, 0.0]]);
        let rotated = rotate_about_z(&CoilSet::from_coils(vec![coil]), 0.25);
        let rotated_coil = rotated.iter().next().expect("one rotated coil");

        assert!(!rotated_coil.is_umbilic());
        assert!(rotated_coil.frames.is_none());
    }
}
