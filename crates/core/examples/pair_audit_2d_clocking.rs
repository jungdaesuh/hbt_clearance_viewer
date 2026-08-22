//! HEADLESS INDEPENDENT (Δφ1, Δφ2) 2D CLOCKING SCAN (2026-07-08): the last
//! unscanned rigid DOF of the umbilic⇄banana co-study. Wave-1 clocked the umbilic
//! PAIR rigidly (Δφ1 = Δφ2, one diagonal of this space); coil1 and coil2 are
//! independent closed loops, so re-phasing them separately is a buildable
//! "redesign". This scans the full square and reports whether any joint clocking
//! opens a coexistence window.
//!
//! ## Separability this scan exploits and verifies
//! No cross-family pair involves BOTH umbilic coils (banana⇄umbilic only), so the
//! cross-family minimum is separable:
//!     cross_min(Δφ1, Δφ2) = min( f1(Δφ1), f2(Δφ2) )
//! where f1(φ) = min over {coil1 ⇄ banana} and f2(φ) = min over {coil2 ⇄ banana}.
//! The scan emits f1, f2, and the full min, and `--verify` spot-checks a few
//! points against an independent recomputation. umbilic⇄umbilic is the one truly
//! 2D quantity (it depends on both), reported per point.
//!
//! Envelopes are the nominal engine jackets (`u_channel_from_params_framed`);
//! bananas are prebuilt once and reused, only the two umbilic envelopes rebuild
//! per scene (banana⇄banana pairs are clocking-invariant and dropped from output).
//! δ=0/rigid diagonal reproduces Wave-1 exactly. Units: metres in / millimetres
//! out; angles degrees. Signed clearance: +gap disjoint, −depth overlapping;
//! unknown overlap ranks as −∞ so it cannot pass a `>= 0` gate as `-0.0`.
//!
//! ## CLI
//!   pair_audit_2d_clocking <bananas.json> <u1.txt> <u2.txt>
//!     --grid A:B:S           φ grid for BOTH axes (deg, inclusive; default 0:35:1)
//!     --csv PATH             the (Δφ1, Δφ2) grid
//!     --percoil PATH         f1(φ), f2(φ) 1D curves
//!     --verify               spot-check separability with full independent audits
//!     --static-check         prove per-coil statics are separable (2 static evals)

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::interference::coil_pair_contacts_with_coil_meshes;
use hbt_clearance_core::{
    decode_boozer_surface_json, decode_umbilic_coil_txt, hardware_violations_with_coil_meshes,
    u_channel_from_params_framed, Coil, Frame, Mesh, PairContact, Params, Point, SignedClearance,
};
use std::io::Write as _;

const STATIC_NEAR_MM: f32 = 5_000.0;

fn main() {
    if let Err(e) = run() {
        eprintln!("pair_audit_2d_clocking: {e}");
        std::process::exit(1);
    }
}

fn rotate_point_z(p: Point, cos: f64, sin: f64) -> Point {
    [p[0] * cos - p[1] * sin, p[0] * sin + p[1] * cos, p[2]]
}
fn rotate_vec_z(v: [f64; 3], cos: f64, sin: f64) -> [f64; 3] {
    [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos, v[2]]
}
fn clock_umbilic(coil: &Coil, deg: f64) -> Coil {
    let (sin, cos) = deg.to_radians().sin_cos();
    let points = coil
        .points
        .iter()
        .map(|&p| rotate_point_z(p, cos, sin))
        .collect();
    let frames = coil.frames.as_ref().map(|fr| {
        fr.iter()
            .map(|f| Frame {
                tangent: rotate_vec_z(f.tangent, cos, sin),
                radial: rotate_vec_z(f.radial, cos, sin),
                tangential: rotate_vec_z(f.tangential, cos, sin),
            })
            .collect()
    });
    Coil {
        id: coil.id.clone(),
        points,
        frames,
        section: coil.section,
    }
}

fn ranking_signed_mm(signed: SignedClearance) -> f32 {
    signed.ranking_mm().unwrap_or(f32::NEG_INFINITY)
}

fn signed_mm(pair: &PairContact) -> f32 {
    ranking_signed_mm(pair.signed_clearance())
}

fn option_clears(signed: Option<SignedClearance>, threshold_mm: f32) -> bool {
    signed
        .map(|value| value.meets_threshold(threshold_mm))
        .unwrap_or(true)
}

struct Scene {
    banana_meshes: Vec<(String, Mesh)>,
    coil1: Coil,
    coil2: Coil,
    params: Params,
}

impl Scene {
    fn umbilic_mesh(&self, which: u8, deg: f64) -> (String, Mesh) {
        let coil = clock_umbilic(if which == 1 { &self.coil1 } else { &self.coil2 }, deg);
        let mesh = u_channel_from_params_framed(&coil, &self.params);
        (coil.id.clone(), mesh)
    }

    /// Full 12-coil pair set at independent clockings.
    fn meshes(&self, phi1: f64, phi2: f64) -> Vec<(String, Mesh)> {
        let mut m = self.banana_meshes.clone();
        m.push(self.umbilic_mesh(1, phi1));
        m.push(self.umbilic_mesh(2, phi2));
        m
    }
}

/// The per-scene readout: per-coil cross-family minima, the joint min, and the
/// genuinely-2D umbilic⇄umbilic clearance.
struct Readout {
    f1: f32,
    f1_signed: Option<SignedClearance>,
    f1_banana: String,
    f2: f32,
    f2_signed: Option<SignedClearance>,
    f2_banana: String,
    umb_umb: f32,
}

fn readout(pairs: &[PairContact]) -> Readout {
    let (mut f1, mut f2, mut umb) = (f32::INFINITY, f32::INFINITY, f32::INFINITY);
    let (mut f1_signed, mut f2_signed) = (None, None);
    let (mut f1b, mut f2b) = (String::new(), String::new());
    for p in pairs {
        let a1 = p.a == "coil1" || p.b == "coil1";
        let a2 = p.a == "coil2" || p.b == "coil2";
        let banana = a1 as u8 + a2 as u8 == 1; // exactly one umbilic endpoint => cross-family
        if a1 && a2 {
            umb = umb.min(signed_mm(p));
        } else if banana && a1 {
            let signed = p.signed_clearance();
            let s = ranking_signed_mm(signed);
            if s < f1 {
                f1 = s;
                f1_signed = Some(signed);
                f1b = if p.a == "coil1" {
                    p.b.clone()
                } else {
                    p.a.clone()
                };
            }
        } else if banana && a2 {
            let signed = p.signed_clearance();
            let s = ranking_signed_mm(signed);
            if s < f2 {
                f2 = s;
                f2_signed = Some(signed);
                f2b = if p.a == "coil2" {
                    p.b.clone()
                } else {
                    p.a.clone()
                };
            }
        }
    }
    Readout {
        f1,
        f1_signed,
        f1_banana: f1b,
        f2,
        f2_signed,
        f2_banana: f2b,
        umb_umb: umb,
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut pos = Vec::new();
    let mut grid = (0.0, 35.0, 1.0);
    let mut csv_path = None;
    let mut percoil_path = None;
    let mut verify = false;
    let mut static_check = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--grid" => {
                i += 1;
                grid = parse_sweep(&args[i])?;
            }
            "--csv" => {
                i += 1;
                csv_path = Some(args[i].clone());
            }
            "--percoil" => {
                i += 1;
                percoil_path = Some(args[i].clone());
            }
            "--verify" => verify = true,
            "--static-check" => static_check = true,
            s if s.starts_with("--") => return Err(format!("unknown flag {s}").into()),
            _ => pos.push(args[i].clone()),
        }
        i += 1;
    }
    if pos.len() != 3 {
        return Err("expected <bananas.json> <u1.txt> <u2.txt>".into());
    }

    let banana_text = std::fs::read_to_string(&pos[0])?;
    let artifact = decode_boozer_surface_json(&banana_text, basename(&pos[0]))?;
    let params = artifact.to_params();
    let banana_meshes: Vec<(String, Mesh)> = artifact
        .to_coil_set()
        .iter()
        .map(|c| (c.id.clone(), u_channel_from_params_framed(c, &params)))
        .collect();
    let coil1 = load_umbilic(&pos[1])?;
    let coil2 = load_umbilic(&pos[2])?;
    if coil1.id != "coil1" || coil2.id != "coil2" {
        eprintln!(
            "warn: umbilic ids are {}/{} (expected coil1/coil2)",
            coil1.id, coil2.id
        );
    }
    let scene = Scene {
        banana_meshes,
        coil1,
        coil2,
        params,
    };

    let angles = grid_angles(grid);
    eprintln!(
        "2D grid {}×{} = {} scenes",
        angles.len(),
        angles.len(),
        angles.len() * angles.len()
    );

    // Per-coil 1D curves (f1 depends only on φ1, f2 only on φ2) — computed once by
    // holding the other coil at 0 (its position cannot affect a cross-family pair).
    let mut f1_curve: Vec<(f64, f32, String, Option<SignedClearance>)> = Vec::new();
    let mut f2_curve: Vec<(f64, f32, String, Option<SignedClearance>)> = Vec::new();
    for &phi in &angles {
        let r1 = readout(&coil_pair_contacts_with_coil_meshes(
            &scene.meshes(phi, 0.0),
        ));
        f1_curve.push((phi, r1.f1, r1.f1_banana, r1.f1_signed));
        let r2 = readout(&coil_pair_contacts_with_coil_meshes(
            &scene.meshes(0.0, phi),
        ));
        f2_curve.push((phi, r2.f2, r2.f2_banana, r2.f2_signed));
    }
    if let Some(p) = percoil_path.as_deref() {
        let mut w = open_csv(p, "phi_deg,coil1_cross_min_mm,coil1_binding_banana,coil2_cross_min_mm,coil2_binding_banana\n")?;
        for k in 0..angles.len() {
            let _ = writeln!(
                w,
                "{:.3},{:.4},{},{:.4},{}",
                angles[k], f1_curve[k].1, f1_curve[k].2, f2_curve[k].1, f2_curve[k].2
            );
        }
        w.flush()?;
    }

    // Full 2D grid. cross_min = min(f1(φ1), f2(φ2)); umb_umb is computed per scene.
    let mut grid_csv = csv_path
        .as_deref()
        .map(|p| open_csv(p, "phi1_deg,phi2_deg,cross_min_mm,binding_coil,binding_banana,coil1_cross_mm,coil2_cross_mm,umb_umb_mm\n"))
        .transpose()?;
    let mut best = (f32::NEG_INFINITY, 0.0, 0.0); // (cross_min, φ1, φ2)
    let mut umb_min = f32::INFINITY;
    let mut sep_max_abs_err = 0.0f32;
    for (i1, &phi1) in angles.iter().enumerate() {
        for (i2, &phi2) in angles.iter().enumerate() {
            // umb_umb is the only quantity needing the joint scene.
            let r = readout(&coil_pair_contacts_with_coil_meshes(
                &scene.meshes(phi1, phi2),
            ));
            // Separability check: f1,f2 from the joint scene must match the 1D curves.
            sep_max_abs_err = sep_max_abs_err
                .max((r.f1 - f1_curve[i1].1).abs())
                .max((r.f2 - f2_curve[i2].1).abs());
            let (cross_min, coil, banana) = if f1_curve[i1].1 <= f2_curve[i2].1 {
                (f1_curve[i1].1, "coil1", &f1_curve[i1].2)
            } else {
                (f2_curve[i2].1, "coil2", &f2_curve[i2].2)
            };
            umb_min = umb_min.min(r.umb_umb);
            if cross_min > best.0 {
                best = (cross_min, phi1, phi2);
            }
            if let Some(w) = grid_csv.as_mut() {
                let _ = writeln!(
                    w,
                    "{phi1:.3},{phi2:.3},{cross_min:.4},{coil},{banana},{:.4},{:.4},{:.4}",
                    f1_curve[i1].1, f2_curve[i2].1, r.umb_umb
                );
            }
        }
    }
    if let Some(w) = grid_csv.as_mut() {
        w.flush()?;
    }

    // Best possible independent-clocking point (separable optimum).
    let f1_best = f1_curve
        .iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .expect("f1 curve");
    let f2_best = f2_curve
        .iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .expect("f2 curve");
    let closest = f1_best.1.min(f2_best.1);
    let closest_clears_0 = option_clears(f1_best.3, 0.0) && option_clears(f2_best.3, 0.0);
    let closest_clears_2 = option_clears(f1_best.3, 2.0) && option_clears(f2_best.3, 2.0);
    println!("=== independent (Δφ1,Δφ2) 2D clocking scan ===");
    println!(
        "grid {}×{}; separability max |Δ| between joint and 1D f1/f2: {:.2e} mm",
        angles.len(),
        angles.len(),
        sep_max_abs_err
    );
    println!(
        "coil1 best f1 = {:.3} mm @ φ1={:.1}°   coil2 best f2 = {:.3} mm @ φ2={:.1}°",
        f1_best.1, f1_best.0, f2_best.1, f2_best.0
    );
    println!("CLOSEST APPROACH (Δφ1={:.1}, Δφ2={:.1}): cross-family = {:.3} mm  -> clears >=0? {}   >=+2? {}",
        f1_best.0, f2_best.0, closest, yn(closest_clears_0), yn(closest_clears_2));
    println!(
        "umbilic⇄umbilic minimum over whole grid: {:.3} mm  (clear? {})",
        umb_min,
        yn(umb_min > 0.0)
    );
    println!(
        "2D best cross-min {:.3} mm @ (φ1={:.1}, φ2={:.1})",
        best.0, best.1, best.2
    );

    if verify {
        // Independent recomputation at 3 asymmetric points: build the full audit and
        // confirm cross_min equals min(f1(φ1), f2(φ2)) with f1,f2 from the 1D curves.
        for &(p1, p2) in &[(7.0, 29.0), (16.0, 3.0), (25.0, 11.0)] {
            let r = readout(&coil_pair_contacts_with_coil_meshes(&scene.meshes(p1, p2)));
            let joint = r.f1.min(r.f2);
            let sep = curve_at(&f1_curve, p1).min(curve_at(&f2_curve, p2));
            println!(
                "verify ({p1},{p2}): joint cross {:.4} vs separable min(f1,f2) {:.4}  Δ={:.2e}",
                joint,
                sep,
                (joint - sep).abs()
            );
        }
    }

    if static_check {
        let hw = load_static_hardware(HARDWARE_GLB_PATH)?;
        // coil1 statics at φ1=5 must be identical whether coil2 sits at 0 or 20.
        let c1_a = coil1_static_min(&scene, &hw, 5.0, 0.0);
        let c1_b = coil1_static_min(&scene, &hw, 5.0, 20.0);
        println!("static separability: coil1@5 worst static with coil2@0 = {:.4} mm, with coil2@20 = {:.4} mm  (Δ={:.2e})", c1_a, c1_b, (c1_a - c1_b).abs());
    }
    Ok(())
}

fn coil1_static_min(
    scene: &Scene,
    hw: &[hbt_clearance_core::HardwareTarget],
    phi1: f64,
    phi2: f64,
) -> f32 {
    let meshes = vec![scene.umbilic_mesh(1, phi1), scene.umbilic_mesh(2, phi2)];
    let violations = hardware_violations_with_coil_meshes(&meshes, hw, STATIC_NEAR_MM);
    violations
        .iter()
        .filter(|v| v.coil == "coil1")
        .flat_map(|v| v.targets.iter())
        .map(|t| ranking_signed_mm(t.signed_clearance()))
        .fold(f32::INFINITY, f32::min)
}

fn curve_at(curve: &[(f64, f32, String, Option<SignedClearance>)], phi: f64) -> f32 {
    curve
        .iter()
        .min_by(|a, b| (a.0 - phi).abs().total_cmp(&(b.0 - phi).abs()))
        .map(|x| x.1)
        .unwrap_or(f32::NAN)
}

fn grid_angles((a, b, s): (f64, f64, f64)) -> Vec<f64> {
    let n = ((b - a) / s).round() as i64;
    (0..=n.max(0)).map(|k| a + s * k as f64).collect()
}
fn parse_sweep(spec: &str) -> Result<(f64, f64, f64), String> {
    let p: Vec<&str> = spec.split(':').collect();
    if p.len() != 3 {
        return Err(format!("--grid expects A:B:S, got '{spec}'"));
    }
    let f = |x: &str| x.parse::<f64>().map_err(|e| format!("{e}"));
    Ok((f(p[0])?, f(p[1])?, f(p[2])?))
}
fn basename(path: &str) -> &str {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
}
fn load_umbilic(path: &str) -> Result<Coil, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read '{path}': {e}"))?;
    decode_umbilic_coil_txt(&text, basename(path))
        .map_err(|e| format!("decode '{path}': {e}"))?
        .to_coil_set()
        .iter()
        .next()
        .cloned()
        .ok_or_else(|| format!("'{path}' no coils"))
}
fn open_csv(path: &str, header: &str) -> Result<std::io::BufWriter<std::fs::File>, String> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir: {e}"))?;
        }
    }
    let mut w = std::io::BufWriter::new(
        std::fs::File::create(path).map_err(|e| format!("create '{path}': {e}"))?,
    );
    w.write_all(header.as_bytes())
        .map_err(|e| format!("write: {e}"))?;
    Ok(w)
}
fn yn(b: bool) -> &'static str {
    if b {
        "YES"
    } else {
        "NO"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_overlap_cannot_pass_a_zero_mm_gate() {
        assert!(
            ranking_signed_mm(SignedClearance::PenetrationDepthUnavailable) < 0.0,
            "the old unwrap_or(0.0) fold made -0.0 >= 0 true"
        );
        assert!(ranking_signed_mm(SignedClearance::PenetrationDepthLowerBoundOnly(0.1)) < 0.0);
        assert!(ranking_signed_mm(SignedClearance::ExactSeparation(0.5)) >= 0.0);
        assert!(
            !option_clears(
                Some(SignedClearance::PenetrationDepthLowerBoundOnly(0.0)),
                0.0
            ),
            "LowerBoundOnly(0) ranks as -0.0; IEEE -0.0 >= 0 must not YES"
        );
        assert!(option_clears(
            Some(SignedClearance::ExactSeparation(0.0)),
            0.0
        ));
    }
}
