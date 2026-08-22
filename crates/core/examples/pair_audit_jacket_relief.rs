//! HEADLESS UMBILIC JACKET-DEPTH RELIEF SWEEP (2026-07-08): quantifies the
//! material-removal lever the co-study's rigid-DOF results (Wave-1 clocking,
//! U6 centerline displacement) exhausted. Where those moved the umbilic, this
//! SHAVES it: it recesses the umbilic jacket's inboard radial face — the face
//! that over-reaches into the inboard banana keep-out — by δ mm, and asks the
//! validated swept-solid engine whether the cross-family conflict clears.
//!
//! ## Why depth, and which face
//! The binding umbilic⇄banana contacts sit where the umbilic belt arc is embedded
//! in the banana band with the banana INBOARD (cylindrically inward) of the
//! umbilic (coil1: banana R≈0.801 vs umb 0.819; U6 finding). The jacket dimension
//! pointing at that banana is the radial DEPTH (16.256 mm on the legacy jacket; each
//! sectioned coil uses its own `jacket_d_mm`). So relief = recess the
//! inboard radial face, the exact material-removal analog of the banana-side
//! `geom::u_channel_inboard_relief` (which shaves the inboard half of the Type-KK
//! channel). The centerline and every frame are untouched, so the filament field
//! is unchanged and no physics re-score is needed — this is a pure hardware edit.
//!
//! ## How it stays honest (δ=0 gate)
//! The umbilic clearance envelope is rebuilt HERE, vertex-for-vertex as the engine
//! builds it — `sweep_closed_profile(points, supplied_frames, profile(half_w,
//! half_d, WALL))` at the coil's own section half-extents (legacy jacket when the
//! file carries no `#UMBILIC_SECTION`), with the same 8-vertex U-channel
//! `profile_with_radial_halves` and the same signed-volume winding normalization
//! (geom.rs) — then fed through
//! the public caller-supplied-envelope path (`coil_pair_contacts_with_coil_meshes`
//! / `hardware_violations_with_coil_meshes`). At δ=0 the rebuilt mesh is identical
//! to `u_channel_from_params_framed`'s umbilic envelope, so the audit reproduces
//! Wave-1 exactly. No core source is edited; the per-ring depth simply cannot be
//! expressed through the scalar-depth public builders, so the (fully visible,
//! ~40-line) sweep is mirrored here. Bananas use the engine builder unchanged.
//!
//! ## Relief plans
//! - `uniform`: recess the inboard face by δ on every ring (upper bound on what
//!   depth removal can buy).
//! - `local`: recess only rings within ±`window_halfwidth` indices of each
//!   crossing center (auto-measured at δ=0 unless `--crossings` given) — the
//!   physical "recess X mm over Y mm of arc at crossings 1–4" proposal.
//! - `--face symmetric` recesses BOTH radial faces by δ/2 instead (a δ total-depth
//!   reduction), for comparison.
//!
//! ## CLI
//!   pair_audit_jacket_relief <bananas.json> <u1.txt> <u2.txt>
//!     --mode {uniform|local}            (default uniform)
//!     --window-halfwidth N              (index half-width per crossing; local only)
//!     --crossings-coil1 i,i --crossings-coil2 i,i   (override auto-measured centers)
//!     --face {inboard|symmetric}        (default inboard)
//!     --delta-sweep A:B:S | --delta-mm D   (mm; sweep inclusive)
//!     --clockings d1,d2,...             (deg; default 0)
//!     --static-deltas D1,D2,...         (mm values to also run the umbilic static audit at)
//!     --span-probe                      (diagnostic: grow window 0..N at --delta-mm, per crossing)
//!     --csv PATH  [--static-csv PATH] [--span-csv PATH]
//!
//! Units: metres in / millimetres out; angles degrees. Exit 0 on a completed
//! audit; only a load/parse error exits nonzero.

mod hardware_example_support;

use hardware_example_support::{load_static_hardware, HARDWARE_GLB_PATH};
use hbt_clearance_core::interference::coil_pair_contacts_with_coil_meshes;
use hbt_clearance_core::{
    decode_boozer_surface_json, decode_umbilic_coil_txt, hardware_violations_with_coil_meshes,
    u_channel_from_params_framed, Coil, Frame, HardwareSeverity, HardwareTargetContact,
    HardwareViolation, Mesh, PairContact, Params, Point, SignedClearance,
};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;

// --- Umbilic jacket geometry, mirrored from geom.rs (single source there) -----
// HALF_W/HALF_D are the *legacy* jacket, used only as the fallback when a coil file
// carries no `#UMBILIC_SECTION`; a sectioned coil sweeps its own W×D (see
// `umbilic_relief_mesh`), matching geom's `coil_outer_half_extents`.
const INCH_M: f64 = 0.0254;
const UMBILIC_JACKET_WIDTH_M: f64 = 1.086 * INCH_M;
const UMBILIC_JACKET_DEPTH_M: f64 = 0.640 * INCH_M;
const U_CHANNEL_WALL_M: f64 = 0.003;
const HALF_W: f64 = UMBILIC_JACKET_WIDTH_M / 2.0;
const HALF_D: f64 = UMBILIC_JACKET_DEPTH_M / 2.0;
/// Smallest half-extent (m) a recessed U-channel face may keep while still bounding a
/// valid closed jacket: at least a wall's thickness must remain or the cavity inverts.
/// Shared by the depth and width relief floors and applied as
/// `.max(MIN_RECESS_HALF_M.min(half))`, so relief is bounded by jacket validity rather
/// than a legacy-jacket-specific constant, and the floor never lifts the δ=0 baseline
/// above the coil's own half-extent. This lets a shallow section — e.g. floor143's
/// 7 mm depth (half 3.5 mm) — recess down to the wall limit instead of clamping to its
/// baseline; a jacket already at the wall limit simply cannot be recessed. (The old
/// 3.5 mm depth floor was tuned to the legacy 8.1 mm half-depth and equalled floor143's
/// entire half-depth, silently zeroing its depth relief.)
const MIN_RECESS_HALF_M: f64 = U_CHANNEL_WALL_M + 1e-4;

/// Large near-threshold so every static target reports its true gap (mirrors
/// pair_audit_batch).
const STATIC_NEAR_MM: f32 = 5_000.0;
const SHELL_KEY: &str = "shells";
const M_TO_MM: f64 = 1000.0;

fn main() {
    if let Err(error) = run() {
        eprintln!("pair_audit_jacket_relief: {error}");
        std::process::exit(1);
    }
}

// ----------------------------------------------------------------------- geometry

fn nrm(v: [f64; 3]) -> [f64; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let d = if len > 1e-12 { len } else { 1e-12 };
    [v[0] / d, v[1] / d, v[2] / d]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn rotate_point_z(p: Point, cos: f64, sin: f64) -> Point {
    [p[0] * cos - p[1] * sin, p[0] * sin + p[1] * cos, p[2]]
}

fn rotate_vec_z(v: [f64; 3], cos: f64, sin: f64) -> [f64; 3] {
    [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos, v[2]]
}

/// A rigidly z-clocked copy of an umbilic coil (points + supplied frames).
fn clock_umbilic(coil: &Coil, deg: f64) -> Coil {
    let (sin, cos) = deg.to_radians().sin_cos();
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

#[derive(Clone, Copy)]
enum Face {
    /// Recess the inboard radial face by δ (centerline + far face fixed).
    Inboard,
    /// Recess both radial faces by δ/2 (a δ total-depth reduction).
    Symmetric,
}

/// Which jacket dimension(s) the δ sweep shaves. `Depth` follows `Face`; `Width`
/// and `Both` always shave symmetrically (both tangential sides by δ/2), used to
/// find the dimension that actually binds when depth relief does nothing.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Depth,
    Width,
    Both,
    /// Diagnostic: collapse the envelope to a ~0.1 mm wall-less tube on the
    /// umbilic centerline (δ ignored), so the audit reports the centerline's own
    /// penetration into the banana bracket — the δ→∞ limit of any jacket shrink.
    Centerline,
}

/// Half-section (m) of the centerline probe tube; ~0.1 mm square about the spine.
const CENTERLINE_HALF_M: f64 = 5.0e-5;

/// The 8-vertex U-channel profile with independent tangential (`neg_w`/`pos_w`) and
/// radial (`neg_h`/`pos_h`) halves. At `neg_w == pos_w == w` it is byte-identical to
/// geom.rs::profile_with_radial_halves, preserving the δ=0 gate. `(u, v)` =
/// (tangential, radial) metres; the channel opening is on the +radial (`pos_h`) side.
fn profile_with_halves(neg_w: f64, pos_w: f64, neg_h: f64, pos_h: f64, t: f64) -> [(f64, f64); 8] {
    [
        (-neg_w, -neg_h),
        (pos_w, -neg_h),
        (pos_w, pos_h),
        (pos_w - t, pos_h),
        (pos_w - t, -neg_h + t),
        (-neg_w + t, -neg_h + t),
        (-neg_w + t, pos_h),
        (-neg_w, pos_h),
    ]
}

fn signed_volume_x6(positions: &[[f32; 3]], indices: &[u32]) -> f64 {
    indices
        .chunks_exact(3)
        .map(|f| {
            let a = positions[f[0] as usize].map(f64::from);
            let b = positions[f[1] as usize].map(f64::from);
            let c = positions[f[2] as usize].map(f64::from);
            let cross = [
                b[1] * c[2] - b[2] * c[1],
                b[2] * c[0] - b[0] * c[2],
                b[0] * c[1] - b[1] * c[0],
            ];
            a[0] * cross[0] + a[1] * cross[1] + a[2] * cross[2]
        })
        .sum()
}

/// Build the umbilic clearance envelope with a per-ring inboard-face recess,
/// mirroring geom.rs::u_channel_with_frames + its inboard-relief profile exactly.
/// The outer half-extents come from the coil's decoded `#UMBILIC_SECTION` (falling
/// back to the legacy `HALF_W`/`HALF_D` jacket when absent), matching geom's
/// `coil_outer_half_extents`, so a sectioned coil is audited against its real jacket
/// and not the legacy one. `delta_m[i]` is the depth removed at ring `i`; the
/// recessed face is the inboard one (chosen exactly as geom's
/// `u_channel_inboard_relief_with_frames` does), or both faces by δ/2 under
/// `Face::Symmetric`. `delta_m` all-zero reproduces the engine envelope
/// (`u_channel_from_params_framed`) vertex-for-vertex.
fn umbilic_relief_mesh(coil: &Coil, delta_m: &[f64], face: Face, kind: Kind) -> Mesh {
    let points = &coil.points;
    let frames = coil.frames.as_ref().expect("umbilic coil carries frames");
    let (half_w, half_d) = coil
        .section
        .map(|s| (s.jacket_w_m / 2.0, s.jacket_d_m / 2.0))
        .unwrap_or((HALF_W, HALF_D));
    let n = points.len();
    const M: usize = 8;

    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(n * M);
    for i in 0..n {
        let p = points[i];
        let f = frames[i];
        let tang = f.tangential;
        let rad = f.radial;
        let delta = delta_m[i].max(0.0);
        if matches!(kind, Kind::Centerline) {
            let h = CENTERLINE_HALF_M;
            for (u, v) in profile_with_halves(h, h, h, h, 0.0) {
                let x = p[0] + u * tang[0] + v * rad[0];
                let y = p[1] + u * tang[1] + v * rad[1];
                let z = p[2] + u * tang[2] + v * rad[2];
                positions.push([x as f32, y as f32, z as f32]);
            }
            continue;
        }
        // Radial (depth) halves: shaved only when kind touches depth.
        // Recess floors are capped at the coil's own half-extent (`FLOOR.min(half)`)
        // so they clamp only an actual recess (δ>0) and never lift the δ=0 baseline
        // above the section dimension — the δ=0 mesh then reproduces the unfloored
        // engine envelope exactly even for a jacket shallower than the raw floor.
        let (negative_h, positive_h) = if matches!(kind, Kind::Depth | Kind::Both) {
            let depth_floor = MIN_RECESS_HALF_M.min(half_d);
            match face {
                Face::Symmetric => {
                    let h = (half_d - delta / 2.0).max(depth_floor);
                    (h, h)
                }
                Face::Inboard => {
                    let cyl_out = nrm([p[0], p[1], 0.0]);
                    let neg_cyl_out = [-cyl_out[0], -cyl_out[1], -cyl_out[2]];
                    let positive_side_is_inboard = dot(rad, neg_cyl_out) >= 0.0;
                    let recessed = (half_d - delta).max(depth_floor);
                    if positive_side_is_inboard {
                        (half_d, recessed)
                    } else {
                        (recessed, half_d)
                    }
                }
            }
        } else {
            (half_d, half_d)
        };
        // Tangential (width) halves: shaved symmetrically when kind touches width.
        let (neg_w, pos_w) = if matches!(kind, Kind::Width | Kind::Both) {
            let width_floor = MIN_RECESS_HALF_M.min(half_w);
            let w = (half_w - delta / 2.0).max(width_floor);
            (w, w)
        } else {
            (half_w, half_w)
        };
        for (u, v) in profile_with_halves(neg_w, pos_w, negative_h, positive_h, U_CHANNEL_WALL_M) {
            let x = p[0] + u * tang[0] + v * rad[0];
            let y = p[1] + u * tang[1] + v * rad[1];
            let z = p[2] + u * tang[2] + v * rad[2];
            positions.push([x as f32, y as f32, z as f32]);
        }
    }

    let mut indices: Vec<u32> = Vec::with_capacity(n * M * 6);
    for i in 0..n {
        let i2 = (i + 1) % n;
        for j in 0..M {
            let j2 = (j + 1) % M;
            let a = (i * M + j) as u32;
            let b = (i * M + j2) as u32;
            let c = (i2 * M + j2) as u32;
            let d = (i2 * M + j) as u32;
            indices.extend_from_slice(&[a, b, c, a, c, d]);
        }
    }

    if signed_volume_x6(&positions, &indices) < 0.0 {
        for f in indices.chunks_exact_mut(3) {
            f.swap(1, 2);
        }
    }
    Mesh { positions, indices }
}

/// A per-ring δ (metres) plan for one umbilic coil of `n` rings.
fn relief_plan(
    n: usize,
    mode: Mode,
    delta_m: f64,
    centers: &[usize],
    halfwidth: usize,
) -> Vec<f64> {
    match mode {
        Mode::Uniform => vec![delta_m; n],
        Mode::Local => {
            let mut plan = vec![0.0; n];
            for &c in centers {
                // Circular window of ±halfwidth indices around each center.
                for off in -(halfwidth as isize)..=(halfwidth as isize) {
                    let idx = ((c as isize + off).rem_euclid(n as isize)) as usize;
                    plan[idx] = delta_m;
                }
            }
            plan
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Uniform,
    Local,
}

// ------------------------------------------------------------------------- scene

struct UmbilicCoil {
    coil: Coil,
    /// Crossing centers (ring indices) where this coil penetrates a banana at δ=0.
    centers: Vec<usize>,
}

struct Scene {
    banana_meshes: Vec<(String, Mesh)>,
    umbilic: Vec<UmbilicCoil>,
    umbilic_ids: Vec<String>,
    hardware_loaded: bool,
}

impl Scene {
    fn family_is_umbilic(&self, id: &str) -> bool {
        self.umbilic_ids.iter().any(|u| u == id)
    }

    /// Build the full 12-coil envelope set at clocking `deg` with the given relief
    /// applied to each umbilic coil (`face`, `mode`, `delta_m`, `halfwidth`).
    fn coil_meshes(
        &self,
        deg: f64,
        mode: Mode,
        delta_m: f64,
        halfwidth: usize,
        face: Face,
        kind: Kind,
    ) -> Vec<(String, Mesh)> {
        let mut meshes = self.banana_meshes.clone();
        for u in &self.umbilic {
            let clocked = clock_umbilic(&u.coil, deg);
            let plan = relief_plan(clocked.points.len(), mode, delta_m, &u.centers, halfwidth);
            meshes.push((
                clocked.id.clone(),
                umbilic_relief_mesh(&clocked, &plan, face, kind),
            ));
        }
        meshes
    }

    /// Only the two relieved+clocked umbilic envelopes, for the static audit.
    fn umbilic_meshes(
        &self,
        deg: f64,
        mode: Mode,
        delta_m: f64,
        halfwidth: usize,
        face: Face,
        kind: Kind,
    ) -> Vec<(String, Mesh)> {
        self.umbilic
            .iter()
            .map(|u| {
                let clocked = clock_umbilic(&u.coil, deg);
                let plan = relief_plan(clocked.points.len(), mode, delta_m, &u.centers, halfwidth);
                (
                    clocked.id.clone(),
                    umbilic_relief_mesh(&clocked, &plan, face, kind),
                )
            })
            .collect()
    }
}

// --------------------------------------------------------------------- summaries

fn ranking_signed_mm(signed: SignedClearance) -> f32 {
    signed.ranking_mm().unwrap_or(f32::NEG_INFINITY)
}

fn pair_signed_mm(pair: &PairContact) -> f32 {
    ranking_signed_mm(pair.signed_clearance())
}

fn static_signed_mm(t: &HardwareTargetContact) -> f32 {
    ranking_signed_mm(t.signed_clearance())
}

fn severity_name(s: HardwareSeverity) -> &'static str {
    match s {
        HardwareSeverity::Hit => "hit",
        HardwareSeverity::Near => "near",
        HardwareSeverity::Clear => "clear",
    }
}

/// Cross-family + tracked-pair readout at one (clocking, δ) point.
struct AuditRow {
    cross_min_mm: f32,
    binding: (String, String),
    binding_depth_mm: f32,
    second_min_mm: f32,
    second: (String, String),
    umb_umb_min_mm: f32,
    tracked: BTreeMap<String, f32>, // "banana_005|coil1" -> signed mm
}

fn tracked_key(a: &str, b: &str) -> String {
    let (x, y) = if a <= b { (a, b) } else { (b, a) };
    format!("{x}|{y}")
}

fn audit(pairs: &[PairContact], scene: &Scene) -> AuditRow {
    let mut cross: Vec<(f32, &PairContact)> = Vec::new();
    let mut umb_umb_min = f32::INFINITY;
    let mut tracked = BTreeMap::new();
    for pair in pairs {
        let a_umb = scene.family_is_umbilic(&pair.a);
        let b_umb = scene.family_is_umbilic(&pair.b);
        if a_umb ^ b_umb {
            let signed = pair_signed_mm(pair);
            cross.push((signed, pair));
            tracked.insert(tracked_key(&pair.a, &pair.b), signed);
        } else if a_umb && b_umb {
            umb_umb_min = umb_umb_min.min(pair_signed_mm(pair));
        }
    }
    cross.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (cross_min_mm, binding, binding_depth_mm) = match cross.first() {
        Some((s, p)) => (
            *s,
            (p.a.clone(), p.b.clone()),
            p.deepest_mm().unwrap_or(f32::NAN),
        ),
        None => (f32::INFINITY, (String::new(), String::new()), 0.0),
    };
    let (second_min_mm, second) = match cross.get(1) {
        Some((s, p)) => (*s, (p.a.clone(), p.b.clone())),
        None => (f32::INFINITY, (String::new(), String::new())),
    };
    AuditRow {
        cross_min_mm,
        binding,
        binding_depth_mm,
        second_min_mm,
        second,
        umb_umb_min_mm: umb_umb_min,
        tracked,
    }
}

// --------------------------------------------------------------------- CLI/driver

struct Cli {
    banana_path: String,
    umbilic1_path: String,
    umbilic2_path: String,
    mode: Mode,
    halfwidth: usize,
    face: Face,
    kind: Kind,
    deltas: Vec<f64>, // mm
    clockings: Vec<f64>,
    static_deltas: Vec<f64>, // mm
    crossings_coil1: Option<Vec<usize>>,
    crossings_coil2: Option<Vec<usize>>,
    span_probe: bool,
    csv_path: Option<String>,
    static_csv_path: Option<String>,
    span_csv_path: Option<String>,
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = parse_cli(&std::env::args().skip(1).collect::<Vec<_>>())?;

    let banana_text = std::fs::read_to_string(&cli.banana_path)
        .map_err(|e| format!("read bananas '{}': {e}", cli.banana_path))?;
    let banana_name = basename(&cli.banana_path);
    let banana_artifact = decode_boozer_surface_json(&banana_text, banana_name)
        .map_err(|e| format!("decode bananas '{}': {e}", cli.banana_path))?;
    let params = banana_artifact.to_params();
    let banana_set = banana_artifact.to_coil_set();
    let banana_meshes: Vec<(String, Mesh)> = banana_set
        .iter()
        .map(|c| (c.id.clone(), u_channel_from_params_framed(c, &params)))
        .collect();

    let umbilic_coils = vec![
        load_umbilic(&cli.umbilic1_path)?,
        load_umbilic(&cli.umbilic2_path)?,
    ];
    let umbilic_ids: Vec<String> = umbilic_coils.iter().map(|c| c.id.clone()).collect();

    // Measure crossing centers at δ=0, rot 0 (unless overridden): each hit region's
    // representative maps to the nearest umbilic ring index.
    let mut umbilic: Vec<UmbilicCoil> = Vec::new();
    for (k, coil) in umbilic_coils.into_iter().enumerate() {
        let override_centers = if k == 0 {
            &cli.crossings_coil1
        } else {
            &cli.crossings_coil2
        };
        let centers = match override_centers {
            Some(c) => c.clone(),
            None => measure_centers(&coil, &banana_meshes),
        };
        eprintln!("{} crossing centers (ring idx): {:?}", coil.id, centers);
        umbilic.push(UmbilicCoil { coil, centers });
    }

    let scene = Scene {
        banana_meshes,
        umbilic,
        umbilic_ids,
        hardware_loaded: !cli.static_deltas.is_empty(),
    };

    if cli.span_probe {
        return run_span_probe(&scene, &cli);
    }
    run_delta_sweep(&scene, &cli, &params)
}

/// Measure a coil's crossing centers: the nearest ring index to each δ=0 hit
/// region representative, deduplicated within a small index gap.
fn measure_centers(coil: &Coil, banana_meshes: &[(String, Mesh)]) -> Vec<usize> {
    let plan = vec![0.0; coil.points.len()];
    let mesh = umbilic_relief_mesh(coil, &plan, Face::Inboard, Kind::Depth);
    let mut meshes: Vec<(String, Mesh)> = banana_meshes.to_vec();
    meshes.push((coil.id.clone(), mesh));
    let pairs = coil_pair_contacts_with_coil_meshes(&meshes);

    let mut idxs: Vec<usize> = Vec::new();
    for pair in &pairs {
        let involves = pair.a == coil.id || pair.b == coil.id;
        if !involves || !pair.contact.overlapping {
            continue;
        }
        for region in &pair.regions {
            let rep = region.representative.map(f64::from);
            let (mut best, mut best_i) = (f64::INFINITY, 0usize);
            for (i, p) in coil.points.iter().enumerate() {
                let dx = p[0] - rep[0];
                let dy = p[1] - rep[1];
                let dz = p[2] - rep[2];
                let d = dx * dx + dy * dy + dz * dz;
                if d < best {
                    best = d;
                    best_i = i;
                }
            }
            idxs.push(best_i);
        }
    }
    idxs.sort_unstable();
    idxs.dedup_by(|a, b| (*a as isize - *b as isize).abs() <= 3);
    idxs
}

fn run_delta_sweep(
    scene: &Scene,
    cli: &Cli,
    _params: &Params,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut csv = CsvWriter::open(
        cli.csv_path.as_deref(),
        "clocking_deg,mode,face,window_halfwidth,delta_mm,cross_min_signed_mm,binding_a,binding_b,\
         binding_depth_mm,second_min_signed_mm,second_a,second_b,umb_umb_min_signed_mm,\
         d_b005_coil1,d_b006_coil1,d_b009_coil2,d_b010_coil2,near_b003_coil1_gap,near_b004_coil1_gap\n",
    )?;

    let hardware = if scene.hardware_loaded {
        Some(load_static_hardware(HARDWARE_GLB_PATH).map_err(|e| format!("import GLB: {e}"))?)
    } else {
        None
    };
    let mut static_csv = if scene.hardware_loaded {
        Some(CsvWriter::open(
            cli.static_csv_path.as_deref(),
            "clocking_deg,mode,face,delta_mm,coil_id,target_key,target_label,severity,overlapping,\
             gap_mm,depth_mm,signed_clearance_mm\n",
        )?)
    } else {
        None
    };

    let base_mode = match cli.mode {
        Mode::Uniform => "uniform",
        Mode::Local => "local",
    };
    let kind_name = match cli.kind {
        Kind::Depth => "depth",
        Kind::Width => "width",
        Kind::Both => "both",
        Kind::Centerline => "centerline",
    };
    let mode_name = format!("{base_mode}-{kind_name}");
    let face_name = match cli.face {
        Face::Inboard => "inboard",
        Face::Symmetric => "symmetric",
    };

    // Track the binding pair at the smallest δ per clocking, to flag NEW bindings.
    for &deg in &cli.clockings {
        let mut prev_binding: Option<(String, String)> = None;
        for &delta_mm in &cli.deltas {
            let meshes = scene.coil_meshes(
                deg,
                cli.mode,
                delta_mm / M_TO_MM,
                cli.halfwidth,
                cli.face,
                cli.kind,
            );
            let pairs = coil_pair_contacts_with_coil_meshes(&meshes);
            let row = audit(&pairs, scene);

            let g = |a: &str, b: &str| {
                row.tracked
                    .get(&tracked_key(a, b))
                    .copied()
                    .unwrap_or(f32::NAN)
            };
            csv.write(format_args!(
                "{deg:.3},{mode_name},{face_name},{},{delta_mm:.3},{:.4},{},{},{:.4},{:.4},{},{},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4}\n",
                cli.halfwidth,
                row.cross_min_mm, row.binding.0, row.binding.1, row.binding_depth_mm,
                row.second_min_mm, row.second.0, row.second.1, row.umb_umb_min_mm,
                g("banana_005","coil1"), g("banana_006","coil1"),
                g("banana_009","coil2"), g("banana_010","coil2"),
                g("banana_003","coil1"), g("banana_004","coil1"),
            ));

            let new_binding = prev_binding.as_ref().is_some_and(|p| p != &row.binding);
            eprintln!(
                "  clock {deg:6.2}  δ {delta_mm:5.2}  cross-min {:8.3} @ {}⇄{}{}  umb⇄umb {:8.3}",
                row.cross_min_mm,
                row.binding.0,
                row.binding.1,
                if new_binding { "  [NEW BINDING]" } else { "" },
                row.umb_umb_min_mm,
            );
            prev_binding = Some(row.binding.clone());

            if let (Some(hw), Some(scsv)) = (hardware.as_ref(), static_csv.as_mut()) {
                if cli
                    .static_deltas
                    .iter()
                    .any(|d| (d - delta_mm).abs() < 1e-9)
                {
                    let umb = scene.umbilic_meshes(
                        deg,
                        cli.mode,
                        delta_mm / M_TO_MM,
                        cli.halfwidth,
                        cli.face,
                        cli.kind,
                    );
                    let violations = hardware_violations_with_coil_meshes(&umb, hw, STATIC_NEAR_MM);
                    for v in &violations {
                        for t in &v.targets {
                            scsv.write(format_args!(
                                "{deg:.3},{mode_name},{face_name},{delta_mm:.3},{},{},{},{},{},{:.4},{},{:.4}\n",
                                v.coil, t.target_key, t.target_label, severity_name(t.severity()),
                                t.contact.overlapping, t.contact.gap_mm,
                                t.deepest_mm().map(|d| format!("{d:.4}")).unwrap_or_default(),
                                static_signed_mm(t),
                            ));
                        }
                    }
                    let (shell, worst) = static_extrema(&violations);
                    eprintln!("       statics δ {delta_mm:.2}: umbilic shell {shell:.3} mm, worst {worst:.3} mm");
                }
            }
        }
    }

    csv.finish()?;
    if let Some(s) = static_csv {
        s.finish()?;
    }
    println!("delta sweep complete: mode={mode_name} face={face_name} halfwidth={} deltas={} clockings={:?}",
        cli.halfwidth, cli.deltas.len(), cli.clockings);
    Ok(())
}

fn static_extrema(violations: &[HardwareViolation]) -> (f32, f32) {
    let mut shell = f32::INFINITY;
    let mut worst = f32::INFINITY;
    for v in violations {
        for t in &v.targets {
            let s = static_signed_mm(t);
            worst = worst.min(s);
            if t.target_key == SHELL_KEY {
                shell = shell.min(s);
            }
        }
    }
    (shell, worst)
}

/// Diagnostic: at a fixed δ (first of --delta-mm/--delta-sweep) and rot 0, grow a
/// local window (halfwidth 0..--window-halfwidth) independently around EACH
/// crossing center and record that crossing's binding depth — the depth stops
/// improving once the window covers the contact arc, giving the required span.
fn run_span_probe(scene: &Scene, cli: &Cli) -> Result<(), Box<dyn std::error::Error>> {
    let delta_mm = *cli.deltas.first().expect("span probe needs a δ");
    let mut csv = CsvWriter::open(
        cli.span_csv_path.as_deref().or(cli.csv_path.as_deref()),
        "coil_id,crossing_center,delta_mm,window_halfwidth,coil_cross_min_signed_mm,binding_a,binding_b\n",
    )?;
    for (k, u) in scene.umbilic.iter().enumerate() {
        for &center in &u.centers {
            for hw in 0..=cli.halfwidth {
                // Relieve ONLY this one crossing on this one coil.
                let mut meshes = scene.banana_meshes.clone();
                for (kk, uu) in scene.umbilic.iter().enumerate() {
                    let clocked = clock_umbilic(&uu.coil, 0.0);
                    let plan = if kk == k {
                        relief_plan(
                            clocked.points.len(),
                            Mode::Local,
                            delta_mm / M_TO_MM,
                            &[center],
                            hw,
                        )
                    } else {
                        vec![0.0; clocked.points.len()]
                    };
                    meshes.push((
                        clocked.id.clone(),
                        umbilic_relief_mesh(&clocked, &plan, cli.face, cli.kind),
                    ));
                }
                let pairs = coil_pair_contacts_with_coil_meshes(&meshes);
                // This coil's worst cross-family pair.
                let mut best = f32::INFINITY;
                let mut binding = (String::new(), String::new());
                for pair in &pairs {
                    let involves = pair.a == u.coil.id || pair.b == u.coil.id;
                    let cross = involves
                        && (scene.family_is_umbilic(&pair.a) ^ scene.family_is_umbilic(&pair.b));
                    if cross {
                        let s = pair_signed_mm(pair);
                        if s < best {
                            best = s;
                            binding = (pair.a.clone(), pair.b.clone());
                        }
                    }
                }
                csv.write(format_args!(
                    "{},{center},{delta_mm:.3},{hw},{best:.4},{},{}\n",
                    u.coil.id, binding.0, binding.1
                ));
            }
        }
    }
    csv.finish()?;
    println!("span probe complete at δ={delta_mm:.2} mm");
    Ok(())
}

// ------------------------------------------------------------------------ helpers

fn basename(path: &str) -> &str {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
}

fn load_umbilic(path: &str) -> Result<Coil, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read umbilic '{path}': {e}"))?;
    let artifact = decode_umbilic_coil_txt(&text, basename(path))
        .map_err(|e| format!("decode umbilic '{path}': {e}"))?;
    artifact
        .to_coil_set()
        .iter()
        .next()
        .cloned()
        .ok_or_else(|| format!("umbilic '{path}' decoded to no coils"))
}

fn parse_cli(args: &[String]) -> Result<Cli, String> {
    let mut positional = Vec::new();
    let mut mode = Mode::Uniform;
    let mut halfwidth = 0usize;
    let mut face = Face::Inboard;
    let mut kind = Kind::Depth;
    let mut deltas: Option<Vec<f64>> = None;
    let mut clockings = vec![0.0];
    let mut static_deltas = Vec::new();
    let mut crossings_coil1 = None;
    let mut crossings_coil2 = None;
    let mut span_probe = false;
    let mut csv_path = None;
    let mut static_csv_path = None;
    let mut span_csv_path = None;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--mode" => {
                i += 1;
                mode = match val(args, i, a)? {
                    "uniform" => Mode::Uniform,
                    "local" => Mode::Local,
                    o => return Err(format!("bad --mode '{o}'")),
                };
            }
            "--window-halfwidth" => {
                i += 1;
                halfwidth = val(args, i, a)?
                    .parse()
                    .map_err(|e| format!("--window-halfwidth: {e}"))?;
            }
            "--face" => {
                i += 1;
                face = match val(args, i, a)? {
                    "inboard" => Face::Inboard,
                    "symmetric" => Face::Symmetric,
                    o => return Err(format!("bad --face '{o}'")),
                };
            }
            "--kind" => {
                i += 1;
                kind = match val(args, i, a)? {
                    "depth" => Kind::Depth,
                    "width" => Kind::Width,
                    "both" => Kind::Both,
                    "centerline" => Kind::Centerline,
                    o => return Err(format!("bad --kind '{o}'")),
                };
            }
            "--delta-mm" => {
                i += 1;
                deltas = Some(vec![parse_f64("--delta-mm", val(args, i, a)?)?]);
            }
            "--delta-sweep" => {
                i += 1;
                deltas = Some(parse_sweep(val(args, i, a)?)?);
            }
            "--clockings" => {
                i += 1;
                clockings = parse_list(val(args, i, a)?)?;
            }
            "--static-deltas" => {
                i += 1;
                static_deltas = parse_list(val(args, i, a)?)?;
            }
            "--crossings-coil1" => {
                i += 1;
                crossings_coil1 = Some(parse_usize_list(val(args, i, a)?)?);
            }
            "--crossings-coil2" => {
                i += 1;
                crossings_coil2 = Some(parse_usize_list(val(args, i, a)?)?);
            }
            "--span-probe" => span_probe = true,
            "--csv" => {
                i += 1;
                csv_path = Some(val(args, i, a)?.to_string());
            }
            "--static-csv" => {
                i += 1;
                static_csv_path = Some(val(args, i, a)?.to_string());
            }
            "--span-csv" => {
                i += 1;
                span_csv_path = Some(val(args, i, a)?.to_string());
            }
            _ if a.starts_with("--") => return Err(format!("unknown flag: {a}")),
            _ => positional.push(a.clone()),
        }
        i += 1;
    }
    if positional.len() != 3 {
        return Err(format!(
            "expected 3 positional args <bananas.json> <u1.txt> <u2.txt>, got {}",
            positional.len()
        ));
    }
    if matches!(mode, Mode::Local) && halfwidth == 0 && !span_probe {
        return Err("--mode local requires --window-halfwidth > 0".to_string());
    }
    let deltas = deltas.ok_or("need --delta-mm or --delta-sweep")?;
    Ok(Cli {
        banana_path: positional[0].clone(),
        umbilic1_path: positional[1].clone(),
        umbilic2_path: positional[2].clone(),
        mode,
        halfwidth,
        face,
        kind,
        deltas,
        clockings,
        static_deltas,
        crossings_coil1,
        crossings_coil2,
        span_probe,
        csv_path,
        static_csv_path,
        span_csv_path,
    })
}

fn val<'a>(args: &'a [String], i: usize, flag: &str) -> Result<&'a str, String> {
    args.get(i)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} requires a value"))
}
fn parse_f64(label: &str, v: &str) -> Result<f64, String> {
    v.parse().map_err(|e| format!("parse {label} '{v}': {e}"))
}
fn parse_list(spec: &str) -> Result<Vec<f64>, String> {
    spec.split(',')
        .map(|s| parse_f64("list", s.trim()))
        .collect()
}
fn parse_usize_list(spec: &str) -> Result<Vec<usize>, String> {
    spec.split(',')
        .map(|s| {
            s.trim()
                .parse::<usize>()
                .map_err(|e| format!("usize '{s}': {e}"))
        })
        .collect()
}
fn parse_sweep(spec: &str) -> Result<Vec<f64>, String> {
    let p: Vec<&str> = spec.split(':').collect();
    if p.len() != 3 {
        return Err(format!("--delta-sweep expects A:B:S, got '{spec}'"));
    }
    let (a, b, s) = (
        parse_f64("A", p[0])?,
        parse_f64("B", p[1])?,
        parse_f64("S", p[2])?,
    );
    if s <= 0.0 || b < a {
        return Err("--delta-sweep needs S>0 and B>=A".to_string());
    }
    let n = ((b - a) / s).round() as i64;
    Ok((0..=n.max(0)).map(|k| a + s * k as f64).collect())
}

// ---------------------------------------------------------------------------- CSV

struct CsvWriter {
    sink: Option<(std::io::BufWriter<std::fs::File>, String)>,
    buf: String,
}
impl CsvWriter {
    fn open(path: Option<&str>, header: &str) -> Result<CsvWriter, String> {
        let sink = match path {
            Some(p) => {
                if let Some(parent) = std::path::Path::new(p).parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("mkdir '{}': {e}", parent.display()))?;
                    }
                }
                let mut w = std::io::BufWriter::new(
                    std::fs::File::create(p).map_err(|e| format!("create '{p}': {e}"))?,
                );
                w.write_all(header.as_bytes())
                    .map_err(|e| format!("write header '{p}': {e}"))?;
                Some((w, p.to_string()))
            }
            None => None,
        };
        Ok(CsvWriter {
            sink,
            buf: String::new(),
        })
    }
    fn write(&mut self, args: std::fmt::Arguments) {
        let Some((w, path)) = self.sink.as_mut() else {
            return;
        };
        self.buf.clear();
        let _ = self.buf.write_fmt(args);
        w.write_all(self.buf.as_bytes())
            .unwrap_or_else(|e| panic!("write '{path}': {e}"));
    }
    fn finish(mut self) -> Result<(), String> {
        if let Some((w, path)) = self.sink.as_mut() {
            w.flush().map_err(|e| format!("flush '{path}': {e}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbt_clearance_core::{UmbilicSection, WireLayout};

    #[test]
    fn unknown_overlap_cannot_pass_a_zero_mm_gate() {
        assert!(
            ranking_signed_mm(SignedClearance::PenetrationDepthUnavailable) < 0.0,
            "the old unwrap_or(0.0) fold made -0.0 >= 0 true"
        );
        assert!(ranking_signed_mm(SignedClearance::PenetrationDepthLowerBoundOnly(0.1)) < 0.0);
        assert!(ranking_signed_mm(SignedClearance::ExactSeparation(0.5)) >= 0.0);
        assert!(
            !SignedClearance::PenetrationDepthLowerBoundOnly(0.0).meets_threshold(0.0),
            "LowerBoundOnly(0) ranks as -0.0; IEEE -0.0 >= 0 must not YES"
        );
    }

    /// A tiny closed umbilic coil (unit square in z=0, outward-radial frames)
    /// carrying floor143's audited 24 × 7 mm section — deliberately distinct from the
    /// legacy 27.58 × 16.26 mm jacket, so the test pins the section as the envelope
    /// source rather than the fallback constants.
    fn floor143_coil() -> Coil {
        Coil {
            id: "coil1".to_string(),
            points: vec![
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [-1.0, 0.0, 0.0],
                [0.0, -1.0, 0.0],
            ],
            frames: Some(vec![
                Frame {
                    tangent: [0.0, 1.0, 0.0],
                    radial: [1.0, 0.0, 0.0],
                    tangential: [0.0, 0.0, 1.0],
                },
                Frame {
                    tangent: [-1.0, 0.0, 0.0],
                    radial: [0.0, 1.0, 0.0],
                    tangential: [0.0, 0.0, 1.0],
                },
                Frame {
                    tangent: [0.0, -1.0, 0.0],
                    radial: [-1.0, 0.0, 0.0],
                    tangential: [0.0, 0.0, 1.0],
                },
                Frame {
                    tangent: [1.0, 0.0, 0.0],
                    radial: [0.0, -1.0, 0.0],
                    tangential: [0.0, 0.0, 1.0],
                },
            ]),
            section: Some(UmbilicSection {
                jacket_w_m: 0.024,
                jacket_d_m: 0.007,
                wire_layout: WireLayout::SingleLayer,
                wire_count: 5,
            }),
        }
    }

    #[test]
    fn delta_zero_relief_mesh_matches_section_driven_engine_envelope() {
        // The δ=0 honesty gate: at zero recess the locally-rebuilt relief mesh must
        // equal the engine's umbilic envelope vertex-for-vertex. With a sectioned
        // coil this holds only when the relief builder reads the section (24×7 mm),
        // not the legacy jacket (27.58×16.26 mm) — the exact regression this guards.
        // Fails before the fix (relief built the legacy jacket), passes after.
        let coil = floor143_coil();
        let params = Params::default();
        let zero = vec![0.0; coil.points.len()];

        let relief = umbilic_relief_mesh(&coil, &zero, Face::Inboard, Kind::Depth);
        let engine = u_channel_from_params_framed(&coil, &params);

        assert_eq!(
            relief.positions, engine.positions,
            "δ=0 relief vertices must match the section-driven engine envelope"
        );
        assert_eq!(
            relief.indices, engine.indices,
            "δ=0 relief topology must match the engine envelope"
        );
    }

    #[test]
    fn delta_zero_gate_holds_for_section_shallower_than_the_depth_floor() {
        // A 6 mm jacket → half_d = 0.003 m, below MIN_RECESS_HALF_M = 0.0031. The
        // recess floor must not lift the δ=0 baseline above the section depth, or the
        // audit would silently measure against a deeper jacket than the engine builds.
        let mut coil = floor143_coil();
        coil.section = Some(UmbilicSection {
            jacket_w_m: 0.024,
            jacket_d_m: 0.006,
            wire_layout: WireLayout::SingleLayer,
            wire_count: 5,
        });
        let params = Params::default();
        let zero = vec![0.0; coil.points.len()];

        let relief = umbilic_relief_mesh(&coil, &zero, Face::Inboard, Kind::Depth);
        let engine = u_channel_from_params_framed(&coil, &params);

        assert_eq!(
            relief.positions, engine.positions,
            "δ=0 gate must hold even when the section is shallower than MIN_RECESS_HALF_M"
        );
    }

    #[test]
    fn depth_relief_actually_recesses_the_floor143_section() {
        // Regression for the P1: floor143's half-depth (3.5 mm) sits above the wall
        // limit (3.1 mm), so a small δ must genuinely recess the inboard face — not be
        // clamped straight back to the baseline. With the old legacy-tuned floor
        // (3.5 mm == half_d) every δ produced the δ=0 mesh, so this assert_ne failed.
        let coil = floor143_coil();
        let zero = vec![0.0; coil.points.len()];
        // 0.2 mm recess, inside the 0.4 mm inboard headroom (3.5 → 3.1 mm).
        let recessed = vec![0.0002; coil.points.len()];

        let base = umbilic_relief_mesh(&coil, &zero, Face::Inboard, Kind::Depth);
        let shaved = umbilic_relief_mesh(&coil, &recessed, Face::Inboard, Kind::Depth);

        assert_ne!(
            base.positions, shaved.positions,
            "depth relief must change the floor143 mesh, not be clamped to baseline"
        );
    }
}
