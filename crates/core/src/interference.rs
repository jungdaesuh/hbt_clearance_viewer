//! True swept-solid surface-to-surface interference (Phase 5, the headline new
//! capability) — the parry3d complement to the analytic [`crate::clearance`]
//! engine.
//!
//! Where [`crate::clearance::compute`] reports a *centerline* coil↔coil distance
//! minus a worst-case bracket width, this engine measures the real gap between
//! the as-built U-channel metal envelopes ([`crate::geom::u_channel_from_params`])
//! and the machine structures. parry3d's BVH makes the all-pairs sweep cheap.
//!
//! ## Units
//! Inputs are in **metres** (the coil/GLB frame); every reported gap is in
//! **millimetres** (`metres × 1000`), matching the analytic engine's outputs.
//!
//! ## IO-free by design
//! The core never reads files or knows about glTF: callers supply the vessel and
//! shell as plain [`crate::geom::Mesh`] data (the app from Bevy's GLB loader, the
//! test from the `gltf` dev-dependency). Both the coils and the supplied meshes
//! are assumed to live in the **same physical metre frame**, so every parry query
//! uses [`Pose::IDENTITY`] — no transform is applied here.
//!
//! ## What `overlapping` / `gap_mm` mean
//! Each [`Contact`] comes from [`surface_contact`], a per-triangle walk of one
//! mesh against the other's BVH (NOT parry's composite TriMesh↔TriMesh
//! `closest_points`, which collapses the second mesh to one AABB per BVH leaf and
//! so misses shallow crossings on the large structures — see [`surface_contact`]
//! for the failure and the verification):
//! - `overlapping = true` iff any triangle pair intersects (inclusive-AABB BVH
//!   walk + exact triangle SAT, [`triangle_hits_mesh`]).
//! - `gap_mm` is the surface-to-surface separation, in mm: `0.0` when the
//!   surfaces touch or penetrate, the nearest disjoint triangle-pair distance
//!   otherwise. Pairs beyond the witness margin (impossible for in-envelope
//!   HBT geometry) keep the exact-distance contract through an unbounded
//!   nearest-pair pass (see [`contact_between`]).
//! - `witness` holds the two closest surface points (metres) when the surfaces
//!   are disjoint but within the search margin; it is `None` when they intersect
//!   (no single closest pair) or lie beyond the margin.
//!
//! ### On penetration depth and contact regions
//! `gap_mm` reports `0.0` for an overlap; depth is reported separately because
//! no single parry query gives an honest solid-overlap depth for thin
//! interpenetrating shells (and parry 0.28's trimesh queries are unreliable on
//! these meshes anyway — see [`surface_contact`]). Instead each coil↔hardware
//! **hit** carries
//! [`HardwareTargetContact::regions`]: one [`ContactRegion`] per connected
//! patch of coil triangles crossing the target surface (a thin-wall pass gets
//! one region; a wall thicker than the coil tessellation's axial spacing may
//! resolve its entry and exit faces as two regions, each honestly bounded —
//! the clustering connects crossing triangles only, never the buried span),
//! each with a representative point on the
//! coil surface (metres) and `deepest_mm` — the deepest coil vertex of the
//! penetrating component that region bounds, classified inside/outside via the
//! target's ORIENTED pseudo-normals and measured to the target surface. On the
//! canonical HBT-EP set the as-built U-channel brackets (20 mm deep) bind the
//! vacuum-vessel inner wall, which the coil centerline sits only ~7 mm inside —
//! the analytic engine already flags this as `outboard_fits = false`, and here
//! it shows up as true surface-overlap regions with honest depths.

use crate::coils::{CoilFamily, CoilSet};
use crate::geom::{self, coil_assembly_from_params_framed};
use crate::hardware_targets::HardwareGroup;
use crate::params::Params;
use crate::tri_geom;

use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::{Real, Vector};
use parry3d::partitioning::BvhNode;
use parry3d::query::{PointQuery, PointQueryWithLocation};
use parry3d::shape::{TriMesh, TriMeshBuilderError, TriMeshFlags, Triangle};
use std::cell::Cell;
use std::cmp::Ordering as CmpOrdering;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// How far apart (metres) two surfaces may be and still have their closest
/// points reported. Set well past the machine's full extent (HBT-EP spans ~2.6 m
/// across), so any non-intersecting pair — even diametrically opposed coils —
/// always yields a witness. This only governs witness availability: a pair beyond
/// the margin still gets its exact gap from an unbounded nearest-pair pass with no
/// witness (see [`contact_between`]).
const WITNESS_MARGIN_M: Real = 10.0;
/// Positive coil↔hardware gap below this threshold is an amber near miss.
pub const HARDWARE_NEAR_MISS_MM: f32 = 5.0;
/// Positive coil↔coil gap below this threshold is an amber near miss in
/// selected-pair views. The band intentionally matches hardware near-misses.
pub const COIL_COIL_NEAR_MISS_MM: f32 = HARDWARE_NEAR_MISS_MM;
/// Maximum depth claimed for the non-watertight CAD vessel before treating the
/// pseudo-normal walk as an open-surface artifact. Real HBT vessel contacts found
/// by the direct all-vertex probe are below 3 mm; the bracket cross-section is
/// the physical scale, while synthetic open sheets can run away by hundreds of mm.
const OPEN_VESSEL_DEPTH_CAP_MM: f32 = 25.0;
/// Maximum coil-surface vertices sampled when placing a marker for an
/// intersecting coil↔hardware pair. Classification still uses exact parry
/// surface queries; this only bounds diagnostic-marker placement cost.
const MAX_OVERLAP_MARKER_VERTEX_SAMPLES: usize = 256;

/// Two closest surface points of a contact, in **metres** (the input frame).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Witness {
    /// Closest point on the first surface (`a`).
    pub on_a: [f32; 3],
    /// Closest point on the second surface (`b`).
    pub on_b: [f32; 3],
}

/// One surface-to-surface clearance result; `gap_mm` in **millimetres**.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Contact {
    /// Minimum surface-to-surface separation, mm. `0.0` when the surfaces touch
    /// or interpenetrate (see the module docs on `overlapping`).
    pub gap_mm: f32,
    /// The two closest surface points (metres); `None` when overlapping or when
    /// the surfaces are farther apart than the witness search margin.
    pub witness: Option<Witness>,
    /// `true` iff the two triangle-mesh surfaces actually intersect.
    pub overlapping: bool,
}

/// A coil↔coil clearance, tagged with both coil ids.
#[derive(Debug, Clone, PartialEq)]
pub struct PairContact {
    pub a: String,
    pub b: String,
    pub contact: Contact,
    /// Connected overlap regions with per-region penetration depth, the
    /// concatenation of both sweep directions (`a` into `b` then `b` into `a`);
    /// always empty unless the pair overlaps. Populated exactly as the coil↔hardware
    /// path populates [`HardwareTargetContact::regions`] — same [`contact_regions`]
    /// clustering and [`region_depth_mm`] walk — with both coil envelopes as
    /// containment targets because coil↔coil penetration is asymmetric (see
    /// [`Self::deepest_mm`]).
    pub regions: Vec<ContactRegion>,
}

impl PairContact {
    /// Largest [`ContactRegion::deepest_mm`] across this pair's regions, in
    /// **millimetres**; `None` when the pair is disjoint (no regions) or no region
    /// carries a depth. Because [`regions`](Self::regions) concatenates both sweep
    /// directions, this max is the honest symmetric penetration: one coil can bury
    /// deeper into the other than the reverse, and the deeper direction is the one
    /// that binds.
    pub fn deepest_mm(&self) -> Option<f32> {
        self.regions
            .iter()
            .filter_map(|region| region.deepest_mm)
            .reduce(f32::max)
    }

    /// Whether [`Self::deepest_mm`] is a **lower bound** on the true penetration
    /// rather than an exact figure: true whenever a depth is present. Unlike
    /// [`HardwareTargetContact::depth_is_lower_bound`], which is only a lower bound on
    /// a *non-convex* target, a coil↔coil depth is *unconditionally* a lower bound
    /// when present. Each coil envelope is a closed toroidal sweep
    /// ([`coil_assembly_from_params_framed`]) and so is never convex, and
    /// [`region_depth_mm`]'s vertex-sampled distance to the nearest surface of a
    /// non-convex target under-states the true intrusion (a concave wall can sit
    /// nearer than the entered face). The regions already carry both sweep
    /// directions, so [`Self::deepest_mm`] is the symmetric max and remains a floor on
    /// the real penetration. (A convex caller-supplied envelope — an analytic test
    /// cube — actually gets an exact figure; reporting it as a floor stays true,
    /// just conservative.) `false` when there is no depth — a near miss carries
    /// nothing to qualify.
    pub fn depth_is_lower_bound(&self) -> bool {
        self.deepest_mm().is_some()
    }

    /// Signed-clearance contract for this coil↔coil pair (`+gap`, never fake `-0.0`).
    ///
    /// Disjoint pairs are exact separations. A present coil↔coil depth is always a
    /// lower bound ([`Self::depth_is_lower_bound`]); a hit with no depth stays
    /// unresolved instead of collapsing to `-0.0`.
    pub fn signed_clearance(&self) -> SignedClearance {
        if !self.contact.overlapping {
            return SignedClearance::ExactSeparation(self.contact.gap_mm);
        }
        match self.deepest_mm() {
            None => SignedClearance::PenetrationDepthUnavailable,
            Some(depth_mm) => SignedClearance::PenetrationDepthLowerBoundOnly(depth_mm),
        }
    }
}

/// Severity bucket for one as-built coil↔coil contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoilPairSeverity {
    Hit,
    Near,
    Clear,
}

impl CoilPairSeverity {
    pub fn from_contact(contact: &Contact) -> Self {
        if contact.overlapping || contact.gap_mm <= 0.0 {
            Self::Hit
        } else if contact.gap_mm <= COIL_COIL_NEAR_MISS_MM {
            Self::Near
        } else {
            Self::Clear
        }
    }
}

/// A coil↔structure (vessel or shell) clearance, tagged with the coil id.
#[derive(Debug, Clone, PartialEq)]
pub struct StructureContact {
    pub coil: String,
    pub contact: Contact,
}

/// Per-coil boolean overlap of one coil's as-built U-channel against the static
/// hardware, broken down by named target surface. Boolean only — the cheap "does
/// it touch, and what?" signal for hardware-contact coloring and triage logs;
/// carries no `gap_mm`/witness (see [`hardware_contacts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareContact {
    /// Scene coil id (matches the coil id the app renders and tags).
    pub coil: String,
    /// Labels of the hardware targets this coil's U-channel intersects, in the
    /// caller-supplied target order; empty when the coil is clear of everything.
    pub touching: Vec<String>,
}

impl HardwareContact {
    /// Whether this coil touches any static hardware at all.
    pub fn overlapping(&self) -> bool {
        !self.touching.is_empty()
    }
}

/// Static hardware target mesh supplied by the app/reporters.
#[derive(Debug, Clone, PartialEq)]
pub struct HardwareTarget {
    /// Stable machine-readable target key (`vessel`, `sensors`, ...).
    pub key: String,
    /// Human-readable target label for UI/log display.
    pub label: String,
    /// Target surface in the shared physical metre frame.
    pub mesh: geom::Mesh,
}

impl HardwareTarget {
    pub fn new(
        key: impl Into<String>,
        label: impl Into<String>,
        mesh: geom::Mesh,
    ) -> HardwareTarget {
        HardwareTarget {
            key: key.into(),
            label: label.into(),
            mesh,
        }
    }
}

/// Severity of a loaded coil's contact with static hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareSeverity {
    Clear,
    Near,
    Hit,
}

/// One connected patch of a coil's surface overlapping a hardware target
/// (see the module docs on penetration depth and contact regions).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContactRegion {
    /// A point on the region, in **metres** (physical z-up frame): the mean of
    /// the region's intersecting-coil-triangle centroids, pulled back onto the
    /// nearest of those triangles so it lies on the coil surface. Always present.
    pub representative: [f32; 3],
    /// Deepest coil-vertex penetration into the target within the connected
    /// penetrating component this region bounds, in **millimetres** (≥ 0).
    /// `None` when the target's depth policy suppresses the number: generic
    /// open surfaces are not containment volumes, and the non-watertight vessel
    /// path also suppresses a bounded walk if it exceeds the vessel cap — see
    /// [`region_depth_mm`].
    pub deepest_mm: Option<f32>,
}

/// One coil↔hardware-target record with witness data when parry can provide it.
#[derive(Debug, Clone, PartialEq)]
pub struct HardwareTargetContact {
    pub target_key: String,
    pub target_label: String,
    pub contact: Contact,
    pub severity: HardwareSeverity,
    /// Marker witness for visual callouts. For disjoint pairs this is the
    /// closest-points witness; for hits it is anchored at the deepest region's
    /// representative (or, if no region was confirmed, a bounded coil-surface
    /// projection marker near the intersecting region).
    pub marker: Option<Witness>,
    /// Connected overlap regions, one per contiguous patch of the coil surface
    /// crossing this target (a thin-wall pass yields one region; the entry and
    /// exit faces of a wall thicker than the coil tessellation's axial spacing
    /// may resolve separately — see the module docs); always empty for near
    /// misses and clear pairs.
    pub regions: Vec<ContactRegion>,
    /// Whether the target is a convex polyhedron ([`is_convex`], computed once at
    /// build). Always `false` for an open/non-watertight target, since convexity is
    /// only computed when watertight. When a depth is present, this is what
    /// distinguishes an exact figure from a lower bound — see
    /// [`Self::depth_is_lower_bound`].
    pub target_convex: bool,
}

/// Honest signed surface clearance for one coil↔hardware pair.
///
/// Positive values are exact disjoint-surface separations. Negative values are
/// emitted only when the overlap depth is exact. An overlap whose depth is
/// unavailable or merely a lower bound stays explicitly unresolved instead of
/// being collapsed to the misleading value `-0.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SignedClearance {
    ExactSeparation(f32),
    ExactPenetration(f32),
    PenetrationDepthUnavailable,
    PenetrationDepthLowerBoundOnly(f32),
}

impl SignedClearance {
    /// Exact signed clearance in millimetres, when the geometry supports one.
    pub fn exact_mm(self) -> Option<f32> {
        match self {
            Self::ExactSeparation(gap_mm) | Self::ExactPenetration(gap_mm) => Some(gap_mm),
            Self::PenetrationDepthUnavailable | Self::PenetrationDepthLowerBoundOnly(_) => None,
        }
    }

    /// Ranking/CSV millimetres: exact values as-is, lower bounds as `-depth`.
    /// Unavailable depth is `None` — never `0.0`.
    pub fn ranking_mm(self) -> Option<f32> {
        match self {
            Self::ExactSeparation(value_mm) | Self::ExactPenetration(value_mm) => Some(value_mm),
            Self::PenetrationDepthLowerBoundOnly(depth_mm) => Some(-depth_mm),
            Self::PenetrationDepthUnavailable => None,
        }
    }

    /// Exact signed millimetres meet `threshold_mm`; unresolved or lower-bound-only
    /// penetration never does.
    pub fn meets_threshold(self, threshold_mm: f32) -> bool {
        self.exact_mm()
            .is_some_and(|value_mm| value_mm >= threshold_mm)
    }

    /// Status token for reporters/CSV. Each variant has its own name; inexact
    /// penetration is not collapsed.
    pub fn status_name(self) -> &'static str {
        match self {
            Self::ExactSeparation(_) => "EXACT_SEPARATION",
            Self::ExactPenetration(_) => "EXACT_PENETRATION",
            Self::PenetrationDepthUnavailable => "PENETRATION_DEPTH_UNAVAILABLE",
            Self::PenetrationDepthLowerBoundOnly(_) => "PENETRATION_DEPTH_LOWER_BOUND_ONLY",
        }
    }

    /// Fail-closed minimum: inexact penetration poisons any exact separation, so a
    /// mixed set cannot look like a clear gap. Mixing a lower bound with an exact
    /// penetration keeps a lower bound at the worse (larger) depth.
    pub fn min_fail_closed(self, other: Self) -> Self {
        match (self, other) {
            (Self::PenetrationDepthUnavailable, _) | (_, Self::PenetrationDepthUnavailable) => {
                Self::PenetrationDepthUnavailable
            }
            (Self::PenetrationDepthLowerBoundOnly(a), Self::PenetrationDepthLowerBoundOnly(b)) => {
                Self::PenetrationDepthLowerBoundOnly(a.max(b))
            }
            (Self::PenetrationDepthLowerBoundOnly(bound_mm), Self::ExactPenetration(signed_mm))
            | (Self::ExactPenetration(signed_mm), Self::PenetrationDepthLowerBoundOnly(bound_mm)) => {
                Self::PenetrationDepthLowerBoundOnly(bound_mm.max(-signed_mm))
            }
            (Self::PenetrationDepthLowerBoundOnly(bound_mm), Self::ExactSeparation(_))
            | (Self::ExactSeparation(_), Self::PenetrationDepthLowerBoundOnly(bound_mm)) => {
                Self::PenetrationDepthLowerBoundOnly(bound_mm)
            }
            (Self::ExactSeparation(a), Self::ExactSeparation(b)) => Self::ExactSeparation(a.min(b)),
            (Self::ExactPenetration(a), Self::ExactPenetration(b)) => {
                Self::ExactPenetration(a.min(b))
            }
            (Self::ExactSeparation(_), pen @ Self::ExactPenetration(_))
            | (pen @ Self::ExactPenetration(_), Self::ExactSeparation(_)) => pen,
        }
    }

    /// Total order for ranking: larger is safer. Exact separations outrank every
    /// overlap. Exact penetrations and lower-bound depths share a class ordered by
    /// signed millimetres; unavailable depth ranks last.
    pub fn safer_cmp(self, other: Self) -> CmpOrdering {
        fn rank(value: SignedClearance) -> (u8, f32) {
            match value {
                SignedClearance::ExactSeparation(gap_mm) => (3, gap_mm),
                SignedClearance::ExactPenetration(signed_mm) => (2, signed_mm),
                SignedClearance::PenetrationDepthLowerBoundOnly(depth_mm) => (2, -depth_mm),
                SignedClearance::PenetrationDepthUnavailable => (0, f32::NEG_INFINITY),
            }
        }
        let (class_a, key_a) = rank(self);
        let (class_b, key_b) = rank(other);
        class_a.cmp(&class_b).then_with(|| key_a.total_cmp(&key_b))
    }
}

impl HardwareTargetContact {
    pub fn severity(&self) -> HardwareSeverity {
        self.severity
    }

    /// Largest [`ContactRegion::deepest_mm`] across this record's regions, in
    /// **millimetres**; `None` when no regions carry a trustworthy depth — i.e.
    /// near misses (no regions), suppressed open surfaces, or a capped vessel walk
    /// that exceeded the artifact bound (see [`ContactRegion::deepest_mm`]).
    pub fn deepest_mm(&self) -> Option<f32> {
        self.regions
            .iter()
            .filter_map(|region| region.deepest_mm)
            .reduce(f32::max)
    }

    /// Whether [`Self::deepest_mm`] is a **lower bound** rather than an exact
    /// figure: true exactly when a depth is present and the target is non-convex.
    /// [`region_depth_mm`] measures each penetrating coil vertex to the *nearest*
    /// target surface; on a convex target that nearest point is the foot of the
    /// perpendicular onto the entered face, so the figure is tight, but a non-convex
    /// target can present a concave wall nearer than the entry surface, so the same
    /// measurement can only under-state the true penetration. `false` when there is
    /// no depth (a near miss, or suppressed open-surface depth): there is nothing
    /// to qualify. A bounded non-watertight vessel depth is non-convex by policy, so
    /// this reports it as a lower bound.
    pub fn depth_is_lower_bound(&self) -> bool {
        self.deepest_mm().is_some() && !self.target_convex
    }

    /// Signed-clearance contract for this exact pair (`+gap`, `-depth`).
    pub fn signed_clearance(&self) -> SignedClearance {
        if !self.contact.overlapping {
            return SignedClearance::ExactSeparation(self.contact.gap_mm);
        }
        match self.deepest_mm() {
            None => SignedClearance::PenetrationDepthUnavailable,
            Some(depth_mm) if self.depth_is_lower_bound() => {
                SignedClearance::PenetrationDepthLowerBoundOnly(depth_mm)
            }
            Some(depth_mm) => SignedClearance::ExactPenetration(-depth_mm),
        }
    }
}

/// Rich per-coil hardware result used by the viewer panel, hit-region markers,
/// hardware tinting, and exact offline reporters.
#[derive(Debug, Clone, PartialEq)]
pub struct HardwareViolation {
    /// Scene coil id (matches the coil id the app renders and tags).
    pub coil: String,
    /// Target records selected by the producing API. [`hardware_violations`]
    /// retains hit/near targets only; [`hardware_clearances`] retains every
    /// target, including clear pairs beyond the diagnostic band.
    pub targets: Vec<HardwareTargetContact>,
}

impl HardwareViolation {
    /// Whether this coil's report contains any hit against a static hardware target.
    pub fn overlapping(&self) -> bool {
        self.targets
            .iter()
            .any(|target| target.severity() == HardwareSeverity::Hit)
    }

    /// Highest severity over this coil's target records.
    pub fn severity(&self) -> HardwareSeverity {
        if self.overlapping() {
            HardwareSeverity::Hit
        } else if self
            .targets
            .iter()
            .any(|target| target.severity() == HardwareSeverity::Near)
        {
            HardwareSeverity::Near
        } else {
            HardwareSeverity::Clear
        }
    }

    /// Labels of hit hardware targets only; used by legacy callers that intentionally
    /// ignore near misses.
    pub fn touching_labels(&self) -> Vec<String> {
        self.targets
            .iter()
            .filter(|target| target.severity() == HardwareSeverity::Hit)
            .map(|target| target.target_label.clone())
            .collect()
    }

    /// Smallest retained target gap in mm, if this record has any targets.
    pub fn worst_gap_mm(&self) -> Option<f32> {
        self.targets
            .iter()
            .map(|target| target.contact.gap_mm)
            .reduce(f32::min)
    }
}

/// Full surface-to-surface interference report; every distance in **mm**.
#[derive(Debug, Clone, PartialEq)]
pub struct InterferenceReport {
    /// Coils audited conductor-only because their replayed accessories
    /// penetrate their own conductor: `(coil id, [(accessory, penetrating
    /// vertices)])`. NON-CONSERVATIVE for gaps — the missing clamps stand
    /// 30.9–35.9 mm proud of the conductor on the generating design — which is
    /// why this is report data every consumer can surface, not a log line
    /// somewhere. Empty on the parametric paths.
    pub degraded: DegradedCoils,
    /// Every **audited** coil↔coil pair, in iteration order. On the
    /// single-design paths that is all `C(n, 2)` of them; on the multi-design
    /// path ([`MachineShapes::machine_report_with_audit_coils`]) same-family
    /// cross-design pairs are not audited ([`CoilAuditKey::pair_audited`]) and
    /// are absent here.
    pub coil_coil: Vec<PairContact>,
    /// Each coil vs the vacuum vessel.
    pub coil_vessel: Vec<StructureContact>,
    /// Each coil vs the conducting shell.
    pub coil_shell: Vec<StructureContact>,
    /// Smallest coil↔coil gap across all **audited** pairs (`+∞` when no pair
    /// is audited: fewer than two coils, or every pair excluded by
    /// [`CoilAuditKey::pair_audited`]).
    pub cc_min_mm: f32,
    /// The two coil ids realising `cc_min_mm` (`["", ""]` when no pair is audited).
    pub cc_min_pair: [String; 2],
    /// Smallest coil↔vessel gap (`+∞` if no coils).
    pub vessel_min_mm: f32,
    /// Smallest coil↔shell gap (`+∞` if no coils).
    pub shell_min_mm: f32,
}

/// The centerline point and nearest CAD-surface point that realise one deviation
/// maximum, both in metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviationWitness {
    /// Coil centerline point.
    pub centerline: [f32; 3],
    /// Nearest point on the CAD STEP surface.
    pub surface: [f32; 3],
}

/// Per-coil centerline → CAD STEP surface deviation, in **millimetres**.
#[derive(Debug, Clone, PartialEq)]
pub struct CadCoilDeviation {
    pub coil: String,
    pub mean_mm: f32,
    pub max_mm: f32,
    pub max_witness: Option<DeviationWitness>,
}

/// Full CAD overlay deviation report, in **millimetres**.
#[derive(Debug, Clone, PartialEq)]
pub struct CadDeviationReport {
    pub per_coil: Vec<CadCoilDeviation>,
    pub mean_mm: f32,
    pub max_mm: f32,
    pub max_coil: String,
}

/// Why a CAD centerline→surface deviation report could not be computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CadDeviationError {
    NonNumericCadSurface { name: String },
    InvalidCadTriMesh { name: String, error: String },
    NonNumericCoilId { id: String },
    MissingCadSurface { coil: String },
}

impl fmt::Display for CadDeviationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CadDeviationError::NonNumericCadSurface { name } => {
                write!(f, "CAD surface name must end in a numeric coil id: {name}")
            }
            CadDeviationError::InvalidCadTriMesh { name, error } => {
                write!(f, "CAD coil TriMesh for {name}: {error}")
            }
            CadDeviationError::NonNumericCoilId { id } => {
                write!(f, "simsopt coil id must be numeric: {id}")
            }
            CadDeviationError::MissingCadSurface { coil } => {
                write!(f, "no CAD STEP surface for simsopt coil {coil}")
            }
        }
    }
}

impl std::error::Error for CadDeviationError {}

/// Why a plain geometry mesh could not be converted into a parry [`TriMesh`].
#[derive(Debug)]
pub enum MeshToTriMeshError {
    IncompleteTriangleIndex { index_count: usize },
    InvalidTriMesh(TriMeshBuilderError),
}

impl fmt::Display for MeshToTriMeshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MeshToTriMeshError::IncompleteTriangleIndex { index_count } => write!(
                f,
                "mesh index buffer length {index_count} is not divisible by 3"
            ),
            MeshToTriMeshError::InvalidTriMesh(error) => write!(f, "{error:?}"),
        }
    }
}

impl std::error::Error for MeshToTriMeshError {}

/// Metres → millimetres, matching the analytic engine's reporting unit.
const M_TO_MM: f32 = 1000.0;

/// Convert a [`geom::Mesh`] into the vertex/triangle buffers parry's `TriMesh`
/// constructors expect: `[f32; 3]` vertices to parry's `Vector` (`glam::Vec3`
/// under the default `f32` build) and the flat `Vec<u32>` index list to a
/// `Vec<[u32; 3]>` triangle list. A trailing partial triangle is rejected;
/// dropping those indices would under-report physical surface area and can
/// hide clearance contacts.
fn trimesh_buffers(mesh: &geom::Mesh) -> Result<(Vec<Vector>, Vec<[u32; 3]>), MeshToTriMeshError> {
    if mesh.indices.len() % 3 != 0 {
        return Err(MeshToTriMeshError::IncompleteTriangleIndex {
            index_count: mesh.indices.len(),
        });
    }

    let vertices: Vec<Vector> = mesh
        .positions
        .iter()
        .map(|&[x, y, z]| Vector::new(x, y, z))
        .collect();
    let indices: Vec<[u32; 3]> = mesh
        .indices
        .chunks_exact(3)
        .map(|f| [f[0], f[1], f[2]])
        .collect();
    Ok((vertices, indices))
}

/// Build a parry [`TriMesh`] from a [`geom::Mesh`] (see [`trimesh_buffers`] for
/// the conversion and its partial-triangle rejection).
///
/// `TriMesh::new` is fallible (it validates the index buffer); the error is
/// propagated honestly rather than unwrapped.
pub fn trimesh_from_mesh(mesh: &geom::Mesh) -> Result<TriMesh, MeshToTriMeshError> {
    let (vertices, indices) = trimesh_buffers(mesh)?;
    TriMesh::new(vertices, indices).map_err(MeshToTriMeshError::InvalidTriMesh)
}

/// [`trimesh_from_mesh`] with [`TriMeshFlags::ORIENTED`], for static-hardware
/// **target** meshes: the flag precomputes pseudo-normals once at build time,
/// which is what makes `PointProjection::is_inside` winding-derived — the
/// containment signal [`region_depth_mm`] classifies coil vertices with.
///
/// API footgun, measured on parry3d 0.28 with a unit cube: only
/// `project_local_point_and_get_location` and `contains_local_point` honor the
/// pseudo-normals. Plain `project_local_point` returns `is_inside == false`
/// for an interior point even on an ORIENTED mesh, so any containment check
/// routed through it is silently vacuous
/// (parry3d 0.28.0, `src/query/point/point_composite_shape.rs`). The flag
/// changes no vertex/index data, so distance/closest-point results are
/// identical to a plain build. On a non-watertight target the classification
/// degrades to the nearest-face winding test (still the locally correct sign
/// for a wall crossing), never to a silent failure.
pub(crate) fn oriented_target_trimesh(mesh: &geom::Mesh) -> Result<TriMesh, MeshToTriMeshError> {
    let (vertices, indices) = trimesh_buffers(mesh)?;
    TriMesh::with_flags(vertices, indices, TriMeshFlags::ORIENTED)
        .map_err(MeshToTriMeshError::InvalidTriMesh)
}

/// Lower bound on the gap (metres) between two AABBs: the distance from the
/// origin to their Minkowski difference. Zero when they overlap, never an
/// over-estimate of the true contents-to-contents distance. Because a child
/// node's AABB is contained in its parent's, this bound is monotone down a BVH —
/// the property that makes it a sound `leaf_pairs` pruning predicate (and it is
/// the bound parry's own composite dispatch uses, parry3d 0.28.0).
fn aabb_gap(a: &Aabb, b: &Aabb) -> Real {
    Aabb {
        mins: b.mins - a.maxs,
        maxs: b.maxs - a.mins,
    }
    .distance_to_origin()
}

/// One parry triangle's vertices promoted to the exact-f64 representation the
/// [`crate::tri_geom`] predicates consume.
fn tri_verts_f64(tri: &Triangle) -> [[f64; 3]; 3] {
    let f64v = |p: Vector| [p.x as f64, p.y as f64, p.z as f64];
    [f64v(tri.a), f64v(tri.b), f64v(tri.c)]
}

/// Whether triangle `tri` intersects mesh `b`: the target BVH yields every
/// triangle whose AABB touches `tri`'s (inclusive, so a coplanar touch counts),
/// each confirmed with the exact f64 [`crate::tri_geom::tri_tri_intersect`] (NOT
/// parry's primitive `intersection_test`, which under-detects shallow crossings
/// on sliver triangles — see [`surface_contact`]).
fn triangle_hits_mesh(tri: &Triangle, b: &TriMesh) -> bool {
    let verts = tri_verts_f64(tri);
    b.bvh()
        .intersect_aabb(&tri.local_aabb())
        .any(|part_id| tri_geom::tri_tri_intersect(verts, tri_verts_f64(&b.triangle(part_id))))
}

/// Whether two meshes' surfaces intersect: a simultaneous BVH descent
/// (`Bvh::leaf_pairs`) yields only triangle pairs whose AABBs overlap — mutual
/// pruning, never the O(|a|·|b|) all-pairs sweep — each confirmed with the exact
/// f64 [`crate::tri_geom::tri_tri_intersect`].
fn meshes_overlap(a: &TriMesh, b: &TriMesh) -> bool {
    a.bvh()
        .leaf_pairs(b.bvh(), |n1: &BvhNode, n2: &BvhNode| {
            n1.aabb().intersects(&n2.aabb())
        })
        .any(|(i, j)| {
            tri_geom::tri_tri_intersect(
                tri_verts_f64(&a.triangle(i)),
                tri_verts_f64(&b.triangle(j)),
            )
        })
}

/// Nearest disjoint surface gap (metres) and its witness within `max_margin_m`,
/// or `None` when the surfaces are disjoint beyond it. One simultaneous BVH
/// descent (`Bvh::leaf_pairs`) whose admit predicate is `aabb_gap < running
/// best`: the iterator evaluates it lazily as it *expands* a node pair, so each
/// improvement to the best gap prunes the subtree pairs not yet expanded that can
/// no longer beat it (a node-pair's AABB gap lower-bounds its leaves'). It does
/// not retroactively drop node pairs already on the traversal's worklist — those
/// are simply skipped when popped — so pruning is mutual and self-tightening but
/// depth-first, not best-first. Still O(near-surface), not O(|a|·|b|), in a
/// single pass with no re-traversal; correctness is unaffected (an
/// already-stacked pair that can't improve the best is discarded on pop).
fn nearest_within(a: &TriMesh, b: &TriMesh, max_margin_m: Real) -> Option<(Real, Witness)> {
    let best_gap = Cell::new(max_margin_m);
    let mut best_witness: Option<Witness> = None;
    for (i, j) in a.bvh().leaf_pairs(b.bvh(), |n1: &BvhNode, n2: &BvhNode| {
        aabb_gap(&n1.aabb(), &n2.aabb()) < best_gap.get()
    }) {
        let (gap_m, on_a, on_b) = tri_geom::tri_tri_distance(
            tri_verts_f64(&a.triangle(i)),
            tri_verts_f64(&b.triangle(j)),
        );
        let gap_m = gap_m as f32;
        if gap_m < best_gap.get() {
            best_gap.set(gap_m);
            best_witness = Some(Witness {
                on_a: f64_to_f32(on_a),
                on_b: f64_to_f32(on_b),
            });
        }
    }
    best_witness.map(|witness| (best_gap.get(), witness))
}

/// Smallest exact triangle-pair distance (+ witness) over **every** leaf pair, by
/// one unpruned simultaneous BVH descent. Only [`contact_between`]'s beyond-margin
/// fallback uses it, on the (necessarily small) far-apart fixture meshes.
fn nearest_leaf_pair_unpruned(a: &TriMesh, b: &TriMesh) -> Option<(Real, Witness)> {
    let mut best: Option<(Real, Witness)> = None;
    for (i, j) in a.bvh().leaf_pairs(b.bvh(), |_: &BvhNode, _: &BvhNode| true) {
        let (gap_m, on_a, on_b) = tri_geom::tri_tri_distance(
            tri_verts_f64(&a.triangle(i)),
            tri_verts_f64(&b.triangle(j)),
        );
        let gap_m = gap_m as f32;
        if best.is_none_or(|(current, _)| gap_m < current) {
            best = Some((
                gap_m,
                Witness {
                    on_a: f64_to_f32(on_a),
                    on_b: f64_to_f32(on_b),
                },
            ));
        }
    }
    best
}

/// Reliable surface-to-surface contact between two world-frame parry triangle
/// meshes within `margin_m` metres.
///
/// This replaces parry 0.28's composite TriMesh↔TriMesh `closest_points`, which
/// computes its result by collapsing the *other* mesh to a single AABB at every
/// BVH leaf of the first (`closest_points_composite_shape_shape`, parry3d
/// 0.28.0). On the large HBT structures (the 140 k-triangle vacuum vessel, the
/// 31 k-triangle sensor arrays) that lost resolution makes the query miss
/// shallow surface crossings: real coil↔vessel intersections were reported as
/// sub-millimetre near misses, and swapping the argument order changed the gap —
/// a query contradicting itself. parry's *primitive* `Triangle` queries are no
/// better on these meshes' sliver triangles (its `intersection_test` found 0 of
/// 22 real crossings; its `closest_points` erred by up to ~18 mm per pair). So
/// the geometry here is exact f64 [`crate::tri_geom`] (Möller intersection +
/// Ericson distance, verified against python-fcl and an independent f64 arbiter
/// on the byte-identical buffers); parry contributes only its sound AABB-BVH
/// spatial index, walked pairwise by [`meshes_overlap`] / [`nearest_within`].
///
/// Returns `Some` overlap (`gap 0`, no witness) if any triangle pair intersects,
/// `Some` near contact (`gap_mm` + witness) for the closest disjoint pair within
/// `margin_m`, or `None` when the surfaces are disjoint beyond `margin_m`.
/// `margin_m` must be strictly positive.
fn surface_contact(a: &TriMesh, b: &TriMesh, margin_m: Real) -> Option<Contact> {
    debug_assert!(margin_m > 0.0, "surface_contact margin must be positive");
    if meshes_overlap(a, b) {
        return Some(Contact {
            gap_mm: 0.0,
            witness: None,
            overlapping: true,
        });
    }
    nearest_within(a, b, margin_m).map(|(gap_m, witness)| Contact {
        gap_mm: gap_m * M_TO_MM,
        witness: Some(witness),
        overlapping: false,
    })
}

/// An exact-f64 point from [`crate::tri_geom`] narrowed back to the engine's f32
/// witness frame.
fn f64_to_f32(p: [f64; 3]) -> [f32; 3] {
    [p[0] as f32, p[1] as f32, p[2] as f32]
}

/// Compute a [`Contact`] between two world-frame parry triangle meshes:
/// [`surface_contact`] at the full [`WITNESS_MARGIN_M`]. A pair at or beyond that
/// margin (the witness search uses an exclusive `< margin`, so a gap of exactly
/// `WITNESS_MARGIN_M` already falls through — impossible for in-envelope HBT
/// geometry anyway; only the synthetic far-field fixtures reach it) keeps the
/// documented exact-`gap_mm` contract through one unpruned BVH-pair pass over
/// those (necessarily small) meshes, with no witness — identical to the report
/// this engine has always produced there.
fn contact_between(a: &TriMesh, b: &TriMesh) -> Contact {
    surface_contact(a, b, WITNESS_MARGIN_M).unwrap_or_else(|| {
        let (gap_m, _) = nearest_leaf_pair_unpruned(a, b)
            .expect("non-empty meshes always have a finite nearest-surface pair");
        Contact {
            gap_mm: gap_m * M_TO_MM,
            witness: None,
            overlapping: false,
        }
    })
}

/// Map `f` over `items`, preserving input order, fanned out across the
/// platform's CPU cores with scoped threads pulling work from a shared atomic
/// index (the per-item parry queries vary wildly in cost, so static chunking
/// would load-imbalance). Serial when the platform reports one core or none —
/// which covers wasm — keeping the core crate dependency-free and wasm-safe.
/// A panic in `f` propagates to the caller.
fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let workers = std::thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(1)
        .min(items.len());
    if workers <= 1 {
        return items.iter().map(f).collect();
    }

    let next = AtomicUsize::new(0);
    let mut indexed: Vec<(usize, R)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut chunk = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(i) else {
                            break;
                        };
                        chunk.push((i, f(item)));
                    }
                    chunk
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("par_map worker panicked"))
            .collect()
    });
    indexed.sort_unstable_by_key(|&(i, _)| i);
    indexed.into_iter().map(|(_, r)| r).collect()
}

/// Marker witness for visual diagnostics. Disjoint pairs use the closest-points
/// witness from [`contact_between`]. Intersecting pairs use a bounded
/// surface-vertex projection so real HBT assembly meshes do not pay for a second
/// full trimesh↔trimesh contact query just to place a marker.
fn contact_marker(a: &TriMesh, b: &TriMesh, contact: Contact) -> Option<Witness> {
    if let Some(witness) = contact.witness {
        return Some(witness);
    }
    if !contact.overlapping {
        return None;
    }

    overlap_marker_by_projection(a, b)
}

fn overlap_marker_by_projection(a: &TriMesh, b: &TriMesh) -> Option<Witness> {
    let vertices = a.vertices();
    let step = vertices
        .len()
        .checked_div(MAX_OVERLAP_MARKER_VERTEX_SAMPLES)
        .unwrap_or(0)
        .max(1);
    vertices
        .iter()
        .step_by(step)
        .map(|on_a| {
            let projected = b.project_local_point(*on_a, false);
            let distance_squared = (projected.point - *on_a).length_squared();
            (
                distance_squared,
                Witness {
                    on_a: on_a.to_array(),
                    on_b: projected.point.to_array(),
                },
            )
        })
        .min_by(|(a_distance, _), (b_distance, _)| a_distance.total_cmp(b_distance))
        .map(|(_, witness)| witness)
}

/// Per-coil accessory-degrade verdicts, as carried by
/// [`InterferenceReport::degraded`]: `(coil id, [(accessory name, penetrating
/// vertex count)])`.
pub type DegradedCoils = Vec<(String, Vec<(String, usize)>)>;

/// Which pairs a multi-design scene audits.
///
/// Two alternative banana designs are never installed together, so a
/// cross-design banana↔banana pair is physically meaningless — and in a scene
/// holding several variants of one design those phantom pairs dominated report
/// cost (600 of 780 pairs, including ~135 deep self-overlap "hits" between a
/// coil and its own variant, each driving a worst-case penetration walk). A
/// banana↔umbilic pair, by contrast, is exactly the cross-check multi-design
/// loading exists for: one banana design plus one umbilic design *will*
/// coexist on the machine.
///
/// Hence the rule: a pair is audited iff the coils share a design, or their
/// families differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoilAuditKey {
    /// Opaque loaded-design identifier; equal values mean "same design".
    pub design: u32,
    /// Hardware family, the cross-design coexistence signal.
    pub family: CoilFamily,
}

impl CoilAuditKey {
    /// Whether the pair `(a, b)` is audited: same design, or different family.
    pub fn pair_audited(a: Self, b: Self) -> bool {
        a.design == b.design || a.family != b.family
    }
}

/// One coil as the multi-design report audits it: its scene id, its prebuilt
/// [`ORIENTED`](oriented_coil_trimesh) trimesh (shareable across report jobs, so
/// an incremental design drop does not rebuild every visible coil), and its
/// [`CoilAuditKey`].
#[derive(Clone)]
pub struct AuditCoil {
    pub id: String,
    pub trimesh: Arc<TriMesh>,
    pub key: CoilAuditKey,
    /// This coil's accessory-clash verdict
    /// ([`crate::geom::CoilAssembly::clashing_accessories`]): non-empty means
    /// the audited solid was degraded to conductor-only and the report must
    /// say so ([`InterferenceReport::degraded`]).
    pub clashing_accessories: Vec<(String, usize)>,
}

/// The ORIENTED coil-envelope trimesh build, exposed so callers can cache it:
/// pseudo-normal construction over a dense measured-shape sweep is the
/// expensive part of a report job, and it is pure in the mesh.
pub fn oriented_coil_trimesh(mesh: &geom::Mesh) -> Result<TriMesh, MeshToTriMeshError> {
    oriented_target_trimesh(mesh)
}

/// Audit keys for a single-design coil set: one shared design id, real
/// families. Every pair stays audited (same design), which is exactly the
/// historical single-design behavior.
fn single_design_keys(coils: &CoilSet) -> Vec<CoilAuditKey> {
    coils
        .iter()
        .map(|c| CoilAuditKey {
            design: 0,
            family: c.family(),
        })
        .collect()
}

/// Audit keys for callers that supply bare envelope meshes with no identity:
/// one design, one family — all pairs audited, the historical behavior.
fn same_design_keys(n: usize) -> Vec<CoilAuditKey> {
    vec![
        CoilAuditKey {
            design: 0,
            family: CoilFamily::Banana,
        };
        n
    ]
}

/// Build one as-built coil-assembly [`TriMesh`] per coil (via
/// [`coil_assembly_from_params_framed`]), tagged with the coil id. Shared by
/// [`interference`] and [`hardware_contacts`] so both check the exact same
/// swept-solid geometry. The framed sweep means a coil that ships its own design
/// frame (umbilic) is checked against hardware in its true orientation, while a
/// frame-less coil (banana) gets the winding-axis envelope unchanged — the single
/// place a coil's provenance enters the clearance engine.
///
/// Each U-channel is built [`ORIENTED`](oriented_target_trimesh) so it can double
/// as a containment **target** in the coil↔coil penetration-depth walk
/// ([`coil_pair_contacts_from_trimeshes`] measures each coil into the other via
/// [`contact_regions`], which requires the target's pseudo-normals). The flag adds
/// those pseudo-normals but changes no vertex/index data, so every gap, overlap,
/// and witness result is identical to a plain build.
///
/// # Panics
/// If a coil assembly fails [`TriMesh`] construction. The swept section comes from
/// the golden-pinned [`coil_assembly_from_params_framed`], which always emits a
/// closed manifold, so this only fires on a genuinely degenerate coil.
fn coil_trimeshes(
    coils: &CoilSet,
    params: &Params,
) -> (Vec<(String, Arc<TriMesh>)>, DegradedCoils) {
    let mut degraded = Vec::new();
    let trimeshes = coils
        .iter()
        .map(|c| {
            let assembly = coil_assembly_from_params_framed(c, params);
            if !assembly.clashing_accessories.is_empty() {
                degraded.push((c.id.clone(), assembly.clashing_accessories.clone()));
            }
            // A degraded assembly already built its own ORIENTED trimesh for
            // the clash check, and its mesh IS the checked conductor — reuse
            // it instead of paying the dominant build cost a second time.
            let tm =
                assembly.oriented.unwrap_or_else(|| {
                    Arc::new(oriented_target_trimesh(&assembly.mesh).unwrap_or_else(|e| {
                        panic!("coil assembly TriMesh for coil {}: {e:?}", c.id)
                    }))
                });
            (c.id.clone(), tm)
        })
        .collect();
    (trimeshes, degraded)
}

/// [`coil_trimeshes`] for caller-supplied envelope meshes: likewise built
/// [`ORIENTED`](oriented_target_trimesh) so a supplied coil serves both as the
/// query surface and as a containment target for coil↔coil depth.
fn coil_trimeshes_from_meshes(coil_meshes: &[(String, geom::Mesh)]) -> Vec<(String, Arc<TriMesh>)> {
    coil_meshes
        .iter()
        .map(|(coil_id, mesh)| {
            let tm = oriented_target_trimesh(mesh)
                .unwrap_or_else(|e| panic!("coil envelope TriMesh for coil {coil_id}: {e:?}"));
            (coil_id.clone(), Arc::new(tm))
        })
        .collect()
}

/// True surface-to-surface interference for `coils` against the supplied machine
/// structures, all in **millimetres** out / **metres** in.
///
/// Builds an as-built U-channel [`TriMesh`] per coil (via
/// [`u_channel_from_params`]) plus one each for `vessel` and `shell`, then:
/// - **coil↔coil**: all `C(n, 2)` pairs (parry's BVH keeps this cheap);
/// - **coil↔vessel** and **coil↔shell**: each coil vs that structure;
///
/// aggregating the per-category minima.
///
/// # Panics
/// If any coil U-channel or the vessel/shell mesh fails [`TriMesh`] construction
/// (a degenerate / empty buffer). The U-channels come from the golden-pinned
/// [`u_channel_from_params`], which always emits a closed manifold, so this
/// surfaces only a genuinely malformed caller-supplied vessel/shell mesh.
pub fn interference(
    coils: &CoilSet,
    params: &Params,
    vessel: &geom::Mesh,
    shell: &geom::Mesh,
) -> InterferenceReport {
    let (coil_meshes, degraded) = coil_trimeshes(coils, params);

    let vessel_tm = trimesh_from_mesh(vessel).unwrap_or_else(|e| panic!("vessel TriMesh: {e:?}"));
    let shell_tm = trimesh_from_mesh(shell).unwrap_or_else(|e| panic!("shell TriMesh: {e:?}"));

    interference_from_trimeshes(
        &coil_meshes,
        &single_design_keys(coils),
        degraded,
        &vessel_tm,
        &shell_tm,
    )
}

/// Every as-built coil↔coil pair in iteration order, independent of machine
/// structure meshes.
pub fn coil_pair_contacts(coils: &CoilSet, params: &Params) -> Vec<PairContact> {
    coil_pair_contacts_grouped(coils, params, &single_design_keys(coils))
}

/// [`coil_pair_contacts`] under explicit [`CoilAuditKey`]s — the multi-design
/// pair rule for callers that compute pairs synchronously (the pairs panel's
/// fallback path), so no surface can show pairs the report would not audit.
///
/// Discards the degrade verdicts: acceptable ONLY for a transient stand-in
/// whose authoritative surfacing arrives with the async report
/// ([`InterferenceReport::degraded`] feeds the HUD). Anything that *prints*
/// gaps must use [`coil_pair_contacts_with_degraded`] instead.
///
/// # Panics
/// If `keys.len()` differs from the coil count.
pub fn coil_pair_contacts_grouped(
    coils: &CoilSet,
    params: &Params,
    keys: &[CoilAuditKey],
) -> Vec<PairContact> {
    let (coil_meshes, _degraded) = coil_trimeshes(coils, params);
    coil_pair_contacts_from_trimeshes(&coil_meshes, keys)
}

/// [`coil_pair_contacts`] that also returns the degrade verdicts
/// ([`InterferenceReport::degraded`]'s shape) instead of discarding them — for
/// offline audit tools whose output would otherwise silently omit that the
/// clamps were dropped.
pub fn coil_pair_contacts_with_degraded(
    coils: &CoilSet,
    params: &Params,
) -> (Vec<PairContact>, DegradedCoils) {
    let (coil_meshes, degraded) = coil_trimeshes(coils, params);
    (
        coil_pair_contacts_from_trimeshes(&coil_meshes, &single_design_keys(coils)),
        degraded,
    )
}

/// Every coil↔coil pair over caller-supplied envelope meshes, in iteration order.
/// Use this when the coil metal is not the canonical [`Params`] U-channel (analytic
/// fixtures, or externally-built envelopes); all meshes must already share one metre
/// frame. The machine-structure-free companion to
/// [`hardware_violations_with_coil_meshes`], routed through the same
/// [`coil_pair_contacts_from_trimeshes`] so an overlapping pair carries penetration
/// depth ([`PairContact::deepest_mm`]) — but only against a watertight envelope: a
/// hit on a non-closed-manifold mesh is still reported, with no depth claim.
pub fn coil_pair_contacts_with_coil_meshes(
    coil_meshes: &[(String, geom::Mesh)],
) -> Vec<PairContact> {
    coil_pair_contacts_from_trimeshes(
        &coil_trimeshes_from_meshes(coil_meshes),
        &same_design_keys(coil_meshes.len()),
    )
}

/// [`interference`] over already-built coil and structure trimeshes. Shared by
/// the standalone entry point and [`MachineShapes::machine_report`] so both
/// produce the identical report from the identical queries.
fn interference_from_trimeshes(
    coil_meshes: &[(String, Arc<TriMesh>)],
    keys: &[CoilAuditKey],
    degraded: DegradedCoils,
    vessel: &TriMesh,
    shell: &TriMesh,
) -> InterferenceReport {
    let coil_coil = coil_pair_contacts_from_trimeshes(coil_meshes, keys);

    let mut cc_min_mm = f32::INFINITY;
    let mut cc_min_pair = [String::new(), String::new()];
    for pair in &coil_coil {
        if pair.contact.gap_mm < cc_min_mm {
            cc_min_mm = pair.contact.gap_mm;
            cc_min_pair = [pair.a.clone(), pair.b.clone()];
        }
    }

    let coil_vessel = structure_contacts(coil_meshes, vessel);
    let coil_shell = structure_contacts(coil_meshes, shell);
    let min_of = |contacts: &[StructureContact]| {
        contacts
            .iter()
            .fold(f32::INFINITY, |min, c| min.min(c.contact.gap_mm))
    };
    let vessel_min_mm = min_of(&coil_vessel);
    let shell_min_mm = min_of(&coil_shell);

    InterferenceReport {
        degraded,
        coil_coil,
        coil_vessel,
        coil_shell,
        cc_min_mm,
        cc_min_pair,
        vessel_min_mm,
        shell_min_mm,
    }
}

/// Every unordered coil↔coil pair over prebuilt U-channel trimeshes, queried
/// concurrently in `(i, j)` order. An overlapping pair also carries its connected
/// [`ContactRegion`]s: the concatenation of both sweep directions —
/// `contact_regions(a, b)` then `contact_regions(b, a)` — because penetration depth
/// is asymmetric and the honest figure is the max over both (see
/// [`PairContact::deepest_mm`]). Each direction's depth policy is derived from the
/// target coil's measured watertightness — never assumed — the invariant the
/// hardware path enforces at build time: the canonical U-channel sweep
/// ([`coil_trimeshes`]) is a closed manifold and resolves to
/// [`DepthPolicy::ClosedManifold`], while an open caller-supplied envelope keeps
/// its hit but claims no depth ([`DepthPolicy::SuppressedOpenSurface`]), the rule
/// that stops the pseudo-normal walk running away on a non-containment target.
/// Disjoint pairs skip the walk entirely and carry no regions.
fn coil_pair_contacts_from_trimeshes(
    coil_meshes: &[(String, Arc<TriMesh>)],
    keys: &[CoilAuditKey],
) -> Vec<PairContact> {
    assert_eq!(
        keys.len(),
        coil_meshes.len(),
        "one audit key per coil trimesh"
    );
    let depth_policies: Vec<DepthPolicy> = coil_meshes
        .iter()
        .map(|(_, tm)| {
            if is_closed_manifold(tm) {
                DepthPolicy::ClosedManifold
            } else {
                DepthPolicy::SuppressedOpenSurface
            }
        })
        .collect();
    let pairs: Vec<[usize; 2]> = (0..coil_meshes.len())
        .flat_map(|i| ((i + 1)..coil_meshes.len()).map(move |j| [i, j]))
        .filter(|&[i, j]| CoilAuditKey::pair_audited(keys[i], keys[j]))
        .collect();
    par_map(&pairs, |&[i, j]| {
        let (ref a_id, ref a_tm) = coil_meshes[i];
        let (ref b_id, ref b_tm) = coil_meshes[j];
        let contact = contact_between(a_tm, b_tm);
        let regions = if contact.overlapping {
            contact_regions(a_tm, b_tm, depth_policies[j])
                .into_iter()
                .chain(contact_regions(b_tm, a_tm, depth_policies[i]))
                .collect()
        } else {
            Vec::new()
        };
        PairContact {
            a: a_id.clone(),
            b: b_id.clone(),
            contact,
            regions,
        }
    })
}

/// Each coil's full-margin [`Contact`] against one machine structure, in coil
/// order, queried concurrently.
fn structure_contacts(
    coil_meshes: &[(String, Arc<TriMesh>)],
    structure: &TriMesh,
) -> Vec<StructureContact> {
    par_map(coil_meshes, |(id, tm)| StructureContact {
        coil: id.clone(),
        contact: contact_between(tm, structure),
    })
}

/// Rich coil↔hardware diagnostics for each coil against named static-hardware
/// target surfaces, all in the shared metre frame. Each coil gets one result;
/// its `targets` contains only intersections (`Hit`) and positive gaps at or
/// below [`HARDWARE_NEAR_MISS_MM`] (`Near`).
///
/// # Panics
/// If a coil U-channel or a `hardware` target mesh fails [`TriMesh`] construction.
pub fn hardware_violations(
    coils: &CoilSet,
    params: &Params,
    hardware: &[HardwareTarget],
) -> Vec<HardwareViolation> {
    hardware_violations_with_threshold(coils, params, hardware, HARDWARE_NEAR_MISS_MM)
}

/// Same as [`hardware_violations`], with an explicit near-miss threshold for
/// tests or offline studies.
pub fn hardware_violations_with_threshold(
    coils: &CoilSet,
    params: &Params,
    hardware: &[HardwareTarget],
    near_threshold_mm: f32,
) -> Vec<HardwareViolation> {
    hardware_violations_with_degraded(coils, params, hardware, near_threshold_mm).0
}

/// [`hardware_violations_with_threshold`] that also returns the accessory
/// degrade verdicts ([`DegradedCoils`]) instead of discarding them. A degraded
/// coil's hardware gaps exclude clamp bodies standing ~31–36 mm proud on the
/// generating design, so an audit that prints clearances without this verdict
/// is silently overstating margins — the offline hardware reports consume this
/// variant for exactly that reason.
pub fn hardware_violations_with_degraded(
    coils: &CoilSet,
    params: &Params,
    hardware: &[HardwareTarget],
    near_threshold_mm: f32,
) -> (Vec<HardwareViolation>, DegradedCoils) {
    let (coil_meshes, degraded) = coil_trimeshes(coils, params);
    (
        hardware_violations_from_trimeshes(coil_meshes, hardware, near_threshold_mm),
        degraded,
    )
}

/// Rich hardware diagnostics for caller-supplied coil envelope meshes. Use this
/// when the coil metal is not the canonical [`Params`] U-channel; all meshes
/// must already share the hardware metre frame.
pub fn hardware_violations_with_coil_meshes(
    coil_meshes: &[(String, geom::Mesh)],
    hardware: &[HardwareTarget],
    near_threshold_mm: f32,
) -> Vec<HardwareViolation> {
    hardware_violations_from_trimeshes(
        coil_trimeshes_from_meshes(coil_meshes),
        hardware,
        near_threshold_mm,
    )
}

/// Exact coil↔hardware surface records for every pair, including pairs beyond
/// the 5 mm diagnostic band. This is the measurement API for reporters; viewer
/// callers that want only hit/near records should keep using
/// [`hardware_violations`].
pub fn hardware_clearances(
    coils: &CoilSet,
    params: &Params,
    hardware: &[HardwareTarget],
) -> Vec<HardwareViolation> {
    hardware_clearances_with_degraded(coils, params, hardware).0
}

/// [`hardware_clearances`] that also returns the accessory degrade verdicts
/// ([`DegradedCoils`]) — same contract as
/// [`hardware_violations_with_degraded`]: printed clearances must not omit
/// that a degraded coil's gaps exclude the ~31–36 mm-proud clamp bodies.
pub fn hardware_clearances_with_degraded(
    coils: &CoilSet,
    params: &Params,
    hardware: &[HardwareTarget],
) -> (Vec<HardwareViolation>, DegradedCoils) {
    let (coil_meshes, degraded) = coil_trimeshes(coils, params);
    (
        hardware_clearances_from_trimeshes(coil_meshes, hardware),
        degraded,
    )
}

/// Exact all-pair variant of [`hardware_clearances`] for caller-supplied coil
/// envelope meshes in the shared physical metre frame.
pub fn hardware_clearances_with_coil_meshes(
    coil_meshes: &[(String, geom::Mesh)],
    hardware: &[HardwareTarget],
) -> Vec<HardwareViolation> {
    hardware_clearances_from_trimeshes(coil_trimeshes_from_meshes(coil_meshes), hardware)
}

fn hardware_clearances_from_trimeshes(
    coil_meshes: Vec<(String, Arc<TriMesh>)>,
    hardware: &[HardwareTarget],
) -> Vec<HardwareViolation> {
    let targets = target_shapes(hardware);
    let probes: Vec<[usize; 2]> = (0..coil_meshes.len())
        .flat_map(|coil_index| {
            (0..targets.len()).map(move |target_index| [coil_index, target_index])
        })
        .collect();
    let contacts = par_map(&probes, |&[coil_index, target_index]| {
        let coil_mesh = &coil_meshes[coil_index].1;
        hardware_target_clearance(
            &targets[target_index],
            contact_between(coil_mesh, &targets[target_index].trimesh),
            coil_mesh,
            HARDWARE_NEAR_MISS_MM,
        )
    });

    let mut contacts = contacts.into_iter();
    coil_meshes
        .into_iter()
        .map(|(coil, _)| HardwareViolation {
            coil,
            targets: contacts.by_ref().take(targets.len()).collect(),
        })
        .collect()
}

fn hardware_violations_from_trimeshes(
    coil_meshes: Vec<(String, Arc<TriMesh>)>,
    hardware: &[HardwareTarget],
    near_threshold_mm: f32,
) -> Vec<HardwareViolation> {
    let targets = target_shapes(hardware);
    // Flat (coil, target) probe list in coil-major target order, queried
    // concurrently at the near-miss margin: a `Disjoint` beyond it is exactly
    // the "clear, drop it" verdict the threshold filter produced before, so the
    // BVH prunes clear pairs at the root instead of computing their exact gap.
    let margin_m = near_threshold_mm / M_TO_MM;
    let probes: Vec<[usize; 2]> = (0..coil_meshes.len())
        .flat_map(|ci| (0..targets.len()).map(move |ti| [ci, ti]))
        .collect();
    let contacts = par_map(&probes, |&[ci, ti]| {
        let coil_tm = &coil_meshes[ci].1;
        let target = &targets[ti];
        surface_contact(coil_tm, &target.trimesh, margin_m).and_then(|contact| {
            hardware_target_contact(target, contact, coil_tm, near_threshold_mm)
        })
    });

    let mut contacts = contacts.into_iter();
    coil_meshes
        .into_iter()
        .map(|(coil, _)| HardwareViolation {
            coil,
            targets: contacts.by_ref().take(targets.len()).flatten().collect(),
        })
        .collect()
}

fn target_shapes(hardware: &[HardwareTarget]) -> Vec<TargetShape> {
    hardware
        .iter()
        .map(|target| {
            let trimesh = oriented_target_trimesh(&target.mesh)
                .unwrap_or_else(|e| panic!("hardware TriMesh for '{}': {e:?}", target.label));
            let watertight = is_closed_manifold(&trimesh);
            let depth_policy = depth_policy_for_target(&target.key, watertight);
            let convex = watertight && is_convex(&trimesh);
            TargetShape {
                key: target.key.clone(),
                label: target.label.clone(),
                trimesh,
                depth_policy,
                convex,
            }
        })
        .collect()
}

/// Classify one coil↔target [`Contact`] into a [`HardwareTargetContact`], or
/// `None` when the pair is disjoint beyond `near_threshold_mm` (clear). Shared
/// by the threshold-margin probe path and [`MachineShapes::machine_report`]'s
/// full-margin vessel/shell contacts so both apply the identical hit/near rule
/// and marker placement.
fn hardware_target_contact(
    target: &TargetShape,
    contact: Contact,
    coil_tm: &TriMesh,
    near_threshold_mm: f32,
) -> Option<HardwareTargetContact> {
    // The near band is half-open `[0, near_threshold_mm)`: a gap *at* the
    // threshold is Clear. This matches `surface_contact`'s BVH margin, which
    // admits pairs with `aabb_gap < margin` (exclusive) — so without `>=` a
    // contact at exactly the threshold is Clear for margin-probed targets yet
    // Near for the vessel/shell (probed at the wider witness margin, classified
    // here), an inconsistent verdict at the boundary.
    if !contact.overlapping && contact.gap_mm >= near_threshold_mm {
        return None;
    }
    Some(hardware_target_clearance(
        target,
        contact,
        coil_tm,
        near_threshold_mm,
    ))
}

fn hardware_target_clearance(
    target: &TargetShape,
    contact: Contact,
    coil_tm: &TriMesh,
    near_threshold_mm: f32,
) -> HardwareTargetContact {
    let hw = &target.trimesh;
    let regions = if contact.overlapping {
        contact_regions(coil_tm, hw, target.depth_policy)
    } else {
        Vec::new()
    };
    // Hits anchor the marker at the deepest region's representative — the point
    // panels and 3D callouts should single out. Regions with a suppressed
    // (non-watertight) depth sort below any with a real depth; when none has a
    // depth the first region wins (`NEG_INFINITY` ties resolve to the last seen,
    // so order is stable). A hit with no confirmed region (a touching pair whose
    // per-triangle test never crosses) and every near miss keep the legacy
    // closest-points/projection marker.
    let marker = regions
        .iter()
        .max_by(|a, b| {
            a.deepest_mm
                .unwrap_or(f32::NEG_INFINITY)
                .total_cmp(&b.deepest_mm.unwrap_or(f32::NEG_INFINITY))
        })
        .map(|deepest| Witness {
            on_a: deepest.representative,
            on_b: hw
                .project_local_point(Vector::from(deepest.representative), false)
                .point
                .to_array(),
        })
        .or_else(|| contact_marker(coil_tm, hw, contact));
    HardwareTargetContact {
        target_key: target.key.clone(),
        target_label: target.label.clone(),
        contact,
        severity: if contact.overlapping {
            HardwareSeverity::Hit
        } else if contact.gap_mm < near_threshold_mm {
            HardwareSeverity::Near
        } else {
            HardwareSeverity::Clear
        },
        marker,
        regions,
        target_convex: target.convex,
    }
}

/// Connected coil-surface overlap regions for one intersecting coil↔target
/// pair, ordered by smallest coil-triangle id (deterministic across runs).
/// `target_tm` must be built by [`oriented_target_trimesh`].
///
/// ## Decision record (parry3d 0.28.0, registry source, 2026-06-11/13)
/// Candidate pairs come from each coil triangle's AABB queried against the
/// target's **prebuilt** BVH (`TriMesh::bvh()` + `Bvh::intersect_aabb`,
/// `src/partitioning/bvh/bvh_queries.rs:203`), each confirmed with the exact f64
/// [`crate::tri_geom::tri_tri_intersect`] (via [`triangle_hits_mesh`]) —
/// O(coil_tris × log target_tris), no BVH rebuilds. parry's primitive
/// `query::intersection_test` was the original confirmer, but it under-detects
/// shallow crossings on the structures' sliver triangles (0 of 22 real
/// coil↔vessel crossings), so region extraction would silently drop them; the
/// exact predicate fixes that. The plan's alternatives were rejected on source
/// inspection: `transformation::intersect_meshes` is a full CSG boolean that
/// requires watertight inputs and allocates a whole output mesh, and its
/// `triangle_triangle_intersection` helper is `pub(crate)` — not callable.
/// Confirmed coil triangles are clustered into connected regions by union–find
/// over shared coil vertex *indices* (the U-channel/tube generators emit
/// indexed shared vertices, so index identity is mesh adjacency).
fn contact_regions(
    coil_tm: &TriMesh,
    target_tm: &TriMesh,
    depth_policy: DepthPolicy,
) -> Vec<ContactRegion> {
    assert!(
        target_tm.pseudo_normals_if_oriented().is_some(),
        "contact_regions requires an ORIENTED target TriMesh (see oriented_target_trimesh)"
    );

    let coil_indices = coil_tm.indices();
    let crossing: Vec<u32> = (0..coil_indices.len() as u32)
        .filter(|&tri_id| triangle_hits_mesh(&coil_tm.triangle(tri_id), target_tm))
        .collect();
    if crossing.is_empty() {
        return Vec::new();
    }

    // Union–find over shared vertex indices clusters the crossing triangles.
    let mut slots = UnionFind::new(crossing.len());
    let mut slot_by_vertex: HashMap<u32, usize> = HashMap::new();
    for (slot, &tri_id) in crossing.iter().enumerate() {
        for &vertex in &coil_indices[tri_id as usize] {
            match slot_by_vertex.entry(vertex) {
                Entry::Occupied(seen) => slots.union(slot, *seen.get()),
                Entry::Vacant(first) => {
                    first.insert(slot);
                }
            }
        }
    }
    let mut clusters_by_root: HashMap<usize, Vec<u32>> = HashMap::new();
    for (slot, &tri_id) in crossing.iter().enumerate() {
        clusters_by_root
            .entry(slots.find(slot))
            .or_default()
            .push(tri_id);
    }
    // `crossing` ascends, so each cluster's first entry is its smallest id;
    // sorting by it pins region order (HashMap iteration order is not stable).
    let mut clusters: Vec<Vec<u32>> = clusters_by_root.into_values().collect();
    clusters.sort_unstable_by_key(|cluster| cluster[0]);

    let tris_by_vertex = coil_vertex_adjacency(coil_tm);
    clusters
        .iter()
        .map(|cluster| ContactRegion {
            representative: cluster_representative(coil_tm, cluster),
            deepest_mm: region_depth_mm(coil_tm, target_tm, cluster, &tris_by_vertex, depth_policy),
        })
        .collect()
}

/// Coil-mesh vertex→triangles adjacency, indexed by vertex id.
fn coil_vertex_adjacency(coil_tm: &TriMesh) -> Vec<Vec<u32>> {
    let mut tris_by_vertex = vec![Vec::new(); coil_tm.vertices().len()];
    for (tri_id, tri) in coil_tm.indices().iter().enumerate() {
        for &vertex in tri {
            tris_by_vertex[vertex as usize].push(tri_id as u32);
        }
    }
    tris_by_vertex
}

/// Representative point ON one region, in **metres**: the mean of the
/// cluster's triangle centroids, pulled back onto the nearest cluster triangle
/// (the raw mean of a band wrapping a tube sits inside the tube, so the
/// pull-back keeps the marker on the coil surface).
fn cluster_representative(coil_tm: &TriMesh, cluster: &[u32]) -> [f32; 3] {
    let centroid_mean = cluster
        .iter()
        .map(|&tri_id| {
            let tri = coil_tm.triangle(tri_id);
            (tri.a + tri.b + tri.c) / 3.0
        })
        .sum::<Vector>()
        / cluster.len() as f32;
    cluster
        .iter()
        .map(|&tri_id| {
            coil_tm
                .triangle(tri_id)
                .project_local_point(centroid_mean, false)
                .point
        })
        .min_by(|a, b| {
            (*a - centroid_mean)
                .length_squared()
                .total_cmp(&(*b - centroid_mean).length_squared())
        })
        .expect("contact_regions never emits an empty cluster")
        .to_array()
}

/// Max penetration of the coil into the target for one region, in
/// **millimetres** (≥ 0), or `None` when the target's [`DepthPolicy`] cannot
/// support an honest number.
///
/// On a closed manifold the walk is a breadth-first traversal from the region's
/// triangles over coil vertex adjacency; every visited vertex is classified
/// inside/outside the ORIENTED target (pseudo-normal containment) and inside
/// vertices score their distance to the target surface. Only inside vertices
/// keep expanding, so the walk covers exactly the penetrating component the
/// region bounds and stops at its surface-crossing ring.
///
/// That whole scheme rests on `is_inside` being a *containment* test, which the
/// pseudo-normal sign is exact only on a closed manifold. On a generic open
/// target it is just the local nearest-face winding sign: vertices on the far side
/// of an open patch can read as "inside", the walk never stops at the crossing
/// ring, and the "depth" runs away to a far vertex's full surface distance (the
/// empirically reproduced 0.5–0.85 m artifact on a zero-thickness plate). Generic
/// open targets therefore return `None`.
///
/// The production CAD vessel is a narrow exception: it is a nearly closed volume
/// whose port rims make the mesh non-watertight, and direct all-vertex validation
/// found only bounded millimetre-scale inside vertices. For that target this walk
/// is allowed, but any visited inside vertex past the physical cap suppresses the
/// whole region as the same open-sheet artifact. The overlap, gap, regions, and
/// marker are unaffected either way. Two remaining honest limits still apply:
/// vertex sampling under-reports slivers shallower than the coil tessellation; and
/// the nearest-surface distance is the true penetration only on a **convex** target
/// — on a non-convex one a concave wall can sit nearer than the entry surface,
/// making the figure a lower bound, which the caller surfaces via
/// [`HardwareTargetContact::depth_is_lower_bound`].
fn region_depth_mm(
    coil_tm: &TriMesh,
    target_tm: &TriMesh,
    cluster: &[u32],
    tris_by_vertex: &[Vec<u32>],
    depth_policy: DepthPolicy,
) -> Option<f32> {
    let cap_mm = match depth_policy {
        DepthPolicy::ClosedManifold => None,
        DepthPolicy::BoundedOpenVessel { cap_mm } => Some(cap_mm),
        DepthPolicy::SuppressedOpenSurface => return None,
    };
    let coil_vertices = coil_tm.vertices();
    let coil_indices = coil_tm.indices();
    let mut visited = vec![false; coil_vertices.len()];
    let mut frontier: VecDeque<u32> = VecDeque::new();
    for &tri_id in cluster {
        for &vertex in &coil_indices[tri_id as usize] {
            if !visited[vertex as usize] {
                visited[vertex as usize] = true;
                frontier.push_back(vertex);
            }
        }
    }

    let mut deepest_mm: f32 = 0.0;
    while let Some(vertex) = frontier.pop_front() {
        let point = coil_vertices[vertex as usize];
        let (projection, _) = target_tm.project_local_point_and_get_location(point, true);
        if !projection.is_inside {
            continue;
        }
        let depth_mm = (point - projection.point).length() * M_TO_MM;
        if let Some(max_depth_mm) = cap_mm {
            if depth_mm > max_depth_mm {
                return None;
            }
        }
        deepest_mm = deepest_mm.max(depth_mm);
        for &tri_id in &tris_by_vertex[vertex as usize] {
            for &neighbour in &coil_indices[tri_id as usize] {
                if !visited[neighbour as usize] {
                    visited[neighbour as usize] = true;
                    frontier.push_back(neighbour);
                }
            }
        }
    }
    Some(deepest_mm)
}

/// Whether `tm` is a closed 2-manifold: every undirected edge is shared by
/// **exactly two** triangles. The penetration-depth inside/outside test
/// ([`region_depth_mm`]) is a containment predicate only on such a mesh; a
/// boundary edge (one triangle — the vessel's port rims, the thin sample/sensor
/// shells) or a non-manifold edge (more than two — overlapping shells) makes that
/// test, and the depth it drives, unreliable. Edge *multiplicity* is the right
/// test: a directed-edge-reverse check is too weak (it admits non-manifold edges,
/// which is why the as-built vessel — boundary *and* 4-incident edges — must not
/// be treated as watertight). This index-based count matches a position-based
/// watertightness check exactly on the HBT assembly (the STEP-exported meshes are
/// properly indexed with shared vertices). Computed once per target,
/// O(triangles).
fn is_closed_manifold(tm: &TriMesh) -> bool {
    let mut edge_incidence: HashMap<(u32, u32), u32> = HashMap::new();
    for tri in tm.indices() {
        for k in 0..3 {
            let (a, b) = (tri[k], tri[(k + 1) % 3]);
            let edge = if a < b { (a, b) } else { (b, a) };
            *edge_incidence.entry(edge).or_insert(0) += 1;
        }
    }
    edge_incidence.values().all(|&count| count == 2)
}

/// On-plane tolerance for [`is_convex`], **relative to the target's bounding-box
/// diagonal**: a vertex within this band of a face plane counts as *on* it, not
/// straddling. Sized to absorb the tessellation wobble of a face that is meant to
/// be flat (a faceted cylinder wall deviates from each facet's plane by far less
/// than this) while still resolving a genuine concavity — the slots and notches a
/// non-convex machined part carries are millimetre-to-centimetre features, orders
/// of magnitude above 1e-4 of a ~metre part.
const CONVEX_PLANE_REL_EPS: f32 = 1.0e-4;

/// Apex-angle sine below which a face is treated as degenerate in [`is_convex`] and
/// skipped, because its plane normal is ill-conditioned. `|n| = |b−a|·|c−a|·sin θ`
/// for `n = (b−a)×(c−a)`, so testing `|n|` against this times the two edge lengths
/// asks "is the triangle near-collinear?" **scale-invariantly** — unlike an absolute
/// `|n|` (area) floor, which shrinks with the mesh, so the same sliver would pass on
/// a small part yet fail on a large one and there manufacture a false straddle from a
/// normal that f32 noise has rotated arbitrarily. `1e-6` sits ~10× above the f32
/// rounding floor of a metre-scale cross product, far below any genuine facet (whose
/// apex angle is degrees, sine ≳ 1e-2), so only true slivers are skipped.
const CONVEX_DEGENERATE_SINE: f32 = 1.0e-6;

/// Whether `tm` is a convex polyhedron: every face plane is a **supporting plane**
/// of the whole vertex set — all vertices lie on one side of it (within
/// [`CONVEX_PLANE_REL_EPS`]). That is the defining property of a convex polytope
/// (it equals the intersection of its faces' half-spaces), and it is the exact
/// discriminator for whether [`region_depth_mm`]'s nearest-surface distance equals
/// the penetration past the entered wall. The distance itself — vertex to nearest
/// boundary point — is measured exactly on any target; convexity decides what it
/// *means*. On a convex target the nearest boundary point is the foot of the
/// perpendicular onto the entered face, so that exact distance IS the penetration;
/// on a non-convex target a concave feature can present a wall nearer than the entry
/// surface, so the same exact distance is only a **lower bound** on the intrusion
/// (see [`HardwareTargetContact::depth_is_lower_bound`]).
///
/// The test is deliberately **orientation-agnostic** — it asks only that each face
/// plane not be straddled, never which side is "outward" — so it is correct even
/// on an inconsistently wound mesh, and on a disconnected target it correctly
/// reports non-convex (a second component's vertices fall outside the first's
/// planes). O(faces × vertices); only ever run on the small **watertight** targets
/// (see [`MachineShapes::build`]), never the ~140k-triangle open vessel.
fn is_convex(tm: &TriMesh) -> bool {
    let verts = tm.vertices();
    let aabb = tm.local_aabb();
    let eps = CONVEX_PLANE_REL_EPS * (aabb.maxs - aabb.mins).length();
    for tri in tm.indices() {
        let a = verts[tri[0] as usize];
        let b = verts[tri[1] as usize];
        let c = verts[tri[2] as usize];
        let ab = b - a;
        let ac = c - a;
        let n = ab.cross(ac);
        let len = n.length();
        // Skip a near-collinear face: its normal direction is noise-dominated and
        // would manufacture a false straddle. Scale-invariant — see the const.
        if len <= CONVEX_DEGENERATE_SINE * ab.length() * ac.length() {
            continue;
        }
        let unit = n / len;
        let (mut above, mut below) = (false, false);
        for &v in verts {
            let signed = unit.dot(v - a);
            above |= signed > eps;
            below |= signed < -eps;
            if above && below {
                return false;
            }
        }
    }
    true
}

/// Minimal union–find over dense slot indices (path-halving find, naive
/// union) — just enough to cluster crossing triangles without a new crate.
struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(len: usize) -> UnionFind {
        UnionFind {
            parent: (0..len).collect(),
        }
    }

    fn find(&mut self, mut slot: usize) -> usize {
        while self.parent[slot] != slot {
            self.parent[slot] = self.parent[self.parent[slot]];
            slot = self.parent[slot];
        }
        slot
    }

    fn union(&mut self, a: usize, b: usize) {
        let (root_a, root_b) = (self.find(a), self.find(b));
        if root_a != root_b {
            self.parent[root_a] = root_b;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DepthPolicy {
    /// Closed manifold: pseudo-normal inside/outside is a true containment test.
    ClosedManifold,
    /// CAD vessel: non-watertight because of ports, but locally volumetric around
    /// real contacts. Suppress instead of reporting if the walk exceeds the cap.
    BoundedOpenVessel { cap_mm: f32 },
    /// Generic open sheets/shells: never claim a numeric penetration depth.
    SuppressedOpenSurface,
}

fn depth_policy_for_target(target_key: &str, watertight: bool) -> DepthPolicy {
    if watertight {
        DepthPolicy::ClosedManifold
    } else if target_key == HardwareGroup::Vessel.key() {
        DepthPolicy::BoundedOpenVessel {
            cap_mm: OPEN_VESSEL_DEPTH_CAP_MM,
        }
    } else {
        DepthPolicy::SuppressedOpenSurface
    }
}

/// One static-hardware target with its parry [`TriMesh`] prebuilt.
struct TargetShape {
    key: String,
    label: String,
    trimesh: TriMesh,
    /// Build-time policy for when [`region_depth_mm`] may claim a number.
    depth_policy: DepthPolicy,
    /// Convexity check ([`is_convex`]), computed once at build but only for closed
    /// manifolds (the predicate is O(faces × vertices); the open vessel is large
    /// and its bounded depths are lower bounds). Distinguishes an exact penetration
    /// depth from a conservative lower bound.
    convex: bool,
}

/// Why [`MachineShapes::build`] rejected the supplied hardware targets.
#[derive(Debug)]
pub enum MachineShapesError {
    /// A required structure target (vessel or shells) is absent.
    MissingTarget { key: &'static str },
    /// A target mesh failed parry [`TriMesh`] construction.
    InvalidTargetMesh {
        label: String,
        error: MeshToTriMeshError,
    },
}

impl fmt::Display for MachineShapesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MachineShapesError::MissingTarget { key } => {
                write!(f, "static hardware targets must include '{key}'")
            }
            MachineShapesError::InvalidTargetMesh { label, error } => {
                write!(f, "hardware TriMesh for '{label}': {error}")
            }
        }
    }
}

impl std::error::Error for MachineShapesError {}

/// The static machine hardware as prebuilt parry shapes: every target's
/// [`TriMesh`] (BVH included) constructed **once**, so repeated
/// [`machine_report`](MachineShapes::machine_report) calls — one per coil-set
/// load in the viewer — pay only the queries, never the ~440k-triangle mesh
/// builds. The vessel and conducting-shell targets double as the interference
/// report's structures, which is what lets one report share their contacts.
pub struct MachineShapes {
    targets: Vec<TargetShape>,
    vessel: usize,
    shell: usize,
}

impl fmt::Debug for MachineShapes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("MachineShapes");
        for target in &self.targets {
            s.field(&target.key, &target.trimesh.indices().len());
        }
        s.finish()
    }
}

/// Combined swept-solid report: the structure interference report and the
/// per-coil hardware violations, computed from one shared set of coil
/// U-channel trimeshes and one shared set of vessel/shell contacts.
#[derive(Debug, Clone, PartialEq)]
pub struct MachineReport {
    pub interference: InterferenceReport,
    pub hardware: Vec<HardwareViolation>,
}

impl MachineShapes {
    /// Build every target's [`TriMesh`] (concurrently — the vessel alone is
    /// 140k triangles), preserving the caller's target order for reports.
    /// Requires the [`HardwareGroup::Vessel`] and [`HardwareGroup::Shells`]
    /// targets, which the interference report is defined over.
    pub fn build(hardware: &[HardwareTarget]) -> Result<MachineShapes, MachineShapesError> {
        let targets = par_map(hardware, |target| {
            let trimesh = oriented_target_trimesh(&target.mesh).map_err(|error| {
                MachineShapesError::InvalidTargetMesh {
                    label: target.label.clone(),
                    error,
                }
            })?;
            let watertight = is_closed_manifold(&trimesh);
            let depth_policy = depth_policy_for_target(&target.key, watertight);
            // Gate convexity on watertight: keeps the O(faces × vertices) test off the
            // large open vessel. Bounded open-vessel depths are always lower bounds.
            let convex = watertight && is_convex(&trimesh);
            Ok(TargetShape {
                key: target.key.clone(),
                label: target.label.clone(),
                trimesh,
                depth_policy,
                convex,
            })
        })
        .into_iter()
        .collect::<Result<Vec<TargetShape>, MachineShapesError>>()?;

        let index_of = |key: &'static str| {
            targets
                .iter()
                .position(|target| target.key == key)
                .ok_or(MachineShapesError::MissingTarget { key })
        };
        let vessel = index_of(HardwareGroup::Vessel.key())?;
        let shell = index_of(HardwareGroup::Shells.key())?;
        Ok(MachineShapes {
            targets,
            vessel,
            shell,
        })
    }

    /// The full swept-solid report for `coils` against this machine: the
    /// [`interference`] report plus [`hardware_violations`] semantics in one
    /// pass. The coil U-channel trimeshes are built once and the vessel/shell
    /// full-margin contacts feed **both** the interference report and those
    /// targets' violation entries, so neither is queried twice; the remaining
    /// targets are probed only inside `near_threshold_mm` (clear pairs prune at
    /// the BVH root). Violation targets keep this machine's build-time order.
    ///
    /// # Panics
    /// If a coil U-channel fails [`TriMesh`] construction (see [`interference`]).
    pub fn machine_report(
        &self,
        coils: &CoilSet,
        params: &Params,
        near_threshold_mm: f32,
    ) -> MachineReport {
        let (coil_meshes, degraded) = coil_trimeshes(coils, params);
        self.machine_report_from_trimeshes(
            &coil_meshes,
            &single_design_keys(coils),
            degraded,
            near_threshold_mm,
        )
    }

    /// [`MachineShapes::machine_report`] for a multi-design scene: each coil
    /// arrives with its prebuilt ORIENTED trimesh (cacheable
    /// across jobs — see [`oriented_coil_trimesh`]) and its [`CoilAuditKey`],
    /// and coil↔coil pairs are audited only under
    /// [`CoilAuditKey::pair_audited`]. Coil↔hardware probes are per-coil and
    /// unaffected by the pair rule.
    pub fn machine_report_with_audit_coils(
        &self,
        coils: &[AuditCoil],
        near_threshold_mm: f32,
    ) -> MachineReport {
        let coil_meshes: Vec<(String, Arc<TriMesh>)> = coils
            .iter()
            .map(|c| (c.id.clone(), Arc::clone(&c.trimesh)))
            .collect();
        let keys: Vec<CoilAuditKey> = coils.iter().map(|c| c.key).collect();
        let degraded = coils
            .iter()
            .filter(|c| !c.clashing_accessories.is_empty())
            .map(|c| (c.id.clone(), c.clashing_accessories.clone()))
            .collect();
        self.machine_report_from_trimeshes(&coil_meshes, &keys, degraded, near_threshold_mm)
    }

    fn machine_report_from_trimeshes(
        &self,
        coil_meshes: &[(String, Arc<TriMesh>)],
        keys: &[CoilAuditKey],
        degraded: DegradedCoils,
        near_threshold_mm: f32,
    ) -> MachineReport {
        let interference = interference_from_trimeshes(
            coil_meshes,
            keys,
            degraded,
            &self.targets[self.vessel].trimesh,
            &self.targets[self.shell].trimesh,
        );

        // Flat (coil, target) list in coil-major target order. Vessel/shell
        // reuse the interference contacts; the rest probe at the near margin.
        let margin_m = near_threshold_mm / M_TO_MM;
        let (coil_vessel, coil_shell) = (&interference.coil_vessel, &interference.coil_shell);
        let probes: Vec<(usize, usize, Option<Contact>)> = (0..coil_meshes.len())
            .flat_map(|ci| {
                (0..self.targets.len()).map(move |ti| {
                    let precomputed = if ti == self.vessel {
                        Some(coil_vessel[ci].contact)
                    } else if ti == self.shell {
                        Some(coil_shell[ci].contact)
                    } else {
                        None
                    };
                    (ci, ti, precomputed)
                })
            })
            .collect();
        let contacts = par_map(&probes, |&(ci, ti, precomputed)| {
            let coil_tm = &coil_meshes[ci].1;
            let target = &self.targets[ti];
            precomputed
                .or_else(|| surface_contact(coil_tm, &target.trimesh, margin_m))
                .and_then(|contact| {
                    hardware_target_contact(target, contact, coil_tm, near_threshold_mm)
                })
        });

        let mut contacts = contacts.into_iter();
        let hardware = coil_meshes
            .iter()
            .map(|(coil, _)| HardwareViolation {
                coil: coil.clone(),
                targets: contacts
                    .by_ref()
                    .take(self.targets.len())
                    .flatten()
                    .collect(),
            })
            .collect();

        MachineReport {
            interference,
            hardware,
        }
    }
}

/// Legacy per-coil boolean overlap query. Kept for existing callers that only
/// need the original "does this coil touch hardware, and which targets?" signal.
///
/// Overlap is the same reliable per-triangle [`meshes_overlap`] walk the rich
/// engine uses, not parry's composite `intersection_test` (which misses shallow
/// crossings on the large structures — see [`surface_contact`]).
pub fn hardware_contacts(
    coils: &CoilSet,
    params: &Params,
    hardware: &[(String, geom::Mesh)],
) -> Vec<HardwareContact> {
    let targets: Vec<(&String, TriMesh)> = hardware
        .iter()
        .map(|(label, mesh)| {
            let tm = trimesh_from_mesh(mesh)
                .unwrap_or_else(|e| panic!("hardware TriMesh for '{label}': {e:?}"));
            (label, tm)
        })
        .collect();

    coil_trimeshes(coils, params)
        .0
        .into_iter()
        .map(|(coil, tm)| {
            let touching = targets
                .iter()
                .filter(|(_, hw)| meshes_overlap(&tm, hw))
                .map(|(label, _)| (*label).clone())
                .collect();
            HardwareContact { coil, touching }
        })
        .collect()
}

/// Centerline-to-surface deviation between the loaded simsopt coil centerlines and
/// their corresponding as-drawn CAD banana STEP solids.
///
/// The CAD solids are supplied as named `banana_coil_<n>` surfaces in the same
/// physical metre frame as the coils. Each simsopt coil is projected only to the
/// CAD surface with the same numeric coil id; this preserves the STEP(10)↔CSV(10)
/// correspondence and cannot hide clocking errors by snapping to the nearest
/// wrong CAD coil. The point query uses `solid = false`, so this is strictly a
/// surface-distance query, not a filled-volume containment query. This
/// intentionally does not infer or extract any centerline from the STEP asset.
pub fn cad_surface_deviation(
    coils: &CoilSet,
    cad_surfaces: &[(String, geom::Mesh)],
) -> Result<CadDeviationReport, CadDeviationError> {
    let cad_trimeshes: Vec<(u32, TriMesh)> = cad_surfaces
        .iter()
        .map(|(name, mesh)| {
            let id = numeric_coil_id(name)
                .ok_or_else(|| CadDeviationError::NonNumericCadSurface { name: name.clone() })?;
            let tm = trimesh_from_mesh(mesh).map_err(|e| CadDeviationError::InvalidCadTriMesh {
                name: name.clone(),
                error: format!("{e:?}"),
            })?;
            Ok((id, tm))
        })
        .collect::<Result<_, _>>()?;

    let mut per_coil = Vec::with_capacity(coils.len());
    let mut global_sum_mm = 0.0;
    let mut global_count = 0usize;
    let mut max_mm = f32::NEG_INFINITY;
    let mut max_coil = String::new();

    for coil in coils.iter() {
        let coil_id =
            numeric_coil_id(&coil.id).ok_or_else(|| CadDeviationError::NonNumericCoilId {
                id: coil.id.clone(),
            })?;
        let (_, cad_tm) = cad_trimeshes
            .iter()
            .find(|(id, _)| *id == coil_id)
            .ok_or_else(|| CadDeviationError::MissingCadSurface {
                coil: coil.id.clone(),
            })?;

        let mut sum_mm = 0.0;
        let mut coil_max_mm = f32::NEG_INFINITY;
        let mut max_witness = None;

        for &[x, y, z] in &coil.points {
            let centerline = Vector::new(x as f32, y as f32, z as f32);
            let projection = cad_tm.project_local_point(centerline, false);
            let deviation_mm = (projection.point - centerline).length() * M_TO_MM;
            sum_mm += deviation_mm;
            global_sum_mm += deviation_mm;
            global_count += 1;

            if deviation_mm > coil_max_mm {
                coil_max_mm = deviation_mm;
                max_witness = Some(DeviationWitness {
                    centerline: centerline.to_array(),
                    surface: projection.point.to_array(),
                });
            }
        }

        let point_count = coil.points.len();
        let mean_mm = if point_count == 0 {
            0.0
        } else {
            sum_mm / point_count as f32
        };
        let coil_max_mm = if point_count == 0 { 0.0 } else { coil_max_mm };
        if coil_max_mm > max_mm {
            max_mm = coil_max_mm;
            max_coil.clone_from(&coil.id);
        }
        per_coil.push(CadCoilDeviation {
            coil: coil.id.clone(),
            mean_mm,
            max_mm: coil_max_mm,
            max_witness,
        });
    }

    let mean_mm = if global_count == 0 {
        0.0
    } else {
        global_sum_mm / global_count as f32
    };
    Ok(CadDeviationReport {
        per_coil,
        mean_mm,
        max_mm: if coils.is_empty() { 0.0 } else { max_mm },
        max_coil,
    })
}

fn numeric_coil_id(id: &str) -> Option<u32> {
    let id = id.rsplit_once(':').map_or(id, |(_, suffix)| suffix);
    id.strip_prefix("banana_coil_")
        .or_else(|| id.strip_prefix("banana_"))
        .unwrap_or(id)
        .parse()
        .ok()
}

#[cfg(test)]
mod convexity_tests {
    //! White-box cover for the convexity discriminator behind a depth's
    //! exact-vs-lower-bound label. [`is_convex`] is orientation-agnostic, so these
    //! fixtures need only valid index buffers (`TriMesh::new` via
    //! [`trimesh_from_mesh`], no `ORIENTED` flag); a near-collinear sliver face is
    //! dropped by the conditioning guard before its ill-posed normal is used, so the
    //! interesting cases are the convex/non-convex split the real targets hinge on.
    use super::*;
    use crate::geom::Mesh;

    /// Axis-aligned box `[origin, origin+size]` as 12 triangles over 8 vertices.
    fn box_mesh(origin: [f32; 3], size: [f32; 3]) -> Mesh {
        let [ox, oy, oz] = origin;
        let [sx, sy, sz] = size;
        let positions = vec![
            [ox, oy, oz],
            [ox + sx, oy, oz],
            [ox + sx, oy + sy, oz],
            [ox, oy + sy, oz],
            [ox, oy, oz + sz],
            [ox + sx, oy, oz + sz],
            [ox + sx, oy + sy, oz + sz],
            [ox, oy + sy, oz + sz],
        ];
        let indices = vec![
            0, 3, 2, 0, 2, 1, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 3, 7, 6, 3, 6, 2, 0, 4, 7, 0, 7,
            3, 1, 2, 6, 1, 6, 5,
        ];
        Mesh { positions, indices }
    }

    /// A right-angle L-shaped prism: a single connected closed part whose inner
    /// wall (the plane `y = 1`, spanning the reflex corner at `(1, 1)`) is straddled
    /// by vertices on both sides — the canonical concave target the lower-bound
    /// caveat is about. 6-vertex L footprint extruded along z.
    fn l_prism() -> Mesh {
        let positions = vec![
            [0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, 2.0, 0.0],
            [0.0, 2.0, 0.0],
            [0.0, 0.0, 1.0],
            [2.0, 0.0, 1.0],
            [2.0, 1.0, 1.0],
            [1.0, 1.0, 1.0],
            [1.0, 2.0, 1.0],
            [0.0, 2.0, 1.0],
        ];
        let indices = vec![
            // bottom + top caps (fan from the L's first vertex)
            0, 1, 2, 0, 2, 3, 0, 3, 4, 0, 4, 5, 6, 8, 7, 6, 9, 8, 6, 10, 9, 6, 11, 10,
            // side walls, one quad per footprint edge
            0, 1, 7, 0, 7, 6, 1, 2, 8, 1, 8, 7, 2, 3, 9, 2, 9, 8, 3, 4, 10, 3, 10, 9, 4, 5, 11, 4,
            11, 10, 5, 0, 6, 5, 6, 11,
        ];
        Mesh { positions, indices }
    }

    /// Concatenate two meshes into one buffer (the second's indices are offset).
    fn concat(a: &Mesh, b: &Mesh) -> Mesh {
        let base = a.positions.len() as u32;
        let positions = a.positions.iter().chain(&b.positions).copied().collect();
        let indices = a
            .indices
            .iter()
            .copied()
            .chain(b.indices.iter().map(|&i| i + base))
            .collect();
        Mesh { positions, indices }
    }

    /// A unit cube with one corner vertex pulled toward the centre by `dent` (m): a
    /// single connected solid made concave by a **reflex vertex** — a distinct mode
    /// from `l_prism`'s reflex edge. Topology is unchanged, so it stays a closed
    /// manifold.
    fn dimpled_box(dent: f32) -> Mesh {
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        mesh.positions[6] = [1.0 - dent, 1.0 - dent, 1.0 - dent];
        mesh
    }

    /// A box plus one **near-collinear** sliver triangle: its two base vertices sit
    /// on a cube edge and its apex a hair inside the solid, so it adds no genuine
    /// concavity (no vertex straddles a cube face) — only an ill-conditioned normal
    /// that an absolute `|n|` (area) floor would admit. `scale` multiplies the whole
    /// shape, the apex jitter included, so the sliver's apex-angle sine is identical
    /// at every scale.
    fn box_with_ill_conditioned_sliver(scale: f32) -> Mesh {
        let mut mesh = box_mesh([0.0, 0.0, 0.0], [scale, scale, scale]);
        let n = mesh.positions.len() as u32;
        mesh.positions.push([0.2 * scale, 0.0, 0.0]);
        mesh.positions.push([0.5 * scale, 0.0, 0.0]);
        mesh.positions
            .push([0.8 * scale, 1.0e-7 * scale, 1.0e-7 * scale]);
        mesh.indices.extend([n, n + 1, n + 2]);
        mesh
    }

    fn tm(mesh: &Mesh) -> TriMesh {
        trimesh_from_mesh(mesh).expect("test mesh builds a TriMesh")
    }

    #[test]
    fn is_convex_accepts_a_cube_and_rejects_concave_or_disconnected_targets() {
        assert!(
            is_convex(&tm(&box_mesh([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]))),
            "a cube is convex"
        );
        // Two cubes a gap apart: each convex, the union not — a vertex of the far
        // cube lies outside the near cube's face half-spaces.
        let two = concat(
            &box_mesh([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]),
            &box_mesh([5.0, 0.0, 0.0], [1.0, 1.0, 1.0]),
        );
        assert!(!is_convex(&tm(&two)), "two disjoint cubes are not convex");
        assert!(
            !is_convex(&tm(&l_prism())),
            "an L-shaped prism is not convex"
        );
        assert!(
            !is_convex(&tm(&dimpled_box(0.2))),
            "a cube with an inward-dented corner (reflex vertex) is not convex"
        );
    }

    #[test]
    fn is_convex_skips_an_ill_conditioned_sliver_at_any_scale() {
        // A near-collinear sliver's normal is noise-dominated; an absolute `|n|` floor
        // admits it into the scan (its `|n|` ≫ 1e-12), so the bad normal manufactures a
        // false straddle → a wrong "non-convex". The scale-invariant apex-sine guard
        // drops it instead, so the box reads convex at a 1 m part and a 1000 m part alike
        // — whereas an absolute floor, whose verdict tracks `|n|` (∝ size²), is
        // size-dependent.
        assert!(
            is_convex(&tm(&box_with_ill_conditioned_sliver(1.0))),
            "sliver skipped → convex at unit scale"
        );
        assert!(
            is_convex(&tm(&box_with_ill_conditioned_sliver(1000.0))),
            "same shape ×1000 still convex — the guard is scale-invariant"
        );
    }

    #[test]
    fn is_convex_is_orientation_agnostic() {
        // The supporting-plane test never asks which side is "outward", so a cube with
        // every triangle wound inside-out still reads convex.
        let mut flipped = box_mesh([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        for tri in flipped.indices.chunks_exact_mut(3) {
            tri.swap(1, 2);
        }
        assert!(
            is_convex(&tm(&flipped)),
            "winding does not affect convexity"
        );
    }

    #[test]
    fn depth_is_lower_bound_only_when_a_depth_is_present_and_target_nonconvex() {
        let region = |mm: Option<f32>| ContactRegion {
            representative: [0.0, 0.0, 0.0],
            deepest_mm: mm,
        };
        let record = |convex: bool, regions: Vec<ContactRegion>| HardwareTargetContact {
            target_key: "t".to_string(),
            target_label: "t".to_string(),
            contact: Contact {
                gap_mm: 0.0,
                witness: None,
                overlapping: true,
            },
            severity: HardwareSeverity::Hit,
            marker: None,
            regions,
            target_convex: convex,
        };
        // convex target + a depth → exact, not a lower bound
        assert!(!record(true, vec![region(Some(3.0))]).depth_is_lower_bound());
        // non-convex target + a depth → lower bound
        assert!(record(false, vec![region(Some(3.0))]).depth_is_lower_bound());
        // non-convex target but depth suppressed (open mesh) → nothing to qualify
        assert!(!record(false, vec![region(None)]).depth_is_lower_bound());
        // convex target, no region/depth → false
        assert!(!record(true, Vec::new()).depth_is_lower_bound());
    }

    #[test]
    fn hardware_violation_rollup_uses_target_severity_field() {
        let target =
            |label: &str, severity: HardwareSeverity, overlapping: bool| HardwareTargetContact {
                target_key: label.to_string(),
                target_label: label.to_string(),
                contact: Contact {
                    gap_mm: if severity == HardwareSeverity::Hit {
                        0.0
                    } else {
                        2.0
                    },
                    witness: None,
                    overlapping,
                },
                severity,
                marker: None,
                regions: Vec::new(),
                target_convex: true,
            };

        let hit = HardwareViolation {
            coil: "coil".to_string(),
            targets: vec![target("sensors", HardwareSeverity::Hit, false)],
        };
        assert!(hit.overlapping());
        assert_eq!(hit.severity(), HardwareSeverity::Hit);
        assert_eq!(hit.touching_labels(), vec!["sensors".to_string()]);

        let near = HardwareViolation {
            coil: "coil".to_string(),
            targets: vec![target("vessel", HardwareSeverity::Near, true)],
        };
        assert!(!near.overlapping());
        assert_eq!(near.severity(), HardwareSeverity::Near);
        assert!(near.touching_labels().is_empty());
    }
}
