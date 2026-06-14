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

use crate::coils::CoilSet;
use crate::geom::{self, u_channel_from_params};
use crate::hardware_targets::HardwareGroup;
use crate::params::Params;
use crate::tri_geom;

use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::{Real, Vector};
use parry3d::partitioning::BvhNode;
use parry3d::query::{PointQuery, PointQueryWithLocation};
use parry3d::shape::{TriMesh, TriMeshBuilderError, TriMeshFlags, Triangle};
use std::cell::Cell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

/// How far apart (metres) two surfaces may be and still have their closest
/// points reported. Set well past the machine's full extent (HBT-EP spans ~2.6 m
/// across), so any non-intersecting pair — even diametrically opposed coils —
/// always yields a witness. This only governs witness availability: a pair beyond
/// the margin still gets its exact gap from an unbounded nearest-pair pass with no
/// witness (see [`contact_between`]).
const WITNESS_MARGIN_M: Real = 10.0;
/// Positive coil↔hardware gap below this threshold is an amber near miss.
pub const HARDWARE_NEAR_MISS_MM: f32 = 5.0;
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
    /// `None` when the target is **not a closed manifold**: the inside/outside
    /// test the depth relies on is a containment predicate only on a closed
    /// surface, so on an open target (the vessel's port rims, the thin
    /// sample/sensor shells) a numeric depth is not trustworthy and is not
    /// claimed — see [`region_depth_mm`].
    pub deepest_mm: Option<f32>,
}

/// One coil↔hardware-target record with witness data when parry can provide it.
#[derive(Debug, Clone, PartialEq)]
pub struct HardwareTargetContact {
    pub target_key: String,
    pub target_label: String,
    pub contact: Contact,
    pub severity: HardwareSeverity,
    /// Marker witness for visual callouts. For disjoint near misses this is the
    /// closest-points witness; for hits it is anchored at the deepest region's
    /// representative (or, if no region was confirmed, a bounded coil-surface
    /// projection marker near the intersecting region).
    pub marker: Option<Witness>,
    /// Connected overlap regions, one per contiguous patch of the coil surface
    /// crossing this target (a thin-wall pass yields one region; the entry and
    /// exit faces of a wall thicker than the coil tessellation's axial spacing
    /// may resolve separately — see the module docs); always empty for near
    /// misses.
    pub regions: Vec<ContactRegion>,
}

impl HardwareTargetContact {
    pub fn severity(&self) -> HardwareSeverity {
        self.severity
    }

    /// Largest [`ContactRegion::deepest_mm`] across this record's regions, in
    /// **millimetres**; `None` when no regions carry a trustworthy depth — i.e.
    /// near misses (no regions) or a non-closed-manifold target (depth suppressed,
    /// see [`ContactRegion::deepest_mm`]).
    pub fn deepest_mm(&self) -> Option<f32> {
        self.regions
            .iter()
            .filter_map(|region| region.deepest_mm)
            .reduce(f32::max)
    }
}

/// Rich per-coil hardware result used by the viewer panel, hit-region markers,
/// hardware tinting, and the legacy boolean reporter.
#[derive(Debug, Clone, PartialEq)]
pub struct HardwareViolation {
    /// Scene coil id (matches the coil id the app renders and tags).
    pub coil: String,
    /// Hardware targets that are either overlapping or below the near-miss
    /// threshold. Empty means the coil is clear.
    pub targets: Vec<HardwareTargetContact>,
}

impl HardwareViolation {
    /// Whether this coil intersects any static hardware target.
    pub fn overlapping(&self) -> bool {
        self.targets.iter().any(|target| target.contact.overlapping)
    }

    /// Highest severity over this coil's target records.
    pub fn severity(&self) -> HardwareSeverity {
        if self.overlapping() {
            HardwareSeverity::Hit
        } else if self.targets.is_empty() {
            HardwareSeverity::Clear
        } else {
            HardwareSeverity::Near
        }
    }

    /// Labels of overlapping hardware targets only; used by legacy callers that
    /// intentionally ignore near misses.
    pub fn touching_labels(&self) -> Vec<String> {
        self.targets
            .iter()
            .filter(|target| target.contact.overlapping)
            .map(|target| target.target_label.clone())
            .collect()
    }

    /// Smallest target gap in mm, if this coil has any hit/near target record.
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
    /// Every coil↔coil pair, `C(n, 2)` of them, in iteration order.
    pub coil_coil: Vec<PairContact>,
    /// Each coil vs the vacuum vessel.
    pub coil_vessel: Vec<StructureContact>,
    /// Each coil vs the conducting shell.
    pub coil_shell: Vec<StructureContact>,
    /// Smallest coil↔coil gap across all pairs (`+∞` if fewer than two coils).
    pub cc_min_mm: f32,
    /// The two coil ids realising `cc_min_mm` (`["", ""]` if fewer than two coils).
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
/// containment signal [`region_depth_mm`] classifies coil vertices with
/// (parry3d 0.28.0, `src/query/point/point_composite_shape.rs`). The flag
/// changes no vertex/index data, so distance/closest-point results are
/// identical to a plain build. On a non-watertight target the classification
/// degrades to the nearest-face winding test (still the locally correct sign
/// for a wall crossing), never to a silent failure.
fn oriented_target_trimesh(mesh: &geom::Mesh) -> Result<TriMesh, MeshToTriMeshError> {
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

/// Build one as-built U-channel [`TriMesh`] per coil (via [`u_channel_from_params`]),
/// tagged with the coil id. Shared by [`interference`] and [`hardware_contacts`] so
/// both check the exact same swept-solid geometry.
///
/// # Panics
/// If a coil U-channel fails [`TriMesh`] construction. The U-channels come from the
/// golden-pinned [`u_channel_from_params`], which always emits a closed manifold, so
/// this only fires on a genuinely degenerate coil.
fn coil_trimeshes(coils: &CoilSet, params: &Params) -> Vec<(String, TriMesh)> {
    coils
        .iter()
        .map(|c| {
            let tm = trimesh_from_mesh(&u_channel_from_params(&c.points, params))
                .unwrap_or_else(|e| panic!("U-channel TriMesh for coil {}: {e:?}", c.id));
            (c.id.clone(), tm)
        })
        .collect()
}

fn coil_trimeshes_from_meshes(coil_meshes: &[(String, geom::Mesh)]) -> Vec<(String, TriMesh)> {
    coil_meshes
        .iter()
        .map(|(coil_id, mesh)| {
            let tm = trimesh_from_mesh(mesh)
                .unwrap_or_else(|e| panic!("coil envelope TriMesh for coil {coil_id}: {e:?}"));
            (coil_id.clone(), tm)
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
    let coil_meshes = coil_trimeshes(coils, params);

    let vessel_tm = trimesh_from_mesh(vessel).unwrap_or_else(|e| panic!("vessel TriMesh: {e:?}"));
    let shell_tm = trimesh_from_mesh(shell).unwrap_or_else(|e| panic!("shell TriMesh: {e:?}"));

    interference_from_trimeshes(&coil_meshes, &vessel_tm, &shell_tm)
}

/// [`interference`] over already-built coil and structure trimeshes. Shared by
/// the standalone entry point and [`MachineShapes::machine_report`] so both
/// produce the identical report from the identical queries.
fn interference_from_trimeshes(
    coil_meshes: &[(String, TriMesh)],
    vessel: &TriMesh,
    shell: &TriMesh,
) -> InterferenceReport {
    // coil↔coil: every unordered pair, queried concurrently in (i, j) order.
    let pairs: Vec<[usize; 2]> = (0..coil_meshes.len())
        .flat_map(|i| ((i + 1)..coil_meshes.len()).map(move |j| [i, j]))
        .collect();
    let coil_coil = par_map(&pairs, |&[i, j]| {
        let (ref a_id, ref a_tm) = coil_meshes[i];
        let (ref b_id, ref b_tm) = coil_meshes[j];
        PairContact {
            a: a_id.clone(),
            b: b_id.clone(),
            contact: contact_between(a_tm, b_tm),
        }
    });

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
        coil_coil,
        coil_vessel,
        coil_shell,
        cc_min_mm,
        cc_min_pair,
        vessel_min_mm,
        shell_min_mm,
    }
}

/// Each coil's full-margin [`Contact`] against one machine structure, in coil
/// order, queried concurrently.
fn structure_contacts(
    coil_meshes: &[(String, TriMesh)],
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
    hardware_violations_from_trimeshes(coil_trimeshes(coils, params), hardware, near_threshold_mm)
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

fn hardware_violations_from_trimeshes(
    coil_meshes: Vec<(String, TriMesh)>,
    hardware: &[HardwareTarget],
    near_threshold_mm: f32,
) -> Vec<HardwareViolation> {
    let targets: Vec<(&HardwareTarget, TriMesh, bool)> = hardware
        .iter()
        .map(|target| {
            let tm = oriented_target_trimesh(&target.mesh)
                .unwrap_or_else(|e| panic!("hardware TriMesh for '{}': {e:?}", target.label));
            let watertight = is_closed_manifold(&tm);
            (target, tm, watertight)
        })
        .collect();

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
        let (target, hw, watertight) = &targets[ti];
        surface_contact(coil_tm, hw, margin_m).and_then(|contact| {
            hardware_target_contact(
                &target.key,
                &target.label,
                contact,
                coil_tm,
                hw,
                *watertight,
                near_threshold_mm,
            )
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

/// Classify one coil↔target [`Contact`] into a [`HardwareTargetContact`], or
/// `None` when the pair is disjoint beyond `near_threshold_mm` (clear). Shared
/// by the threshold-margin probe path and [`MachineShapes::machine_report`]'s
/// full-margin vessel/shell contacts so both apply the identical hit/near rule
/// and marker placement.
fn hardware_target_contact(
    target_key: &str,
    target_label: &str,
    contact: Contact,
    coil_tm: &TriMesh,
    hw: &TriMesh,
    hw_watertight: bool,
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
    let regions = if contact.overlapping {
        contact_regions(coil_tm, hw, hw_watertight)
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
    Some(HardwareTargetContact {
        target_key: target_key.to_string(),
        target_label: target_label.to_string(),
        contact,
        severity: if contact.overlapping {
            HardwareSeverity::Hit
        } else {
            HardwareSeverity::Near
        },
        marker,
        regions,
    })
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
    target_watertight: bool,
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
            deepest_mm: region_depth_mm(
                coil_tm,
                target_tm,
                cluster,
                &tris_by_vertex,
                target_watertight,
            ),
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
/// **millimetres** (≥ 0), or `None` when `target_watertight` is false.
///
/// On a closed manifold the walk is a breadth-first traversal from the region's
/// triangles over coil vertex adjacency; every visited vertex is classified
/// inside/outside the ORIENTED target (pseudo-normal containment) and inside
/// vertices score their distance to the target surface. Only inside vertices
/// keep expanding, so the walk covers exactly the penetrating component the
/// region bounds and stops at its surface-crossing ring.
///
/// That whole scheme rests on `is_inside` being a *containment* test, which the
/// pseudo-normal sign is **only on a closed manifold**. On an open target it is
/// just the local nearest-face winding sign: vertices on the far side of an open
/// patch read as "inside", the walk never stops at the crossing ring, and the
/// "depth" runs away to a far vertex's full surface distance (the empirically
/// reproduced 0.5–0.85 m artifact on a zero-thickness plate). Rather than
/// fabricate a number the geometry cannot support — and per the feature's stated
/// non-goal of not claiming signed penetration depth from open/non-watertight
/// meshes — this returns `None` for non-watertight targets; the overlap, gap,
/// regions, and marker are unaffected. (Remaining honest limit on watertight
/// targets: vertex sampling under-reports slivers shallower than the coil
/// tessellation.)
fn region_depth_mm(
    coil_tm: &TriMesh,
    target_tm: &TriMesh,
    cluster: &[u32],
    tris_by_vertex: &[Vec<u32>],
    target_watertight: bool,
) -> Option<f32> {
    if !target_watertight {
        return None;
    }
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

    let mut deepest_m: f32 = 0.0;
    while let Some(vertex) = frontier.pop_front() {
        let point = coil_vertices[vertex as usize];
        let (projection, _) = target_tm.project_local_point_and_get_location(point, true);
        if !projection.is_inside {
            continue;
        }
        deepest_m = deepest_m.max((point - projection.point).length());
        for &tri_id in &tris_by_vertex[vertex as usize] {
            for &neighbour in &coil_indices[tri_id as usize] {
                if !visited[neighbour as usize] {
                    visited[neighbour as usize] = true;
                    frontier.push_back(neighbour);
                }
            }
        }
    }
    Some(deepest_m * M_TO_MM)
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

/// One static-hardware target with its parry [`TriMesh`] prebuilt.
struct TargetShape {
    key: String,
    label: String,
    trimesh: TriMesh,
    /// Closed-manifold check ([`is_closed_manifold`]), computed once at build:
    /// gates whether a trustworthy penetration depth can be reported.
    watertight: bool,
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
            Ok(TargetShape {
                key: target.key.clone(),
                label: target.label.clone(),
                trimesh,
                watertight,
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
        let coil_meshes = coil_trimeshes(coils, params);
        let interference = interference_from_trimeshes(
            &coil_meshes,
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
                    hardware_target_contact(
                        &target.key,
                        &target.label,
                        contact,
                        coil_tm,
                        &target.trimesh,
                        target.watertight,
                        near_threshold_mm,
                    )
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
