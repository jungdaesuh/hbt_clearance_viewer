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
    ///
    /// Uses the TOTAL radial depth and is centerline-symmetric: it does not model
    /// `bracket_d_offset_mm`. An offset section's outboard reach is
    /// `bracket_d_mm/2 + bracket_d_offset_mm`, so read this as an analytic bound
    /// on the frame, not as the offset solid's true outboard extent. The
    /// mesh-based signed penetration in `interference` does model the offset.
    pub outboard_fits: bool,
    /// Smallest coil↔shell gap across all coils.
    pub shell_min: f64,
    /// Worst-case as-built coil↔shell gap: `shell_min - bracket_d_mm`.
    ///
    /// Centerline-symmetric like [`ClearanceReport::outboard_fits`], and likewise
    /// blind to `bracket_d_offset_mm`.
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
/// No-neighbour sentinel: for fewer than 2 coils there is no pair to measure, so
/// `cc`/`cc_min` stay `f64::INFINITY` and `cc_pair`/`cc_loc` stay `["",""]`/`None`.
/// This intentionally DIVERGES from the JS reference, which uses a finite `1e9`
/// sentinel — `INFINITY`/`None` is the cleaner, unambiguous representation of "no
/// neighbour". The two agree for every N≥2 case (every sentinel is overwritten by
/// a real measured pair before it is read), so parity holds for all real inputs;
/// they differ only in the degenerate 0-or-1-coil report. `wall`/`shell` are
/// per-coil analytic figures and are finite regardless of coil count.
pub fn compute(coils: &CoilSet, params: &Params) -> ClearanceReport {
    compute_grouped(coils, params, None)
}

/// [`compute`] for a multi-design scene: `groups[i]` is coil `i`'s loaded-design
/// identity, and a coil↔coil pair is measured only under the multi-design audit
/// rule — same design, or different family ([`crate::CoilAuditKey`]'s rule,
/// restated here for the analytic path so the HUD `cc` and the swept-solid
/// report agree about which pairs exist). Without this, a scene holding several
/// variants of one design reported `cc` between a coil and its own variant
/// stacked on top of it — a meaningless, wildly negative as-built number.
///
/// `None` measures every pair: the single-design behavior, bit-identical to the
/// historical [`compute`]. A coil left with no audited partner keeps the
/// no-neighbour `INFINITY` sentinel documented on [`compute`].
///
/// # Panics
/// If `groups` is `Some` and its length differs from the coil count.
pub fn compute_grouped(
    coils: &CoilSet,
    params: &Params,
    groups: Option<&[u32]>,
) -> ClearanceReport {
    let cs: Vec<&crate::coils::Coil> = coils.iter().collect();
    let n = cs.len();
    if let Some(groups) = groups {
        assert_eq!(groups.len(), n, "one design group per coil");
    }
    // Single source of truth for the rule: the same predicate the swept-solid
    // report applies, so the HUD and the report can never disagree about which
    // pairs exist.
    let pair_measured = |a: usize, b: usize| match groups {
        None => true,
        Some(groups) => crate::interference::CoilAuditKey::pair_audited(
            crate::interference::CoilAuditKey {
                design: groups[a],
                family: cs[a].family(),
            },
            crate::interference::CoilAuditKey {
                design: groups[b],
                family: cs[b].family(),
            },
        ),
    };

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
            if !pair_measured(a, b) {
                continue;
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coils::Coil;

    /// A single coil has no other coil to pair with, so the coil↔coil sentinel
    /// stays at its "no neighbour" value (INFINITY / empty / None) while the
    /// per-coil analytic wall/shell figures are still measured (finite).
    #[test]
    fn single_coil_has_no_neighbour() {
        // One coil near the winding surface (R0 = 0.976 m), two points so the
        // centerline is non-degenerate.
        let coils = CoilSet::from_coils(vec![Coil {
            id: "solo".to_string(),
            points: vec![[0.976, 0.0, 0.0], [0.0, 0.976, 0.0]],
            frames: None,
            section: None,
        }]);
        let report = compute(&coils, &Params::default());

        assert!(
            report.cc_min.is_infinite(),
            "no pair -> cc_min stays INFINITY"
        );
        assert_eq!(report.cc_pair, ["".to_string(), "".to_string()]);
        assert!(report.cc_loc.is_none());

        let (_, pc) = &report.per[0];
        assert!(
            pc.cc.is_infinite(),
            "the lone coil has no neighbour distance"
        );
        assert!(pc.wall.is_finite(), "wall is a per-coil analytic figure");
        assert!(pc.shell.is_finite(), "shell is a per-coil analytic figure");
    }
}
