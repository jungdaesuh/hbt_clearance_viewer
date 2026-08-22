//! HEADLESS BATCH COIL-PAIR CLEARANCE AUDIT (2026-07-08): the umbilic ⇄ banana
//! co-study instrument. Loads a banana Boozer coil-set (raw Simsopt/SIMSON JSON)
//! and two umbilic frame-table `.txt` coils, composes them into one metre-frame
//! scene, applies a rigid **toroidal clocking** rotation about the machine z-axis
//! to the umbilic coils only, and reports every coil↔coil pair plus the umbilic
//! coils' static-hardware clearances — at one angle or swept across a range.
//!
//! It routes through the exact same swept-solid engine the GUI hardware report
//! uses (`coil_pair_contacts` for pairs; the cached `MachineShapes::machine_report`
//! for statics), so its numbers are the GUI's numbers by construction — the
//! banana U-channel is the measured run-of-path section of the corrected 52 mm
//! customer sweep (52.5564 × 13.0821 mm, supplied by `decode_boozer_surface_json`
//! via `step_52mm_hardware_contract`, NOT `Params::default`), and each umbilic
//! coil sweeps its as-built Type-KK jacket
//! (27.5844 × 16.256 mm, overridable via `--umb-jacket-{w,d}-mm`) via its
//! supplied design frame (`Coil::is_umbilic`).
//!
//! ## Units
//! Positions/witnesses are metres; every gap and penetration depth is millimetres,
//! matching the core engine. Angles are degrees.
//!
//! ## Verdicts (mirror `CoilPairSeverity` / `HardwareSeverity`)
//! - `hit` — envelopes intersect; `gap_mm = 0`, `depth_mm` is the penetration
//!   (a lower bound — non-convex swept solids, see `PairContact::deepest_mm`).
//! - `near` — disjoint but within 5 mm; `gap_mm` is the surface gap.
//! - `clear` — disjoint beyond 5 mm.
//!
//! `signed_clearance_mm` is `+gap` for an exact separation, `-depth` for an exact
//! penetration, and `-depth` (diagnostic) for a lower-bound-only hit. A hit whose
//! depth is unavailable leaves that field empty instead of writing `-0.0`.
//! `signed_clearance_status` names the variant. A config "clears" only when every
//! cross-family pair has an *exact* signed millimetre meeting the threshold
//! (`>= 0`, or `>= 2` for a 2 mm margin). Inexact hits never satisfy that gate.
//!
//! ## CLI
//!   pair_audit_batch <bananas.boozer.json> <umbilic1.txt> <umbilic2.txt>
//!       [--rotate-z-deg D]              single rotation of the umbilic pair (default 0)
//!       [--cage-clock-deg D]            single rigid rotation of the banana cage about
//!                                       the machine z-axis (default 0; |D| <= 360). The
//!                                       banana array is not yet installed hardware, so its
//!                                       toroidal clock is a free design parameter — this
//!                                       rotates ONLY the banana coils (not the umbilic pair,
//!                                       not the static hardware), mirroring --rotate-z-deg's
//!                                       rigid rotation but on the other family.
//!       [--sweep START:STOP:STEP]       sweep the umbilic clocking (deg, inclusive)
//!       [--static-every-deg G]          compute umbilic statics only at multiples of G
//!                                       (default 1.0 in sweep mode; every angle otherwise)
//!       [--refine]                      after a sweep, refine the best-clocking bracket at 0.02 deg
//!       [--no-static]                   skip the static-hardware audit (pairs only)
//!       [--shell-shift-mm S]            retract every conducting shell S mm along its
//!                                       nominal 45° outboard path before the static audit
//!                                       (default 0 = as-installed; NOMINAL vectors — the
//!                                       as-built ROMER tracks deviate ≤~2°, ≤0.5 mm at 13 mm)
//!       [--bracket-w-mm W]              override the banana U-channel bracket width
//!                                       (default = the measured 52.5564 mm 52 mm-sweep
//!                                       section; 15 = the proposed ENG-1 casing slimming
//!                                       scenario)
//!       [--bracket-d-mm D]              override the banana U-channel bracket depth
//!                                       (default = the measured 13.0821 mm 52 mm-sweep
//!                                       section)
//!       [--umb-jacket-w-mm W]           override the umbilic Type-KK jacket outer width
//!                                       (default = the as-built 27.5844 mm / 1.086 in;
//!                                       41 = the re-laid slim-jacket candidate)
//!       [--umb-jacket-d-mm D]           override the umbilic Type-KK jacket outer depth
//!                                       (default = the as-built 16.256 mm / 0.640 in;
//!                                       11.3 = the re-laid slim-jacket candidate)
//!       [--csv PATH]                    write the per-pair CSV (moving pairs in sweep mode, all in single)
//!       [--static-csv PATH]             write the umbilic static CSV (defaults to <csv>.statics.csv)
//!
//! Exit code is 0 on a completed audit regardless of verdicts; only a load/parse
//! error exits nonzero with the message on stderr.

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::{
    coil_pair_contacts_with_degraded, decode_boozer_surface_json, decode_umbilic_coil_txt,
    shell_outboard_segments, translated_fused_mesh, Coil, CoilFamily, CoilPairSeverity, CoilSet,
    Frame, HardwareGroup, HardwareSeverity, HardwareViolation, MachineShapes, PairContact, Params,
    Point, SignedClearance,
};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;

/// Static near-miss threshold handed to `machine_report` for the umbilic static
/// audit. Set well past the machine's ~2.6 m extent so **every** static target is
/// reported with its true surface gap (not dropped as "clear"), giving an honest
/// per-target margin instead of only the amber band. The coil↔coil verdicts are
/// independent of this (they use the engine's fixed 5 mm coil-coil band).
const STATIC_NEAR_MM: f32 = 5_000.0;

/// The conducting-shell target key — the umbilic's binding static neighbour, per
/// the Mac-session verdict ("umbilic coil1 hits conducting shells on its own").
const SHELL_KEY: &str = "shells";

/// Number of physical conducting shells on HBT-EP (10 toroidal positions × upper
/// and lower). The shell-shift scenario refuses to run when the assembly's shell
/// node does not split into exactly this many solids — a silent mis-split would
/// masquerade as a physical clearance change.
const PHYSICAL_SHELL_COUNT: usize = 20;

fn main() {
    if let Err(error) = run() {
        eprintln!("pair_audit_batch: {error}");
        std::process::exit(1);
    }
}

// --------------------------------------------------------------------------- CLI

struct Cli {
    banana_path: String,
    umbilic1_path: String,
    umbilic2_path: String,
    rotate_deg: f64,
    cage_clock_deg: f64,
    sweep: Option<Sweep>,
    static_every_deg: Option<f64>,
    refine: bool,
    do_static: bool,
    shell_shift_mm: f64,
    bracket_w_mm: Option<f64>,
    bracket_d_mm: Option<f64>,
    umb_jacket_w_mm: Option<f64>,
    umb_jacket_d_mm: Option<f64>,
    csv_path: Option<String>,
    static_csv_path: Option<String>,
}

#[derive(Clone, Copy)]
struct Sweep {
    start: f64,
    stop: f64,
    step: f64,
}

impl Sweep {
    /// Inclusive angle grid `start, start+step, …, stop` (a small epsilon keeps the
    /// closing endpoint when it lands on a float boundary).
    fn angles(&self) -> Vec<f64> {
        let mut out = Vec::new();
        let n = ((self.stop - self.start) / self.step).round() as i64;
        for k in 0..=n.max(0) {
            out.push(self.start + self.step * k as f64);
        }
        out
    }
}

fn parse_cli(args: &[String]) -> Result<Cli, String> {
    let mut positional = Vec::new();
    let mut rotate_deg = 0.0;
    let mut cage_clock_deg = 0.0;
    let mut sweep = None;
    let mut static_every_deg = None;
    let mut refine = false;
    let mut do_static = true;
    let mut shell_shift_mm = 0.0;
    let mut bracket_w_mm = None;
    let mut bracket_d_mm = None;
    let mut umb_jacket_w_mm = None;
    let mut umb_jacket_d_mm = None;
    let mut csv_path = None;
    let mut static_csv_path = None;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--rotate-z-deg" => {
                i += 1;
                rotate_deg = parse_f64("--rotate-z-deg", flag_value(args, i, "--rotate-z-deg")?)?;
            }
            "--cage-clock-deg" => {
                i += 1;
                let d = parse_f64("--cage-clock-deg", flag_value(args, i, "--cage-clock-deg")?)?;
                if d.abs() > 360.0 {
                    return Err(format!(
                        "--cage-clock-deg {d} outside the plausible clocking range [-360, 360]"
                    ));
                }
                cage_clock_deg = d;
            }
            "--sweep" => {
                i += 1;
                sweep = Some(parse_sweep(flag_value(args, i, "--sweep")?)?);
            }
            "--static-every-deg" => {
                i += 1;
                static_every_deg = Some(parse_f64(
                    "--static-every-deg",
                    flag_value(args, i, "--static-every-deg")?,
                )?);
            }
            "--refine" => refine = true,
            "--no-static" => do_static = false,
            "--shell-shift-mm" => {
                i += 1;
                shell_shift_mm =
                    parse_f64("--shell-shift-mm", flag_value(args, i, "--shell-shift-mm")?)?;
                if !(0.0..=40.0).contains(&shell_shift_mm) {
                    return Err(format!(
                        "--shell-shift-mm {shell_shift_mm} outside the shells' physical \
                         positioning range [0, 40] mm"
                    ));
                }
            }
            "--bracket-w-mm" => {
                i += 1;
                let w = parse_f64("--bracket-w-mm", flag_value(args, i, "--bracket-w-mm")?)?;
                if !(5.0..=60.0).contains(&w) {
                    return Err(format!(
                        "--bracket-w-mm {w} outside the plausible casing range [5, 60] mm"
                    ));
                }
                bracket_w_mm = Some(w);
            }
            "--bracket-d-mm" => {
                i += 1;
                let d = parse_f64("--bracket-d-mm", flag_value(args, i, "--bracket-d-mm")?)?;
                if !(5.0..=25.0).contains(&d) {
                    return Err(format!(
                        "--bracket-d-mm {d} outside the plausible casing range [5, 25] mm"
                    ));
                }
                bracket_d_mm = Some(d);
            }
            "--umb-jacket-w-mm" => {
                i += 1;
                let w = parse_f64(
                    "--umb-jacket-w-mm",
                    flag_value(args, i, "--umb-jacket-w-mm")?,
                )?;
                if !(10.0..=60.0).contains(&w) {
                    return Err(format!(
                        "--umb-jacket-w-mm {w} outside the plausible jacket range [10, 60] mm"
                    ));
                }
                umb_jacket_w_mm = Some(w);
            }
            "--umb-jacket-d-mm" => {
                i += 1;
                let d = parse_f64(
                    "--umb-jacket-d-mm",
                    flag_value(args, i, "--umb-jacket-d-mm")?,
                )?;
                if !(5.0..=25.0).contains(&d) {
                    return Err(format!(
                        "--umb-jacket-d-mm {d} outside the plausible jacket range [5, 25] mm"
                    ));
                }
                umb_jacket_d_mm = Some(d);
            }
            "--csv" => {
                i += 1;
                csv_path = Some(flag_value(args, i, "--csv")?.to_string());
            }
            "--static-csv" => {
                i += 1;
                static_csv_path = Some(flag_value(args, i, "--static-csv")?.to_string());
            }
            _ if arg.starts_with("--") => return Err(format!("unknown flag: {arg}")),
            _ => positional.push(arg.clone()),
        }
        i += 1;
    }

    if positional.len() != 3 {
        return Err(format!(
            "expected 3 positional args <bananas.boozer.json> <umbilic1.txt> <umbilic2.txt>, got {}",
            positional.len()
        ));
    }

    Ok(Cli {
        banana_path: positional[0].clone(),
        umbilic1_path: positional[1].clone(),
        umbilic2_path: positional[2].clone(),
        rotate_deg,
        cage_clock_deg,
        sweep,
        static_every_deg,
        refine,
        do_static,
        shell_shift_mm,
        bracket_w_mm,
        bracket_d_mm,
        umb_jacket_w_mm,
        umb_jacket_d_mm,
        csv_path,
        static_csv_path,
    })
}

fn flag_value<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str, String> {
    args.get(index)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn parse_f64(label: &str, value: &str) -> Result<f64, String> {
    let parsed = value
        .parse::<f64>()
        .map_err(|e| format!("parse {label} '{value}' as f64: {e}"))?;
    if !parsed.is_finite() {
        return Err(format!("{label} must be finite, got '{value}'"));
    }
    Ok(parsed)
}

fn parse_sweep(spec: &str) -> Result<Sweep, String> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() != 3 {
        return Err(format!("--sweep expects START:STOP:STEP, got '{spec}'"));
    }
    let start = parse_f64("--sweep START", parts[0])?;
    let stop = parse_f64("--sweep STOP", parts[1])?;
    let step = parse_f64("--sweep STEP", parts[2])?;
    if step <= 0.0 {
        return Err("--sweep STEP must be positive".to_string());
    }
    if stop < start {
        return Err("--sweep STOP must be >= START".to_string());
    }
    Ok(Sweep { start, stop, step })
}

// -------------------------------------------------------------------- geometry

/// Rotate a point about the machine z-axis (through the origin) by `theta`
/// radians. Toroidal clocking is a rigid rotation about that axis.
fn rotate_point_z(p: Point, cos: f64, sin: f64) -> Point {
    [p[0] * cos - p[1] * sin, p[0] * sin + p[1] * cos, p[2]]
}

/// Rotate a design-frame direction vector about z. Directions rotate with the
/// same matrix as points; a rigid rotation preserves the frame's orthonormality.
fn rotate_vec_z(v: [f64; 3], cos: f64, sin: f64) -> [f64; 3] {
    [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos, v[2]]
}

/// A rigidly z-clocked copy of a coil: centerline and every supplied design frame
/// (if any) rotated by `deg` about the machine axis. Umbilic coils carry a design
/// frame that rotates with the points; frame-less banana coils (`frames: None`)
/// just get their centerline rotated — `coil_frames` re-derives their winding-axis
/// frame from the rotated points downstream, so this is the single rotation
/// primitive for clocking either family (`--rotate-z-deg` on the umbilic pair,
/// `--cage-clock-deg` on the banana cage).
fn clock_coil_z(coil: &Coil, deg: f64) -> Coil {
    let theta = deg.to_radians();
    let (sin, cos) = theta.sin_cos();
    let points = coil
        .points
        .iter()
        .map(|&p| rotate_point_z(p, cos, sin))
        .collect();
    let frames = coil.frames.as_ref().map(|frames| {
        frames
            .iter()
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

/// Load the one umbilic coil carried by a frame-table `.txt`, tagged with the id
/// the loader derives from the file name (`coil1-data-….txt` → `coil1`).
fn load_umbilic(path: &str) -> Result<Coil, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read umbilic '{path}': {e}"))?;
    let display_name = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path);
    let artifact = decode_umbilic_coil_txt(&text, display_name)
        .map_err(|e| format!("decode umbilic '{path}': {e}"))?;
    artifact
        .to_coil_set()
        .iter()
        .next()
        .cloned()
        .ok_or_else(|| format!("umbilic '{path}' decoded to no coils"))
}

// -------------------------------------------------------------------- audit rows

/// Which coils moved: `true` when at least one endpoint is an umbilic coil, i.e.
/// the pair's clearance changes under umbilic clocking (cross-family or
/// umbilic↔umbilic). Banana↔banana pairs are clocking-invariant.
fn pair_moves(a_umbilic: bool, b_umbilic: bool) -> bool {
    a_umbilic || b_umbilic
}

/// A missing aggregate (no pairs / no matching targets) is treated as clear.
fn clearance_meets(min_signed: Option<SignedClearance>, threshold_mm: f32) -> bool {
    min_signed
        .map(|signed| signed.meets_threshold(threshold_mm))
        .unwrap_or(true)
}

fn strictly_positive_exact(min_signed: Option<SignedClearance>) -> bool {
    min_signed
        .map(|signed| signed.exact_mm().is_some_and(|value_mm| value_mm > 0.0))
        .unwrap_or(true)
}

fn safer_option_cmp(left: Option<SignedClearance>, right: Option<SignedClearance>) -> Ordering {
    match (left, right) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(left_signed), Some(right_signed)) => left_signed.safer_cmp(right_signed),
    }
}

fn format_signed_display(min_signed: Option<SignedClearance>) -> String {
    match min_signed {
        None => "n/a".to_string(),
        Some(
            SignedClearance::ExactSeparation(value_mm)
            | SignedClearance::ExactPenetration(value_mm),
        ) => {
            format!("{value_mm:.3}")
        }
        Some(SignedClearance::PenetrationDepthLowerBoundOnly(depth_mm)) => {
            format!("{:.3} (lower bound)", -depth_mm)
        }
        Some(SignedClearance::PenetrationDepthUnavailable) => "unavailable".to_string(),
    }
}

fn csv_signed_mm(signed: SignedClearance) -> String {
    match signed {
        SignedClearance::ExactSeparation(value_mm)
        | SignedClearance::ExactPenetration(value_mm) => {
            format!("{value_mm:.6}")
        }
        SignedClearance::PenetrationDepthLowerBoundOnly(depth_mm) => {
            format!("{:.6}", -depth_mm)
        }
        SignedClearance::PenetrationDepthUnavailable => String::new(),
    }
}

fn any_cross_clears<'a>(
    records: impl IntoIterator<Item = &'a AngleRecord>,
    threshold_mm: f32,
) -> bool {
    records
        .into_iter()
        .any(|record| clearance_meets(record.cross.min_signed, threshold_mm))
}

fn pair_verdict(pair: &PairContact) -> &'static str {
    match CoilPairSeverity::from_contact(&pair.contact) {
        CoilPairSeverity::Hit => "hit",
        CoilPairSeverity::Near => "near",
        CoilPairSeverity::Clear => "clear",
    }
}

fn severity_name(severity: HardwareSeverity) -> &'static str {
    match severity {
        HardwareSeverity::Hit => "hit",
        HardwareSeverity::Near => "near",
        HardwareSeverity::Clear => "clear",
    }
}

fn family_name(family: CoilFamily) -> &'static str {
    match family {
        CoilFamily::Banana => "banana",
        CoilFamily::Umbilic => "umbilic",
    }
}

/// The cross-family clearance picture at one clocking: the fail-closed minimum
/// signed clearance over all banana↔umbilic pairs, plus the hit/near tallies.
struct CrossSummary {
    min_signed: Option<SignedClearance>,
    min_pair: (String, String),
    hits: usize,
    near: usize,
    total: usize,
}

fn take_worse(current: &mut Option<SignedClearance>, incoming: SignedClearance) -> bool {
    match *current {
        None => {
            *current = Some(incoming);
            true
        }
        Some(existing) => {
            let next = existing.min_fail_closed(incoming);
            if next != existing {
                *current = Some(next);
                true
            } else {
                false
            }
        }
    }
}

fn cross_summary<F: Fn(&str) -> CoilFamily>(pairs: &[PairContact], family_of: &F) -> CrossSummary {
    let mut min_signed = None;
    let mut min_pair = (String::new(), String::new());
    let (mut hits, mut near, mut total) = (0usize, 0usize, 0usize);
    for pair in pairs {
        if family_of(&pair.a) == family_of(&pair.b) {
            continue;
        }
        total += 1;
        match CoilPairSeverity::from_contact(&pair.contact) {
            CoilPairSeverity::Hit => hits += 1,
            CoilPairSeverity::Near => near += 1,
            CoilPairSeverity::Clear => {}
        }
        if take_worse(&mut min_signed, pair.signed_clearance()) {
            min_pair = (pair.a.clone(), pair.b.clone());
        }
    }
    CrossSummary {
        min_signed,
        min_pair,
        hits,
        near,
        total,
    }
}

/// The umbilic static picture at one clocking: the fail-closed worst signed
/// clearance over the two umbilic coils against all static hardware, plus the
/// worst specifically against the conducting shells.
struct StaticSummary {
    min_signed: Option<SignedClearance>,
    min_target: String,
    shell_min_signed: Option<SignedClearance>,
}

fn static_summary(umbilic_hw: &[HardwareViolation]) -> StaticSummary {
    let mut min_signed = None;
    let mut min_target = String::new();
    let mut shell_min_signed = None;
    for violation in umbilic_hw {
        for target in &violation.targets {
            let signed = target.signed_clearance();
            if take_worse(&mut min_signed, signed) {
                min_target = format!("{}⇄{}", violation.coil, target.target_key);
            }
            if target.target_key == SHELL_KEY {
                take_worse(&mut shell_min_signed, signed);
            }
        }
    }
    StaticSummary {
        min_signed,
        min_target,
        shell_min_signed,
    }
}

// -------------------------------------------------------------------- run

struct Scene {
    banana: Vec<Coil>,
    umbilic: Vec<Coil>,
    params: Params,
    families: BTreeMap<String, CoilFamily>,
    /// Cached static hardware shapes; `None` when `--no-static`.
    shapes: Option<MachineShapes>,
    /// Conducting-shell retraction applied to the static model, mm along each
    /// shell's nominal 45° outboard path (0 = as-installed).
    shell_shift_mm: f64,
    /// Rigid rotation of the banana cage about the machine z-axis, degrees (0 =
    /// as-generated). The banana array is not yet installed hardware, so this is
    /// a free design parameter, independent of the umbilic pair's `--rotate-z-deg`
    /// clocking. Applied once per run (not swept).
    cage_clock_deg: f64,
}

impl Scene {
    /// The full 12-coil set at umbilic clocking `deg`: the cage-clocked bananas
    /// plus the two z-clocked umbilic coils, in banana-then-umbilic order (so pair
    /// ids read `banana_00k ⇄ coilN`).
    fn coil_set(&self, deg: f64) -> CoilSet {
        let mut coils: Vec<Coil> = self
            .banana
            .iter()
            .map(|c| clock_coil_z(c, self.cage_clock_deg))
            .collect();
        for coil in &self.umbilic {
            coils.push(clock_coil_z(coil, deg));
        }
        CoilSet::from_coils(coils)
    }

    /// Just the two z-clocked umbilic coils — the set the static audit runs on
    /// (the bananas are never part of the static picture, so their cage clock is
    /// irrelevant here).
    fn umbilic_set(&self, deg: f64) -> CoilSet {
        CoilSet::from_coils(self.umbilic.iter().map(|c| clock_coil_z(c, deg)).collect())
    }

    fn pairs(&self, deg: f64) -> Vec<PairContact> {
        let (contacts, degraded) =
            coil_pair_contacts_with_degraded(&self.coil_set(deg), &self.params);
        for (coil, clash) in &degraded {
            eprintln!(
                "WARNING {coil}: accessories replayed into the conductor {clash:?}; \
                 audited conductor-only (clamp bodies excluded from gaps)"
            );
        }
        contacts
    }

    /// Per-umbilic-coil static hardware violations at clocking `deg`, or `None`
    /// when statics are disabled. Uses the cached `MachineShapes` at a large
    /// near-threshold so every static target reports its true surface gap.
    fn umbilic_statics(&self, deg: f64) -> Option<Vec<HardwareViolation>> {
        self.shapes.as_ref().map(|shapes| {
            shapes
                .machine_report(&self.umbilic_set(deg), &self.params, STATIC_NEAR_MM)
                .hardware
        })
    }

    fn family_of(&self, id: &str) -> CoilFamily {
        *self
            .families
            .get(id)
            .expect("coil id present in family map")
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = parse_cli(&std::env::args().skip(1).collect::<Vec<_>>())?;

    // Bananas: raw Simsopt/SIMSON Boozer surface → canonical U-channel params.
    let banana_text = std::fs::read_to_string(&cli.banana_path)
        .map_err(|e| format!("read bananas '{}': {e}", cli.banana_path))?;
    let banana_name = std::path::Path::new(&cli.banana_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bananas.json");
    let banana_artifact = decode_boozer_surface_json(&banana_text, banana_name)
        .map_err(|e| format!("decode bananas '{}': {e}", cli.banana_path))?;
    let mut params = banana_artifact.to_params();
    if let Some(w) = cli.bracket_w_mm {
        params.bracket_w_mm = w;
    }
    if let Some(d) = cli.bracket_d_mm {
        params.bracket_d_mm = d;
    }
    if let Some(w) = cli.umb_jacket_w_mm {
        params.umb_jacket_w_mm = Some(w);
    }
    if let Some(d) = cli.umb_jacket_d_mm {
        params.umb_jacket_d_mm = Some(d);
    }
    let banana: Vec<Coil> = banana_artifact.to_coil_set().iter().cloned().collect();

    // Umbilic pair (each ships its own design frame).
    let umbilic = vec![
        load_umbilic(&cli.umbilic1_path)?,
        load_umbilic(&cli.umbilic2_path)?,
    ];

    let mut families = BTreeMap::new();
    for coil in banana.iter().chain(umbilic.iter()) {
        families.insert(coil.id.clone(), coil.family());
    }

    let shapes = if cli.do_static {
        let mut hardware = load_static_hardware(HARDWARE_GLB_PATH)
            .map_err(|e| format!("import hardware GLB '{HARDWARE_GLB_PATH}': {e}"))?;
        if cli.shell_shift_mm != 0.0 {
            let shells = hardware
                .iter_mut()
                .find(|target| target.key == HardwareGroup::Shells.key())
                .ok_or("assembly has no conducting-shell static target")?;
            let segments =
                shell_outboard_segments(shells.mesh.clone(), (cli.shell_shift_mm / 1000.0) as f32);
            if segments.len() != PHYSICAL_SHELL_COUNT {
                return Err(format!(
                    "shell node split into {} solids, expected {PHYSICAL_SHELL_COUNT} — \
                     refusing the shell-shift scenario on an unexpected assembly",
                    segments.len()
                )
                .into());
            }
            shells.mesh = translated_fused_mesh(&segments, 1.0);
        }
        Some(MachineShapes::build(&hardware)?)
    } else {
        None
    };

    let scene = Scene {
        banana,
        umbilic,
        params,
        families,
        shapes,
        shell_shift_mm: cli.shell_shift_mm,
        cage_clock_deg: cli.cage_clock_deg,
    };

    eprintln!(
        "loaded {} banana + {} umbilic = {} coils ({} pairs), bracket {:.4}×{:.4} mm{}, statics {}{}{}",
        scene.banana.len(),
        scene.umbilic.len(),
        scene.banana.len() + scene.umbilic.len(),
        {
            let n = scene.banana.len() + scene.umbilic.len();
            n * (n.saturating_sub(1)) / 2
        },
        scene.params.bracket_w_mm,
        scene.params.bracket_d_mm,
        {
            let mut note = String::new();
            if let Some(w) = scene.params.umb_jacket_w_mm {
                let _ = write!(note, ", umb jacket w {w:.4} mm");
            }
            if let Some(d) = scene.params.umb_jacket_d_mm {
                let _ = write!(note, ", umb jacket d {d:.4} mm");
            }
            note
        },
        if scene.shapes.is_some() { "on" } else { "off" },
        if scene.shell_shift_mm != 0.0 {
            format!(" (shells +{:.2} mm outboard-45°)", scene.shell_shift_mm)
        } else {
            String::new()
        },
        if scene.cage_clock_deg != 0.0 {
            format!(" (cage clock {:.4}°)", scene.cage_clock_deg)
        } else {
            String::new()
        },
    );

    match cli.sweep {
        None => run_single(&scene, &cli),
        Some(sweep) => run_sweep(&scene, &cli, sweep),
    }
}

/// Single-angle audit: writes **all** pairs and a full human report — this is the
/// validation-gate mode.
fn run_single(scene: &Scene, cli: &Cli) -> Result<(), Box<dyn std::error::Error>> {
    let deg = cli.rotate_deg;
    let pairs = scene.pairs(deg);
    let statics = scene.umbilic_statics(deg);

    let mut pair_csv = CsvWriter::pairs(cli.csv_path.as_deref())?;
    for pair in &pairs {
        pair_csv.write_pair(deg, pair, &|id| scene.family_of(id));
    }
    pair_csv.finish()?;

    let static_csv_path = cli
        .static_csv_path
        .clone()
        .or_else(|| cli.csv_path.as_deref().map(derive_static_csv_path));
    if let (Some(statics), Some(path)) = (statics.as_ref(), static_csv_path.as_deref()) {
        let mut w = CsvWriter::statics(Some(path))?;
        for violation in statics {
            w.write_statics(deg, violation);
        }
        w.finish()?;
    }

    print_single_report(scene, deg, &pairs, statics.as_deref());
    Ok(())
}

/// Swept audit: writes the moving pairs (and gridded umbilic statics) across the
/// clocking range, then reports the best clocking and the coexistence verdict.
fn run_sweep(scene: &Scene, cli: &Cli, sweep: Sweep) -> Result<(), Box<dyn std::error::Error>> {
    let static_every = cli.static_every_deg.unwrap_or(1.0);
    let mut pair_csv = CsvWriter::pairs(cli.csv_path.as_deref())?;
    let static_csv_path = cli
        .static_csv_path
        .clone()
        .or_else(|| cli.csv_path.as_deref().map(derive_static_csv_path));
    let mut static_csv = if scene.shapes.is_some() {
        Some(CsvWriter::statics(static_csv_path.as_deref())?)
    } else {
        None
    };

    let mut records: Vec<AngleRecord> = Vec::new();
    for deg in sweep.angles() {
        let record = audit_angle(
            scene,
            deg,
            cli,
            &mut pair_csv,
            static_csv.as_mut(),
            static_every,
        );
        eprintln!(
            "  clock {:7.3}°  cross min {} mm ({} hit/{} near of {})  {}",
            deg,
            format_signed_display(record.cross.min_signed),
            record.cross.hits,
            record.cross.near,
            record.cross.total,
            match &record.stat {
                Some(s) => format!(
                    "umbilic static min {} mm (shell {})",
                    format_signed_display(s.min_signed),
                    format_signed_display(s.shell_min_signed)
                ),
                None => String::new(),
            }
        );
        records.push(record);
    }

    // Refine the best-clocking bracket at 0.02° (a coarse-grid argmax can miss the
    // true optimum between samples).
    let mut refined = None;
    if cli.refine {
        if let Some(best) = records
            .iter()
            .max_by(|a, b| safer_option_cmp(a.cross.min_signed, b.cross.min_signed))
        {
            let lo = best.deg - 2.0 * sweep.step;
            let hi = best.deg + 2.0 * sweep.step;
            eprintln!("refining best bracket [{lo:.3}, {hi:.3}]° at 0.02°");
            let fine = Sweep {
                start: lo,
                stop: hi,
                step: 0.02,
            };
            let mut fine_records = Vec::new();
            for deg in fine.angles() {
                let record = audit_angle(
                    scene,
                    deg,
                    cli,
                    &mut pair_csv,
                    static_csv.as_mut(),
                    static_every,
                );
                fine_records.push(record);
            }
            refined = fine_records
                .into_iter()
                .max_by(|a, b| safer_option_cmp(a.cross.min_signed, b.cross.min_signed));
        }
    }

    pair_csv.finish()?;
    if let Some(w) = static_csv {
        w.finish()?;
    }

    print_sweep_report(scene, &records, refined.as_ref());
    Ok(())
}

/// One angle's contribution to the sweep: writes the moving pairs (and, on the
/// static grid, the umbilic statics) to CSV and returns the angle's summary.
fn audit_angle(
    scene: &Scene,
    deg: f64,
    _cli: &Cli,
    pair_csv: &mut CsvWriter,
    static_csv: Option<&mut CsvWriter>,
    static_every: f64,
) -> AngleRecord {
    let pairs = scene.pairs(deg);
    for pair in &pairs {
        let a_umb = scene.family_of(&pair.a) == CoilFamily::Umbilic;
        let b_umb = scene.family_of(&pair.b) == CoilFamily::Umbilic;
        if pair_moves(a_umb, b_umb) {
            pair_csv.write_pair(deg, pair, &|id| scene.family_of(id));
        }
    }
    let cross = cross_summary(&pairs, &|id| scene.family_of(id));

    let on_static_grid = is_multiple(deg, static_every);
    let stat = if on_static_grid {
        scene.umbilic_statics(deg).map(|statics| {
            if let Some(w) = static_csv {
                for violation in &statics {
                    w.write_statics(deg, violation);
                }
            }
            static_summary(&statics)
        })
    } else {
        None
    };

    AngleRecord { deg, cross, stat }
}

struct AngleRecord {
    deg: f64,
    cross: CrossSummary,
    stat: Option<StaticSummary>,
}

/// Whether `deg` is (within a tight tolerance) an integer multiple of `step`.
fn is_multiple(deg: f64, step: f64) -> bool {
    if step <= 0.0 {
        return true;
    }
    let ratio = deg / step;
    (ratio - ratio.round()).abs() < 1e-6
}

// -------------------------------------------------------------------- reporting

fn print_single_report(
    scene: &Scene,
    deg: f64,
    pairs: &[PairContact],
    statics: Option<&[HardwareViolation]>,
) {
    let family_of = |id: &str| scene.family_of(id);
    let cross = cross_summary(pairs, &family_of);
    let same_hits = pairs
        .iter()
        .filter(|p| family_of(&p.a) == family_of(&p.b))
        .filter(|p| CoilPairSeverity::from_contact(&p.contact) == CoilPairSeverity::Hit)
        .count();

    println!(
        "=== pair_audit_batch — single clocking {deg:.3}°{} ===",
        shell_layout_note(scene)
    );
    println!(
        "total pairs {}  |  cross-family {} ({} hit, {} near)  |  same-family hits {}",
        pairs.len(),
        cross.total,
        cross.hits,
        cross.near,
        same_hits,
    );
    println!(
        "min cross-family signed clearance {} mm at {} ⇄ {}",
        format_signed_display(cross.min_signed),
        cross.min_pair.0,
        cross.min_pair.1
    );

    println!("\n-- cross-family HITS (penetration, mm) --");
    let mut any_hit = false;
    for pair in pairs {
        if family_of(&pair.a) == family_of(&pair.b) {
            continue;
        }
        if CoilPairSeverity::from_contact(&pair.contact) != CoilPairSeverity::Hit {
            continue;
        }
        any_hit = true;
        println!(
            "  {:>10} ⇄ {:<10}  depth {:.3} mm{}",
            pair.a,
            pair.b,
            pair.deepest_mm().unwrap_or(f32::NAN),
            if pair.depth_is_lower_bound() {
                " (lower bound)"
            } else {
                ""
            },
        );
    }
    if !any_hit {
        println!("  (none)");
    }

    println!("\n-- cross-family NEAR misses (gap, mm) --");
    let mut any_near = false;
    for pair in pairs {
        if family_of(&pair.a) == family_of(&pair.b) {
            continue;
        }
        if CoilPairSeverity::from_contact(&pair.contact) != CoilPairSeverity::Near {
            continue;
        }
        any_near = true;
        println!(
            "  {:>10} ⇄ {:<10}  gap {:.3} mm",
            pair.a, pair.b, pair.contact.gap_mm
        );
    }
    if !any_near {
        println!("  (none)");
    }

    if let Some(statics) = statics {
        let stat = static_summary(statics);
        println!("\n-- umbilic static clearances (signed mm; +gap / -depth) --");
        for violation in statics {
            let mut cells: Vec<String> = violation
                .targets
                .iter()
                .map(|t| {
                    format!(
                        "{}={}[{}]",
                        t.target_key,
                        format_signed_display(Some(t.signed_clearance())),
                        severity_name(t.severity())
                    )
                })
                .collect();
            cells.sort();
            println!("  {:>6}: {}", violation.coil, cells.join("  "));
        }
        println!(
            "  worst umbilic static {} mm at {}  |  shell min {} mm",
            format_signed_display(stat.min_signed),
            stat.min_target,
            format_signed_display(stat.shell_min_signed)
        );
    }
}

fn print_sweep_report(scene: &Scene, records: &[AngleRecord], refined: Option<&AngleRecord>) {
    let best_coarse = records
        .iter()
        .max_by(|a, b| safer_option_cmp(a.cross.min_signed, b.cross.min_signed));
    let worst_coarse = records
        .iter()
        .min_by(|a, b| safer_option_cmp(a.cross.min_signed, b.cross.min_signed));
    let best = refined.or(best_coarse);

    println!(
        "=== pair_audit_batch — clocking sweep ({} angles){} ===",
        records.len(),
        shell_layout_note(scene)
    );
    if let Some(w) = worst_coarse {
        println!(
            "worst clocking {:.3}°: cross min {} mm ({} hits)",
            w.deg,
            format_signed_display(w.cross.min_signed),
            w.cross.hits
        );
    }
    if let Some(b) = best {
        println!(
            "BEST clocking {:.3}°: cross min {} mm ({} hits, {} near of {})",
            b.deg,
            format_signed_display(b.cross.min_signed),
            b.cross.hits,
            b.cross.near,
            b.cross.total
        );
        // Static picture at the best clocking (recompute so it lands exactly there).
        if let Some(statics) = scene.umbilic_statics(b.deg) {
            let stat = static_summary(&statics);
            println!(
                "  umbilic statics at best: worst {} mm at {}  |  shell min {} mm",
                format_signed_display(stat.min_signed),
                stat.min_target,
                format_signed_display(stat.shell_min_signed)
            );
        }
    }

    // Headline coexistence verdict: does ANY clocking clear cross-family with a
    // 2 mm margin AND keep the umbilic off the shells?
    let clears_2mm = any_cross_clears(records.iter().chain(refined), 2.0);
    let clears_0mm = any_cross_clears(records.iter().chain(refined), 0.0);
    let shell_clear_somewhere = records
        .iter()
        .chain(refined)
        .filter_map(|r| r.stat.as_ref())
        .any(|s| strictly_positive_exact(s.shell_min_signed));
    println!(
        "\nHEADLINE: any clocking cross-family >=0 mm: {}  |  >=2 mm: {}  |  umbilic⇄shell >0 somewhere (static grid): {}",
        yes_no(clears_0mm),
        yes_no(clears_2mm),
        yes_no(shell_clear_somewhere),
    );
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "YES"
    } else {
        "NO"
    }
}

/// Report-header note for a non-nominal shell layout, so every receipt carries
/// the scenario it was measured under.
fn shell_layout_note(scene: &Scene) -> String {
    if scene.shell_shift_mm != 0.0 {
        format!(" — shells +{:.2} mm outboard-45°", scene.shell_shift_mm)
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cage_clock_rejects_non_finite_angles() {
        let args = vec![
            "bananas.json".to_string(),
            "coil1.txt".to_string(),
            "coil2.txt".to_string(),
            "--cage-clock-deg".to_string(),
            "NaN".to_string(),
        ];

        let error = match parse_cli(&args) {
            Ok(_) => panic!("NaN must not reach geometry rotation"),
            Err(error) => error,
        };
        assert!(
            error.contains("--cage-clock-deg must be finite"),
            "unexpected error: {error}"
        );
    }

    fn angle_record(min_signed: Option<SignedClearance>) -> AngleRecord {
        AngleRecord {
            deg: 0.0,
            cross: CrossSummary {
                min_signed,
                min_pair: (String::new(), String::new()),
                hits: 0,
                near: 0,
                total: 1,
            },
            stat: None,
        }
    }

    #[test]
    fn headline_rejects_unknown_penetration_that_used_to_pass_as_minus_zero() {
        let unknown = angle_record(Some(SignedClearance::PenetrationDepthUnavailable));
        let lower_bound = angle_record(Some(SignedClearance::PenetrationDepthLowerBoundOnly(0.1)));
        let exact_half = angle_record(Some(SignedClearance::ExactSeparation(0.5)));
        let empty = angle_record(None);

        assert!(
            !any_cross_clears([&unknown], 0.0),
            "the old unwrap_or(0.0) fold made -0.0 >= 0 true"
        );
        assert!(!any_cross_clears([&lower_bound], 0.0));
        assert!(any_cross_clears([&exact_half], 0.0));
        assert!(!any_cross_clears([&exact_half], 2.0));
        assert!(
            any_cross_clears([&empty], 0.0),
            "no pairs remains a vacuous clear"
        );
    }

    #[test]
    fn csv_keeps_lower_bound_signed_mm_and_omits_unavailable() {
        assert_eq!(
            csv_signed_mm(SignedClearance::PenetrationDepthUnavailable),
            ""
        );
        assert_eq!(
            csv_signed_mm(SignedClearance::PenetrationDepthLowerBoundOnly(3.0)),
            "-3.000000"
        );
        assert_eq!(
            csv_signed_mm(SignedClearance::ExactSeparation(6.0)),
            "6.000000"
        );
        assert_eq!(
            csv_signed_mm(SignedClearance::ExactPenetration(-2.5)),
            "-2.500000"
        );
        assert_eq!(
            SignedClearance::PenetrationDepthUnavailable.status_name(),
            "PENETRATION_DEPTH_UNAVAILABLE"
        );
        assert_eq!(
            SignedClearance::PenetrationDepthLowerBoundOnly(3.0).status_name(),
            "PENETRATION_DEPTH_LOWER_BOUND_ONLY"
        );
    }
}

// -------------------------------------------------------------------- CSV

/// Buffered CSV sink writing to a file path or, when `None`, discarding output
/// (the caller still gets the stdout report).
struct CsvWriter {
    sink: Option<(std::io::BufWriter<std::fs::File>, String)>,
    buffer: String,
}

impl CsvWriter {
    fn pairs(path: Option<&str>) -> Result<CsvWriter, String> {
        Self::open(
            path,
            "angle_deg,a_id,a_family,b_id,b_family,pair_family,verdict,gap_mm,depth_mm,\
             signed_clearance_mm,wa_x,wa_y,wa_z,wb_x,wb_y,wb_z,signed_clearance_status\n",
        )
    }

    fn statics(path: Option<&str>) -> Result<CsvWriter, String> {
        Self::open(
            path,
            "angle_deg,coil_id,target_key,target_label,severity,overlapping,gap_mm,depth_mm,\
             signed_clearance_mm,signed_clearance_status\n",
        )
    }

    fn open(path: Option<&str>, header: &str) -> Result<CsvWriter, String> {
        let sink = match path {
            Some(path) => {
                if let Some(parent) = std::path::Path::new(path).parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("create CSV dir '{}': {e}", parent.display()))?;
                    }
                }
                let file =
                    std::fs::File::create(path).map_err(|e| format!("create CSV '{path}': {e}"))?;
                let mut writer = std::io::BufWriter::new(file);
                writer
                    .write_all(header.as_bytes())
                    .map_err(|e| format!("write CSV header '{path}': {e}"))?;
                Some((writer, path.to_string()))
            }
            None => None,
        };
        Ok(CsvWriter {
            sink,
            buffer: String::new(),
        })
    }

    fn write_pair<F: Fn(&str) -> CoilFamily>(
        &mut self,
        deg: f64,
        pair: &PairContact,
        family_of: &F,
    ) {
        let Some((writer, path)) = self.sink.as_mut() else {
            return;
        };
        let a_family = family_of(&pair.a);
        let b_family = family_of(&pair.b);
        let pair_family = if a_family == b_family {
            family_name(a_family)
        } else {
            "cross"
        };
        let depth = pair
            .deepest_mm()
            .map(|d| format!("{d:.6}"))
            .unwrap_or_default();
        let (wa, wb) = match pair.contact.witness {
            Some(w) => (
                format!("{:.6},{:.6},{:.6}", w.on_a[0], w.on_a[1], w.on_a[2]),
                format!("{:.6},{:.6},{:.6}", w.on_b[0], w.on_b[1], w.on_b[2]),
            ),
            None => (",,".to_string(), ",,".to_string()),
        };
        let signed = pair.signed_clearance();
        self.buffer.clear();
        let _ = writeln!(
            self.buffer,
            "{deg:.4},{},{},{},{},{},{},{:.6},{},{},{},{},{}",
            pair.a,
            family_name(a_family),
            pair.b,
            family_name(b_family),
            pair_family,
            pair_verdict(pair),
            pair.contact.gap_mm,
            depth,
            csv_signed_mm(signed),
            wa,
            wb,
            signed.status_name(),
        );
        writer
            .write_all(self.buffer.as_bytes())
            .unwrap_or_else(|e| panic!("write pair CSV '{path}': {e}"));
    }

    fn write_statics(&mut self, deg: f64, violation: &HardwareViolation) {
        let Some((writer, path)) = self.sink.as_mut() else {
            return;
        };
        for target in &violation.targets {
            let depth = target
                .deepest_mm()
                .map(|d| format!("{d:.6}"))
                .unwrap_or_default();
            let signed = target.signed_clearance();
            self.buffer.clear();
            let _ = writeln!(
                self.buffer,
                "{deg:.4},{},{},{},{},{},{:.6},{},{},{}",
                violation.coil,
                target.target_key,
                target.target_label,
                severity_name(target.severity()),
                target.contact.overlapping,
                target.contact.gap_mm,
                depth,
                csv_signed_mm(signed),
                signed.status_name(),
            );
            writer
                .write_all(self.buffer.as_bytes())
                .unwrap_or_else(|e| panic!("write static CSV '{path}': {e}"));
        }
    }

    fn finish(mut self) -> Result<(), String> {
        if let Some((writer, path)) = self.sink.as_mut() {
            writer
                .flush()
                .map_err(|e| format!("flush CSV '{path}': {e}"))?;
        }
        Ok(())
    }
}

/// `foo.csv` → `foo.statics.csv` (or appends `.statics.csv` when there is no
/// extension), so a lone `--csv` still emits the umbilic static table alongside.
fn derive_static_csv_path(csv_path: &str) -> String {
    let path = std::path::Path::new(csv_path);
    match path.extension() {
        Some(ext) => path
            .with_extension(format!("statics.{}", ext.to_string_lossy()))
            .to_string_lossy()
            .into_owned(),
        None => format!("{csv_path}.statics.csv"),
    }
}
