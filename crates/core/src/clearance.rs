use crate::coils::{CoilSet, Point};
use crate::params::Params;

/// Red/amber/green band for an as-built coil↔coil margin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Green,
    Amber,
    Red,
}

impl Status {
    /// Bucket an as-built margin (mm of room left past the bracket width) into
    /// the viewer's bands: < 10 mm red, < 25 mm amber, else green.
    fn from_margin(margin_mm: f64) -> Self {
        if margin_mm < 10.0 {
            Status::Red
        } else if margin_mm < 25.0 {
            Status::Amber
        } else {
            Status::Green
        }
    }

    /// Lowercase tag matching the reference (`"green"` / `"amber"` / `"red"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Green => "green",
            Status::Amber => "amber",
            Status::Red => "red",
        }
    }
}

/// Per-coil clearance summary; all distances in millimetres.
#[derive(Debug, Clone, PartialEq)]
pub struct PerCoil {
    /// Nearest centerline distance to any other coil.
    pub cc: f64,
    /// Id of that nearest neighbour (empty if the coil has no neighbour).
    pub cc_with: String,
    /// Analytic room between the centerline and the vessel wall (vessel as an
    /// ideal circular torus), minimised over the coil's points.
    pub wall: f64,
    /// Analytic gap between the centerline and the conducting shell, minimised
    /// over the coil's points.
    pub shell: f64,
    /// As-built coil↔coil band, from `cc - bracket_w_mm`.
    pub status: Status,
}

/// Full clearance report for a coil set; all distances in millimetres.
#[derive(Debug, Clone, PartialEq)]
pub struct ClearanceReport {
    /// Per-coil summaries, in the coil set's iteration order.
    pub per: Vec<(String, PerCoil)>,
    /// Smallest centerline coil↔coil distance across all pairs.
    pub cc_min: f64,
    /// The two coil ids realising `cc_min`, in iteration order (`["",""]` if <2 coils).
    pub cc_pair: [String; 2],
    /// The two centerline points realising `cc_min` (`None` if <2 coils).
    pub cc_loc: Option<[Point; 2]>,
    /// Worst-case as-built coil↔coil gap: `cc_min - bracket_w_mm`.
    pub cc_asbuilt: f64,
    /// Smallest coil↔wall room across all coils.
    pub wall_min: f64,
    /// Whether a frame fits purely outboard: `bracket_d_mm < wall_min`.
    pub outboard_fits: bool,
    /// Smallest coil↔shell gap across all coils.
    pub shell_min: f64,
    /// Worst-case as-built coil↔shell gap: `shell_min - bracket_d_mm`.
    pub shell_asbuilt: f64,
}

/// Cylindrical radius `sqrt(x² + y²)` — distance from the machine's central axis.
fn cyl_r(p: Point) -> f64 {
    p[0].hypot(p[1])
}

/// Euclidean distance between two 3-D points. Computed as a plain root of the
/// squared-component sum; the reference uses `Math.hypot`, which agrees to well
/// within the sub-ULP scale and far below any meaningful clearance difference.
fn dist(a: Point, b: Point) -> f64 {
    let (dx, dy, dz) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Compute all clearances for `coils` under `params`, in millimetres. Faithful
/// port of the viewer's `clearances()`; pinned against its Node output in
/// `tests/parity.rs`.
///
/// - coil↔wall / coil↔shell: analytic toroidal distances, the vessel and shell
///   treated as ideal circular tori, minimised over centerline points.
/// - coil↔coil: minimum centerline point-to-point distance between coils.
/// - "as-built" figures subtract the full bracket width/depth — a worst case
///   (real metal-to-metal gap needs swept-solid geometry, added later).
///
/// A coil with no other coil to compare against keeps an infinite `cc`.
pub fn compute(coils: &CoilSet, params: &Params) -> ClearanceReport {
    let cs: Vec<&crate::coils::Coil> = coils.iter().collect();
    let n = cs.len();

    // Per-coil wall + shell: independent of the other coils.
    let mut per: Vec<PerCoil> = cs
        .iter()
        .map(|coil| {
            let mut wall = f64::INFINITY;
            let mut shell = f64::INFINITY;
            for &p in &coil.points {
                let r = cyl_r(p);
                let z = p[2];
                let w = (params.vessel_a - (r - params.vessel_r0).hypot(z)) * 1000.0;
                let s = ((r - params.shell_r0).hypot(z) - params.shell_a) * 1000.0;
                wall = wall.min(w);
                shell = shell.min(s);
            }
            PerCoil {
                cc: f64::INFINITY,
                cc_with: String::new(),
                wall,
                shell,
                status: Status::Green,
            }
        })
        .collect();

    // Coil↔coil nearest centerline pair, by brute force over point pairs. With a
    // handful of coils of ~hundreds of points this is trivially fast.
    let mut cc_min = f64::INFINITY;
    let mut cc_pair = [String::new(), String::new()];
    let mut cc_loc: Option<[Point; 2]> = None;
    for a in 0..n {
        for b in (a + 1)..n {
            let mut best = f64::INFINITY;
            let (mut bi, mut bj) = (0usize, 0usize);
            for (i, &pa) in cs[a].points.iter().enumerate() {
                for (j, &pb) in cs[b].points.iter().enumerate() {
                    let d = dist(pa, pb);
                    if d < best {
                        best = d;
                        bi = i;
                        bj = j;
                    }
                }
            }
            best *= 1000.0;
            if best < per[a].cc {
                per[a].cc = best;
                per[a].cc_with = cs[b].id.clone();
            }
            if best < per[b].cc {
                per[b].cc = best;
                per[b].cc_with = cs[a].id.clone();
            }
            if best < cc_min {
                cc_min = best;
                cc_pair = [cs[a].id.clone(), cs[b].id.clone()];
                cc_loc = Some([cs[a].points[bi], cs[b].points[bj]]);
            }
        }
    }

    for pc in &mut per {
        pc.status = Status::from_margin(pc.cc - params.bracket_w_mm);
    }

    let wall_min = per.iter().map(|p| p.wall).fold(f64::INFINITY, f64::min);
    let shell_min = per.iter().map(|p| p.shell).fold(f64::INFINITY, f64::min);

    ClearanceReport {
        per: cs.iter().map(|c| c.id.clone()).zip(per).collect(),
        cc_min,
        cc_pair,
        cc_loc,
        cc_asbuilt: cc_min - params.bracket_w_mm,
        wall_min,
        outboard_fits: params.bracket_d_mm < wall_min,
        shell_min,
        shell_asbuilt: shell_min - params.bracket_d_mm,
    }
}
