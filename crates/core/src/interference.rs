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
//! All three [`Contact`] fields come from a single parry `closest_points`
//! traversal per surface pair (one BVH-pair walk instead of three):
//! - `overlapping = true` iff parry reports `Intersecting` (the surfaces touch
//!   or interpenetrate).
//! - `gap_mm` is the surface-to-surface separation, in mm: `0.0` when the
//!   surfaces touch or penetrate, the distance between the closest-point pair
//!   otherwise. Pairs beyond the witness margin (impossible for in-envelope
//!   HBT geometry) keep the exact-distance contract through a `query::distance`
//!   fallback.
//! - `witness` holds the two closest surface points (metres) when the surfaces
//!   are disjoint but within the search margin; it is `None` when they intersect
//!   (no single closest pair) or lie beyond the margin.
//!
//! ### On signed penetration depth
//! parry 0.28's default dispatcher routes trimesh↔trimesh through the
//! composite-shape path for all of `intersection_test` / `distance` /
//! `closest_points` / `contact`, so none of them returns `Unsupported` here.
//! We deliberately do **not** report a signed penetration depth: for two thin,
//! interpenetrating shell surfaces a single scalar "depth" is not well defined
//! (`query::contact` would return the deepest *leaf-triangle* contact, not a
//! solid-overlap depth), so claiming one would be dishonest. An overlap is
//! reported as `overlapping = true` with `gap_mm = 0.0` (parry's touching/
//! penetrating distance). This is exactly the manufacturing-binding signal the
//! engine exists to surface: on the canonical HBT-EP set the as-built U-channel
//! brackets (20 mm deep) bind the vacuum-vessel inner wall, which the coil
//! centerline sits only ~7 mm inside — the analytic engine already flags this as
//! `outboard_fits = false`, and here it shows up as a true surface overlap rather
//! than a fabricated penetration depth.

use crate::coils::CoilSet;
use crate::geom::{self, u_channel_from_params};
use crate::hardware_targets::HardwareGroup;
use crate::params::Params;

use parry3d::math::{Pose, Real, Vector};
use parry3d::query::{self, ClosestPoints, PointQuery};
use parry3d::shape::{TriMesh, TriMeshBuilderError};
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

/// How far apart (metres) two surfaces may be and still have their closest
/// points reported. Set well past the machine's full extent (HBT-EP spans ~2.6 m
/// across), so any non-intersecting pair — even diametrically opposed coils —
/// always yields a witness; beyond this they report `Disjoint`. This only governs
/// witness availability: a pair beyond the margin still gets its exact gap from
/// a `query::distance` fallback (see [`contact_between`]).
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

/// One coil↔hardware-target record with witness data when parry can provide it.
#[derive(Debug, Clone, PartialEq)]
pub struct HardwareTargetContact {
    pub target_key: String,
    pub target_label: String,
    pub contact: Contact,
    pub severity: HardwareSeverity,
    /// Marker witness for visual callouts. For disjoint near misses this is the
    /// closest-points witness; for hits it is a bounded coil-surface projection
    /// marker near the intersecting region.
    pub marker: Option<Witness>,
}

impl HardwareTargetContact {
    pub fn severity(&self) -> HardwareSeverity {
        self.severity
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

/// Build a parry [`TriMesh`] from a [`geom::Mesh`].
///
/// Converts `[f32; 3]` vertices to parry's `Vector` (`glam::Vec3` under the
/// default `f32` build) and the flat `Vec<u32>` index list to the `Vec<[u32; 3]>`
/// triangle list `TriMesh::new` expects. Malformed buffers with a trailing
/// partial triangle are rejected before conversion; dropping those indices would
/// under-report physical surface area and can hide clearance contacts.
///
/// `TriMesh::new` is fallible (it validates the index buffer); the error is
/// propagated honestly rather than unwrapped.
pub fn trimesh_from_mesh(mesh: &geom::Mesh) -> Result<TriMesh, MeshToTriMeshError> {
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
    TriMesh::new(vertices, indices).map_err(MeshToTriMeshError::InvalidTriMesh)
}

/// Relate two world-frame parry triangle meshes within `margin_m` metres, with
/// **one** `closest_points` BVH-pair traversal. `None` means the surfaces are
/// disjoint with a gap strictly beyond the margin (parry reports no points
/// there); the caller decides whether that needs an exact distance
/// ([`contact_between`]) or means "clear, don't care" (the hardware near-miss
/// probe). Both meshes share the metre frame, so both poses are the identity.
fn probe_within(a: &TriMesh, b: &TriMesh, margin_m: Real) -> Option<Contact> {
    let id = Pose::IDENTITY;
    match query::closest_points(&id, a, &id, b, margin_m)
        .expect("trimesh↔trimesh closest_points is supported by the default dispatcher")
    {
        // Touching or interpenetrating: gap 0, no single closest pair.
        ClosestPoints::Intersecting => Some(Contact {
            gap_mm: 0.0,
            witness: None,
            overlapping: true,
        }),
        // Disjoint within the margin: the realising pair gives the exact gap.
        ClosestPoints::WithinMargin(on_a, on_b) => Some(Contact {
            gap_mm: (on_b - on_a).length() * M_TO_MM,
            witness: Some(Witness {
                on_a: on_a.to_array(),
                on_b: on_b.to_array(),
            }),
            overlapping: false,
        }),
        ClosestPoints::Disjoint => None,
    }
}

/// Compute a [`Contact`] between two world-frame parry triangle meshes:
/// [`probe_within`] at the full [`WITNESS_MARGIN_M`]. A pair beyond even that
/// margin (impossible for in-envelope HBT geometry) keeps the documented
/// exact-`gap_mm` contract through a `query::distance` fallback, with no
/// witness — identical to the report this engine has always produced.
fn contact_between(a: &TriMesh, b: &TriMesh) -> Contact {
    probe_within(a, b, WITNESS_MARGIN_M).unwrap_or_else(|| {
        let id = Pose::IDENTITY;
        let gap_m = query::distance(&id, a, &id, b)
            .expect("trimesh↔trimesh distance is supported by the default dispatcher");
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
    let targets: Vec<(&HardwareTarget, TriMesh)> = hardware
        .iter()
        .map(|target| {
            let tm = trimesh_from_mesh(&target.mesh)
                .unwrap_or_else(|e| panic!("hardware TriMesh for '{}': {e:?}", target.label));
            (target, tm)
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
        let (target, hw) = &targets[ti];
        probe_within(coil_tm, hw, margin_m).and_then(|contact| {
            hardware_target_contact(
                &target.key,
                &target.label,
                contact,
                coil_tm,
                hw,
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
    near_threshold_mm: f32,
) -> Option<HardwareTargetContact> {
    if !contact.overlapping && contact.gap_mm > near_threshold_mm {
        return None;
    }
    Some(HardwareTargetContact {
        target_key: target_key.to_string(),
        target_label: target_label.to_string(),
        contact,
        severity: if contact.overlapping {
            HardwareSeverity::Hit
        } else {
            HardwareSeverity::Near
        },
        marker: contact_marker(coil_tm, hw, contact),
    })
}

/// One static-hardware target with its parry [`TriMesh`] prebuilt.
struct TargetShape {
    key: String,
    label: String,
    trimesh: TriMesh,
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
            let trimesh = trimesh_from_mesh(&target.mesh).map_err(|error| {
                MachineShapesError::InvalidTargetMesh {
                    label: target.label.clone(),
                    error,
                }
            })?;
            Ok(TargetShape {
                key: target.key.clone(),
                label: target.label.clone(),
                trimesh,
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
                .or_else(|| probe_within(coil_tm, &target.trimesh, margin_m))
                .and_then(|contact| {
                    hardware_target_contact(
                        &target.key,
                        &target.label,
                        contact,
                        coil_tm,
                        &target.trimesh,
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
pub fn hardware_contacts(
    coils: &CoilSet,
    params: &Params,
    hardware: &[(String, geom::Mesh)],
) -> Vec<HardwareContact> {
    let id = Pose::IDENTITY;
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
                .filter(|(_, hw)| {
                    query::intersection_test(&id, &tm, &id, hw).expect(
                        "trimesh↔trimesh intersection_test is supported by the default dispatcher",
                    )
                })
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
