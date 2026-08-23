//! Shared ECS types + resources for the clearance viewer.
//!
//! This module is the single source of truth for the components, resources, and
//! events the feature plugins (scene, camera, coils, cutaway, ui, picking, csv)
//! all build on. It owns the `Group` material table (ported from the HTML
//! `GROUPS`/`NICE` maps) and the node-name → group map so the GLB can be skinned
//! per-group in code (the asset carries no materials). Colours are sRGB hex.

use bevy::prelude::*;
use hbt_clearance_core::{
    geom, parse_coil_csv, CadDeviationError, CadDeviationReport, ClearanceReport, Coil,
    CoilAuditKey, CoilSet, HardwareGroup, HardwareSeverity, HardwareTarget, HardwareViolation,
    InterferenceReport, MachineShapes, Params,
};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

/// Installs the shared resources at startup: default `Params` (overlaid by the
/// bundled CSV's metadata), the parsed `Coils`, and the analytic `Clearance`.
pub struct StatePlugin;

impl Plugin for StatePlugin {
    fn build(&self, app: &mut App) {
        let (params, coils) = bundled_dataset();
        let coil_count = coils.len();
        app.add_message::<CoilsChanged>()
            .init_resource::<ViewMode>()
            .init_resource::<ColorMode>()
            .init_resource::<ShellLayout>()
            .init_resource::<DimNonOverlapping>()
            .init_resource::<CutawayState>()
            .init_resource::<MachineMeshes>()
            .init_resource::<Clearance>()
            .init_resource::<Interference>()
            .init_resource::<HardwareContacts>()
            .init_resource::<ViolationFilter>()
            .init_resource::<CadDeviation>()
            .init_resource::<ReportComputeStatus>()
            .init_resource::<LoadedJsonDesigns>()
            .insert_resource(CadOverlayInfo::from_contract())
            .insert_resource(DesignLoadStatus::default())
            .insert_resource(LoadedDesignInfo::bundled_default(coil_count))
            .insert_resource(AppParams(params))
            .insert_resource(Coils(coils));
    }
}

/// Bundled `sample_coils.csv`, parsed + its metadata overlaid onto `Params`.
/// Inlined at compile time so the default dataset is always available without a
/// runtime asset round-trip.
const SAMPLE_CSV: &str = include_str!("../../../assets/sample_coils.csv");
const FRAME_CONTRACT: &str = include_str!("../assets/frame_contract.json");

/// Parse the bundled CSV and overlay its metadata. No clearance/contact analysis
/// runs at boot: the bundled sample is a render-only reference scene until a real
/// design is loaded, so every report resource stays empty (`None`). A malformed
/// bundle is a build-time invariant (the file ships with the crate), so a parse
/// failure here is a programmer error and `expect` is the honest signal.
///
/// `pub(crate)` so `csv_load` can rebuild this exact boot state when the user removes
/// the last loaded design — keeping "empty design list" and "bundled reference scene"
/// the same state whether reached at launch or by removal.
pub(crate) fn bundled_dataset() -> (Params, CoilSet) {
    let parsed = parse_coil_csv(SAMPLE_CSV).expect("bundled sample_coils.csv must parse");
    let mut params = Params::default();
    params.apply_meta(parsed.meta.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    (params, parsed.coils)
}

// --- Components -------------------------------------------------------------

/// Marks a spawned mesh entity as belonging to a machine `Group` (drives its
/// material + per-group visibility toggles).
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupTag(pub Group);

/// Whether a coil entity is the display tube or the as-built winding pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoilKind {
    /// Display-only conductor tube.
    Tube,
    /// As-built winding pack (visible only in `ViewMode::AsBuilt`).
    Frame,
}

/// Marks a spawned coil mesh entity with its coil id + which geometry it is.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct CoilTag {
    pub id: String,
    pub kind: CoilKind,
}

/// Everything one coil's display meshes are built from: the coil exactly as it is
/// swept (scene id, centerline, supplied frames, umbilic section) and the `Params`
/// its source declares. Carried on the spawned tube and pack so `coils::rebuild_coils`
/// can tell, without re-sweeping anything, whether an existing mesh still describes
/// the coil — equality here IS the reuse test. Deliberately the whole input rather
/// than a digest of the fields believed to matter: a display that grows a dependence
/// on another `Params` field cannot then quietly keep a stale mesh.
///
/// Which coils are *drawn* is a separate question ([`LoadedJsonDesigns::coil_source_shown`]),
/// so hiding a design is a `Visibility` flip and never a re-mesh.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct CoilDisplayInputs {
    pub coil: Coil,
    pub params: Params,
}

/// Human-readable label for hover tooltips (the HTML `NICE` map, or a title-case
/// fallback).
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct PartLabel(pub String);

/// Per-coil solid overlay, keyed by its raw mesh/node id and optional loaded
/// design id. The color pass maps this back to the matching scene coil.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct CoilSolidTag {
    pub mesh_id: String,
    pub design_id: Option<LoadedDesignId>,
    pub fallback_group: Group,
}

/// The Z-up→Y-up root the machine + coils are parented under (`rotation.x = -π/2`),
/// so the Y-up orbit camera frames the Z-up physical geometry correctly.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct MachineRoot;

// --- Resources --------------------------------------------------------------

/// Active physical parameters (the canonical contract, overlaid by CSV metadata).
#[derive(Resource, Debug, Clone)]
pub struct AppParams(pub Params);

/// The currently loaded coil set, in first-seen order.
///
/// Writer's obligation: a coil whose id carries a `jsonN:` prefix must name a design
/// that is actually in [`LoadedJsonDesigns`], or it will be built and never drawn —
/// [`LoadedJsonDesigns::coil_source_shown`] fails closed on an id whose design is
/// missing, because the only way that happens today is a removal whose entities the
/// rebuild has not despawned yet. Coils outside the scheme (CSV, bundled) are exempt.
#[derive(Resource, Debug, Clone)]
pub struct Coils(pub CoilSet);

/// The analytic clearance report for the current coils + params (the f64 SSOT),
/// or `None` while no real design is loaded. The bundled boot scene runs no
/// analysis, so this — like [`Interference`], [`HardwareContacts`], and
/// [`CadDeviation`] — is empty until a design is loaded.
#[derive(Resource, Debug, Clone, Default)]
pub struct Clearance(pub Option<ClearanceReport>);

/// The static machine surfaces extracted from the GLB, in the same physical
/// metre frame as the coils (so swept-solid interference registers against
/// them). Populated by `scene` once the GLBs load.
#[derive(Resource, Debug, Clone, Default)]
pub struct MachineMeshes {
    /// Every static-hardware group (`Group::is_static_hardware`) — vessel,
    /// shells, and the other contact targets — as parry shapes prebuilt
    /// **once** at GLB harvest; each async report job shares them by `Arc`
    /// instead of re-building ~440k-triangle BVHs per coil-set load. `None`
    /// until the GLBs load (or if the assembly lacks its vessel/shells nodes).
    pub shapes: Option<Arc<MachineShapes>>,
    /// Unmoved static-hardware targets from the assembly. The selected shell layout
    /// derives a fresh shell target from this baseline without mutating source CAD.
    pub static_hardware_targets: Vec<HardwareTarget>,
    /// Disconnected conducting-shell solids and their physical 45° outboard
    /// displacements. Stored in the Z-up metre frame used by reports.
    pub shell_segments: Vec<ShellSegment>,
    /// Layout currently applied to the shell render entities and shell contact mesh.
    /// `None` until the assembly GLB has supplied its shell geometry.
    pub applied_shell_layout: Option<ShellLayout>,
    /// `banana_coil_1..10`, as separate named CAD STEP surfaces.
    pub cad_coils: Vec<(String, geom::Mesh)>,
}

pub use hbt_clearance_core::ShellSegment;

/// Selectable conducting-shell geometry for the scene and swept-solid reports.
///
/// The outboard layouts move each shell along its nominal 45° movement vector.
/// Every 5 mm of total travel contributes 5/√2 ≈ 3.54 mm radially outboard and
/// 5/√2 mm vertically away from the midplane (upper shells up, lower shells
/// down). These are viewer scenarios, not actuator commands.
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ShellLayout {
    #[default]
    Nominal,
    Outboard5MmAt45Degrees,
    Outboard10MmAt45Degrees,
}

impl ShellLayout {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Nominal => "Fully inserted",
            Self::Outboard5MmAt45Degrees => "+5 mm outboard",
            Self::Outboard10MmAt45Degrees => "+10 mm outboard",
        }
    }

    /// Number of 5 mm outboard-travel increments applied to the inserted mesh.
    pub const fn displacement_factor(self) -> f32 {
        match self {
            Self::Nominal => 0.0,
            Self::Outboard5MmAt45Degrees => 1.0,
            Self::Outboard10MmAt45Degrees => 2.0,
        }
    }
}

impl MachineMeshes {
    /// Static hardware shapes present — the swept-solid reports can run.
    pub fn ready(&self) -> bool {
        self.shapes.is_some()
    }
}

/// The swept-solid (parry3d) surface-to-surface interference report for the current
/// coils vs the machine structures. `None` until `MachineMeshes` is populated and
/// the first recompute runs.
#[derive(Resource, Debug, Clone, Default)]
pub struct Interference(pub Option<InterferenceReport>);

/// Per-coil coil↔hardware diagnostics for the current coils, recomputed on the
/// async report path. `None` until the first report runs and reset to `None` while a
/// recompute is pending, mirroring `Interference`/`CadDeviation`. Each entry's
/// `coil` is a scene coil id (`json{N}:…` for loaded designs).
#[derive(Resource, Debug, Clone, Default)]
pub struct HardwareContacts(pub Option<Vec<HardwareViolation>>);

/// View options for the hardware-violation panel — the single source of truth for
/// the tools-panel toggles (not all are filters: two highlight the scene and one
/// reorders the list):
/// - `show_violations_only`: filter the loaded-design list to designs in violation
///   (the panel only; scene geometry is unaffected).
/// - `show_near_misses`: tint hardware and draw markers for near-misses (within the
///   `HARDWARE_NEAR_MISS_MM` band) as well as hits. Off by default, so only true
///   overlaps (`Hit`) are highlighted.
/// - `isolate_hits`: when at least one actual overlap exists, hide every coil and
///   hardware group that is not part of an overlap, spotlighting the offending coils
///   and the parts they touch. A zero-hit report leaves normal visibility intact.
///   A transient override — leaving isolate restores groups to their prior visibility.
/// - `worst_violation_first`: order the loaded-design list worst-violation-first
///   (hits above near-misses above clears, then designs still being checked, hidden
///   last) instead of by load order.
///   Off by default, so the list stays in load order and a row never moves when its
///   checkbox is toggled or the async report lands; on, the part needing attention
///   surfaces at the top. `newest_loaded_first` is the tie-break within a severity
///   rank when this is on.
/// - `newest_loaded_first`: load-order direction for the list. `false` (default) puts
///   the oldest-loaded design first; `true` puts the most recently loaded first. With
///   `worst_violation_first` off it orders the whole list; with it on it only breaks
///   ties among equal-severity designs.
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViolationFilter {
    pub show_violations_only: bool,
    pub show_near_misses: bool,
    pub isolate_hits: bool,
    pub worst_violation_first: bool,
    pub newest_loaded_first: bool,
}

/// Centerline-to-CAD STEP surface deviation for the current coils. `None` until
/// the CAD banana GLB is loaded and harvested for the current coil set.
#[derive(Resource, Debug, Clone, Default)]
pub struct CadDeviation(pub Option<Result<CadDeviationReport, CadDeviationError>>);

/// Whether the expensive swept-solid/CAD reports are being recomputed off the
/// render thread. The analytic centerline clearance remains synchronous.
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReportComputeStatus {
    pub pending: bool,
}

/// Provenance summary parsed from the bundled `frame_contract.json`.
#[derive(Resource, Debug, Clone, PartialEq)]
pub struct CadOverlayInfo {
    pub step_exported_at_utc: String,
    pub mesh_nodes_total: usize,
    pub mesh_triangles_total: usize,
    pub max_reference_bbox_delta_mm: f64,
}

/// Last successfully loaded design source shown in the HUD.
#[derive(Resource, Debug, Clone, PartialEq)]
pub struct LoadedDesignInfo {
    pub source_name: String,
    pub source_kind: String,
    pub coil_count: usize,
    pub mesh_triangle_count: usize,
    pub contract_family: Option<String>,
    pub source_object_class: Option<String>,
    pub conversion_mode: Option<String>,
    pub mounting_layout: Option<String>,
    pub source_sha256: Option<String>,
    pub vacuum_lineage_ok: Option<bool>,
    pub finite_current_lineage_ok: Option<bool>,
    pub promotion_eligible: Option<bool>,
    pub validation_mean_mm: Option<f64>,
    pub validation_max_mm: Option<f64>,
    /// Worst-directed mounting-tolerance confinement-retention fraction (0..=1;
    /// 1.0 = fully retained). Precomputed/static — not a live clearance quantity.
    pub retention_worst: Option<f64>,
    /// Per-coil vacuum-only net EM loads bundled by the producer, paired to
    /// geometry by canonical banana index. Precomputed/static — drives the force
    /// arrows, never a live clearance-responsive quantity.
    pub forces: Option<Vec<hbt_clearance_core::CoilForce>>,
}

/// HUD/list label for the boot state, where no design has been loaded and the
/// viewer is showing the bundled `sample_coils.csv`. Honest empty state: the
/// viewer is never truly empty (the sample dataset is always present), so the
/// "nothing loaded" sentinel names the default rather than claiming emptiness.
pub const BUNDLED_DEFAULT_SOURCE_NAME: &str = "Bundled sample_coils.csv (default)";

/// `source_kind` value marking the boot reference scene — the state where no
/// external design has been loaded. The single discriminant the analysis pipeline
/// gates on, so "is a real design loaded?" has one source of truth.
pub const BUNDLED_DEFAULT_SOURCE_KIND: &str = "bundled_default";

impl LoadedDesignInfo {
    /// No loaded external design; callers that do not own startup coil state use
    /// a zero count while still naming the bundled default as the visible source.
    pub fn none() -> Self {
        Self::bundled_default(0)
    }

    /// The boot state after the bundled sample dataset has been inserted.
    pub fn bundled_default(coil_count: usize) -> Self {
        Self {
            source_name: BUNDLED_DEFAULT_SOURCE_NAME.to_string(),
            source_kind: BUNDLED_DEFAULT_SOURCE_KIND.to_string(),
            coil_count,
            mesh_triangle_count: 0,
            contract_family: None,
            source_object_class: None,
            conversion_mode: None,
            mounting_layout: None,
            source_sha256: None,
            vacuum_lineage_ok: None,
            finite_current_lineage_ok: None,
            promotion_eligible: None,
            validation_mean_mm: None,
            validation_max_mm: None,
            retention_worst: None,
            forces: None,
        }
    }

    /// True while the viewer shows the bundled boot scene with no external design
    /// loaded. The analysis pipeline runs only for a real design, so this is the
    /// gate for clearance/interference/hardware/CAD-deviation computation.
    pub fn is_bundled_default(&self) -> bool {
        self.source_kind == BUNDLED_DEFAULT_SOURCE_KIND
    }

    pub fn supports_banana_tip_mounting(&self) -> bool {
        !self.is_bundled_default()
            && self.mounting_layout.as_deref()
                == Some(hbt_clearance_core::BANANA_TIP_MOUNTING_LAYOUT)
    }

    pub fn with_mounting_layout(mut self, mounting_layout: Option<String>) -> Self {
        self.mounting_layout = mounting_layout;
        self
    }

    pub fn with_retention(mut self, retention_worst: Option<f64>) -> Self {
        self.retention_worst = retention_worst;
        self
    }

    pub fn with_forces(mut self, forces: Option<Vec<hbt_clearance_core::CoilForce>>) -> Self {
        self.forces = forces;
        self
    }

    pub fn csv(source_name: impl Into<String>, coil_count: usize) -> Self {
        Self {
            source_name: source_name.into(),
            source_kind: "coil_csv".to_string(),
            coil_count,
            mesh_triangle_count: 0,
            contract_family: None,
            source_object_class: None,
            conversion_mode: None,
            mounting_layout: None,
            source_sha256: None,
            vacuum_lineage_ok: None,
            finite_current_lineage_ok: None,
            promotion_eligible: None,
            validation_mean_mm: None,
            validation_max_mm: None,
            retention_worst: None,
            forces: None,
        }
    }
}

pub type LoadedDesignId = u64;

/// Per-shell display controls for flux surfaces decoded from raw Simsopt JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct FluxSurfaceDisplay {
    pub id: String,
    pub volume_label: Option<f64>,
    pub visible: bool,
    pub opacity: f32,
}

/// Scene tag for a rendered flux surface shell.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct FluxSurfaceTag {
    pub design_id: LoadedDesignId,
    pub surface_index: usize,
    pub volume_label: Option<f64>,
}

/// A loaded Boozer render artifact kept independently so several JSON designs can
/// be shown at once. `Coils` is rebuilt from the visible subset.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedJsonDesign {
    pub id: LoadedDesignId,
    pub visible: bool,
    pub info: LoadedDesignInfo,
    pub params: Params,
    pub coils: CoilSet,
    pub flux_surfaces: Vec<FluxSurfaceDisplay>,
    /// Primary source path for this design, when known. Single-file loads carry
    /// their source here; multi-file nested flux-surface loads use the first path as
    /// their primary path for legacy UI/session code.
    pub source_path: Option<PathBuf>,
    /// Every source file needed to reconstruct this design. Empty for path-less
    /// loads, one entry for ordinary file loads, and multiple entries for a nested
    /// flux-surface set loaded from several files.
    pub source_paths: Vec<PathBuf>,
}

/// Ordered list of Boozer JSON/viewer-sidecar designs available in the scene.
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct LoadedJsonDesigns {
    next_id: LoadedDesignId,
    pub designs: Vec<LoadedJsonDesign>,
}

impl LoadedJsonDesigns {
    pub fn add(
        &mut self,
        info: LoadedDesignInfo,
        params: Params,
        coils: CoilSet,
        source_path: Option<PathBuf>,
    ) -> LoadedDesignId {
        self.add_with_flux_surfaces(info, params, coils, Vec::new(), source_path)
    }

    pub fn add_with_flux_surfaces(
        &mut self,
        info: LoadedDesignInfo,
        params: Params,
        coils: CoilSet,
        flux_surfaces: Vec<FluxSurfaceDisplay>,
        source_path: Option<PathBuf>,
    ) -> LoadedDesignId {
        self.add_with_flux_surfaces_from_paths(
            info,
            params,
            coils,
            flux_surfaces,
            source_path.into_iter().collect(),
        )
    }

    pub fn add_with_flux_surfaces_from_paths(
        &mut self,
        info: LoadedDesignInfo,
        params: Params,
        coils: CoilSet,
        flux_surfaces: Vec<FluxSurfaceDisplay>,
        source_paths: Vec<PathBuf>,
    ) -> LoadedDesignId {
        let id = self.next_id;
        self.next_id += 1;
        let source_path = source_paths.first().cloned();
        self.designs.push(LoadedJsonDesign {
            id,
            visible: true,
            info,
            params,
            coils,
            flux_surfaces,
            source_path,
            source_paths,
        });
        id
    }

    /// Drop the design with `id`, returning it so the caller can despawn its scene
    /// entities. `None` when no design has that id (the id scheme never recycles, so
    /// a stale id simply finds nothing). The remaining designs keep their ids, so
    /// every other design's scene coil ids and expansion state stay valid.
    pub fn remove(&mut self, id: LoadedDesignId) -> Option<LoadedJsonDesign> {
        let index = self.designs.iter().position(|design| design.id == id)?;
        Some(self.designs.remove(index))
    }

    pub fn set_visible(&mut self, id: LoadedDesignId, visible: bool) -> bool {
        let Some(design) = self.designs.iter_mut().find(|design| design.id == id) else {
            return false;
        };
        design.visible = visible;
        true
    }

    pub fn toggle_visible(&mut self, id: LoadedDesignId) -> Option<bool> {
        let design = self.designs.iter_mut().find(|design| design.id == id)?;
        design.visible = !design.visible;
        Some(design.visible)
    }

    pub fn flux_surface_control(
        &self,
        id: LoadedDesignId,
        surface_index: usize,
    ) -> Option<&FluxSurfaceDisplay> {
        self.designs
            .iter()
            .find(|design| design.id == id)?
            .flux_surfaces
            .get(surface_index)
    }

    pub fn toggle_flux_surface_visible(
        &mut self,
        id: LoadedDesignId,
        surface_index: usize,
    ) -> Option<bool> {
        let control = self
            .designs
            .iter_mut()
            .find(|design| design.id == id)?
            .flux_surfaces
            .get_mut(surface_index)?;
        control.visible = !control.visible;
        Some(control.visible)
    }

    pub fn set_flux_surface_opacity(
        &mut self,
        id: LoadedDesignId,
        surface_index: usize,
        opacity: f32,
    ) -> bool {
        let Some(control) = self
            .designs
            .iter_mut()
            .find(|design| design.id == id)
            .and_then(|design| design.flux_surfaces.get_mut(surface_index))
        else {
            return false;
        };
        control.opacity = clamped_flux_opacity(f64::from(opacity)) as f32;
        true
    }

    pub fn active_params(&self) -> Params {
        self.designs
            .iter()
            .rev()
            .find(|design| design.visible)
            .map(|design| design.params.clone())
            .unwrap_or_default()
    }

    /// Every loaded design's coils paired with the design that owns them, in
    /// design-then-coil order — hidden designs included. Both the visible set and
    /// the display source are views over this, so there is one traversal order and
    /// one place a design's local coil becomes a scene coil.
    fn design_coils(&self) -> impl Iterator<Item = (&LoadedJsonDesign, &Coil)> + '_ {
        self.designs
            .iter()
            .flat_map(|design| design.coils.iter().map(move |coil| (design, coil)))
    }

    pub fn visible_coils(&self) -> CoilSet {
        CoilSet::from_coils(
            self.design_coils()
                .filter(|(design, _)| design.visible)
                .map(|(design, coil)| scene_coil(design, coil))
                .collect(),
        )
    }

    /// Every coil the display builds meshes for, each with the `Params` it is swept
    /// at. Shown coils come from `scene_coils` — the live [`Coils`] set, which is the
    /// only carrier of a coil-drag perturbation — at the params
    /// [`Self::coil_design_params`] resolves for them; a hidden design contributes
    /// nothing there, so its own (unperturbed) coils are appended at its own params.
    /// Coils of hidden designs are built too, and merely not drawn, so showing a
    /// design again costs a `Visibility` flip instead of a ~400k-triangle re-mesh.
    pub fn display_coils(
        &self,
        scene_coils: &CoilSet,
        fallback: &Params,
    ) -> Vec<CoilDisplayInputs> {
        let shown = scene_coils
            .iter()
            .cloned()
            .zip(self.coil_design_params(scene_coils, fallback))
            .map(|(coil, params)| CoilDisplayInputs { coil, params });
        let hidden = self
            .design_coils()
            .filter(|(design, _)| !design.visible)
            .map(|(design, coil)| CoilDisplayInputs {
                coil: scene_coil(design, coil),
                params: design.params.clone(),
            });
        shown.chain(hidden).collect()
    }

    /// Whether the source that owns `coil_id` is currently shown. An id in the
    /// [`scene_coil_id`] scheme is the owning design's to answer for: shown while that
    /// design is visible, NOT shown once the design is gone — a removed design's coil
    /// entities outlive the removal until the rebuild despawns them, and showing one
    /// would put geometry on screen with no list row left to control it. An id outside
    /// the scheme (raw CSV coils, the bundled scene) belongs to no design and is always
    /// shown. Same rule, same reason, as `csv_load::sync_design_entity_visibility`
    /// applies to a design's overlay entities.
    pub fn coil_source_shown(&self, coil_id: &str) -> bool {
        let Some(design_id) = design_id_of_scene_coil(coil_id) else {
            return true;
        };
        self.designs
            .iter()
            .find(|design| design.id == design_id)
            .is_some_and(|design| design.visible)
    }

    /// Each coil's own design `Params`, in iteration order — the cheap half of
    /// envelope building. The heavy half (assembly sweep + clash check +
    /// ORIENTED trimesh) happens inside the async report task
    /// (`scene::build_audit_coils`), off the main thread; measured (release),
    /// a single 1024-point measured-shape coil costs ~160 ms to
    /// assemble-and-check, and a ten-coil scene used to stall the frame for
    /// seconds doing it here.
    pub fn coil_design_params(&self, coils: &CoilSet, fallback: &Params) -> Vec<Params> {
        coils
            .iter()
            .map(|coil| {
                split_scene_coil_id(&coil.id)
                    .and_then(|(design_id, _)| {
                        self.designs.iter().find(|design| design.id == design_id)
                    })
                    .map(|design| design.params.clone())
                    .unwrap_or_else(|| fallback.clone())
            })
            .collect()
    }

    /// One [`CoilAuditKey`] per coil of `coils`, in iteration order: the loaded
    /// design a scene coil belongs to (CSV/non-design coils share one group),
    /// and its hardware family. This is what makes cross-design same-family
    /// pairs drop out of the swept-solid report — two banana designs are never
    /// installed together, and auditing a coil against its own variant from
    /// another design produced phantom hits and worst-case depth walks.
    pub fn coil_audit_keys(coils: &CoilSet) -> Vec<CoilAuditKey> {
        coils
            .iter()
            .map(|coil| CoilAuditKey {
                design: design_group_of(&coil.id),
                family: coil.family(),
            })
            .collect()
    }

    /// Whether the visible designs disagree about the banana coil section. When they
    /// do, no single `Params` describes the scene and any single-`Params` clearance
    /// number is wrong for every design but one.
    pub fn visible_sections_disagree(&self) -> bool {
        let mut visible = self.designs.iter().filter(|design| design.visible);
        let Some(first) = visible.next() else {
            return false;
        };
        visible.any(|design| {
            design.params.bracket_w_mm != first.params.bracket_w_mm
                || design.params.bracket_d_mm != first.params.bracket_d_mm
                || design.params.bracket_d_offset_mm != first.params.bracket_d_offset_mm
        })
    }

    pub fn is_empty(&self) -> bool {
        self.designs.is_empty()
    }
}

/// A flux surface's alpha clamped to the range the viewer will actually store:
/// never fully transparent (an invisible surface with a live row is a lost control),
/// never fully opaque (it would hide the coils it exists to be seen against). The one
/// owner of those bounds — [`LoadedJsonDesigns::set_flux_surface_opacity`] applies it,
/// and the slider compares against it rather than restating the numbers.
pub(crate) fn clamped_flux_opacity(value: f64) -> f64 {
    value.clamp(0.02, 0.95)
}

/// One design coil in scene form: the same geometry under the scene-unique id
/// [`scene_coil_id`] defines.
fn scene_coil(design: &LoadedJsonDesign, coil: &Coil) -> Coil {
    Coil {
        id: scene_coil_id(design.id, &coil.id),
        points: coil.points.clone(),
        frames: coil.frames.clone(),
        section: coil.section,
    }
}

/// Scene-unique coil id for a loaded design's coil: `json{design_id + 1}:{coil_id}`.
/// The `+1` keeps designs human-1-indexed in the visible id. SSOT for the id scheme
/// that `visible_coils` emits and [`design_id_of_scene_coil`] parses back, so the
/// hardware-contact rollup and the coil-coloring pass agree on the format.
pub fn scene_coil_id(design_id: LoadedDesignId, coil_id: &str) -> String {
    format!("{}:{}", scene_design_prefix(design_id), coil_id)
}

/// The scene-id prefix marking one loaded design's coils, e.g. `json1`. The one
/// owner of the `jsonN` naming that [`scene_coil_id`] embeds and UI text uses when
/// a design's display name alone cannot identify it (two designs may share one).
pub fn scene_design_prefix(design_id: LoadedDesignId) -> String {
    format!("json{}", design_id + 1)
}

/// Split a scene-unique coil id into its loaded-design id and exact local coil id.
/// Uses the first `:` emitted by [`scene_coil_id`], preserving any later delimiters
/// in the local id instead of silently changing its identity.
pub fn split_scene_coil_id(id: &str) -> Option<(LoadedDesignId, &str)> {
    let (scope, local_id) = id.strip_prefix("json")?.split_once(':')?;
    let human_index: LoadedDesignId = scope.parse().ok()?;
    Some((human_index.checked_sub(1)?, local_id))
}

/// Design-group id for the multi-design pair-audit rule: loaded designs map to
/// their (1-based) id, and every non-design coil (raw CSV loads) shares group 0.
pub fn design_group_of(coil_id: &str) -> u32 {
    design_id_of_scene_coil(coil_id)
        .map(|id| id as u32 + 1)
        .unwrap_or(0)
}

/// Recover the `LoadedDesignId` from a scene coil id produced by [`scene_coil_id`].
/// Returns `None` for ids not in that scheme (e.g. raw CSV coil ids), so callers
/// naturally skip non-design coils.
pub fn design_id_of_scene_coil(id: &str) -> Option<LoadedDesignId> {
    split_scene_coil_id(id).map(|(design_id, _)| design_id)
}

/// Trailing numeric suffix of a coil or mesh id (`banana_006` → 6,
/// `generated_coil_006` → 6, `json1:banana_006` → 6), or `None` when the id ends
/// without digits. This is the project's cross-artifact correspondence rule — the
/// same numeric-assignment convention `cad_surface_deviation` uses to pair STEP
/// surfaces with coils — used to pair a design's solid display meshes with the
/// coil whose contact verdict they should show.
pub fn trailing_number(id: &str) -> Option<u64> {
    let digits = id.chars().rev().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    id[id.len() - digits..].parse().ok()
}

/// Scene coil id corresponding to a solid overlay's numeric suffix. When a
/// solid belongs to a loaded design, only that design's scene-prefixed coils can
/// match; built-in solids match the currently visible coil with the same suffix.
pub fn coil_id_for_solid<'a>(coils: &'a CoilSet, solid: &CoilSolidTag) -> Option<&'a str> {
    let solid_number = trailing_number(&solid.mesh_id)?;
    coils
        .iter()
        .find(|coil| {
            trailing_number(&coil.id) == Some(solid_number)
                && match solid.design_id {
                    Some(design_id) => design_id_of_scene_coil(&coil.id) == Some(design_id),
                    None => true,
                }
        })
        .map(|coil| coil.id.as_str())
}

/// Rollup of one loaded design's hardware status in the latest report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesignViolationSummary {
    pub hit_coils: usize,
    pub near_coils: usize,
}

impl DesignViolationSummary {
    pub fn has_violation(&self) -> bool {
        self.hit_coils > 0 || self.near_coils > 0
    }

    pub fn severity(&self) -> HardwareSeverity {
        if self.hit_coils > 0 {
            HardwareSeverity::Hit
        } else if self.near_coils > 0 {
            HardwareSeverity::Near
        } else {
            HardwareSeverity::Clear
        }
    }
}

/// This design's hit/near coil counts in the latest report, or `None` while no
/// report has been computed. Hidden designs are handled by callers so the panel
/// never reports a hidden design as "clear".
pub fn design_violation_summary(
    hardware: &HardwareContacts,
    design_id: LoadedDesignId,
) -> Option<DesignViolationSummary> {
    hardware.0.as_ref().map(|contacts| {
        contacts
            .iter()
            .filter(|contact| design_id_of_scene_coil(&contact.coil) == Some(design_id))
            .fold(
                DesignViolationSummary {
                    hit_coils: 0,
                    near_coils: 0,
                },
                |mut summary, contact| {
                    match contact.severity() {
                        HardwareSeverity::Hit => summary.hit_coils += 1,
                        HardwareSeverity::Near => summary.near_coils += 1,
                        HardwareSeverity::Clear => {}
                    }
                    summary
                },
            )
    })
}

/// Scene coil ids (`json{N}:…`) the latest report flags as hitting hardware
/// (`HardwareSeverity::Hit`). Empty while no report has run, or when the latest
/// report is clear. Drives hit-isolation: only these coils stay visible when
/// [`ViolationFilter::isolate_hits`] is set and this set is non-empty.
pub fn hit_coil_ids(hardware: &HardwareContacts) -> BTreeSet<String> {
    let Some(contacts) = hardware.0.as_ref() else {
        return BTreeSet::new();
    };
    contacts
        .iter()
        .filter(|contact| contact.severity() == HardwareSeverity::Hit)
        .map(|contact| contact.coil.clone())
        .collect()
}

/// Static-hardware `target_key`s with at least one hit coil in the latest
/// report. Empty while no report has run. A hardware group stays visible under
/// hit-isolation iff its [`Group::target_key`] is in this set.
pub fn hit_target_keys(hardware: &HardwareContacts) -> BTreeSet<String> {
    let Some(contacts) = hardware.0.as_ref() else {
        return BTreeSet::new();
    };
    contacts
        .iter()
        .flat_map(|contact| contact.targets.iter())
        .filter(|target| target.severity() == HardwareSeverity::Hit)
        .map(|target| target.target_key.clone())
        .collect()
}

/// Tags render-artifact-generated meshes so per-design toggles can hide them.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadedDesignEntityTag {
    pub design_id: LoadedDesignId,
}

/// Visible status for the most recent load attempt.
#[derive(Resource, Debug, Clone, PartialEq)]
pub struct DesignLoadStatus {
    pub severity: DesignLoadSeverity,
    pub message: Option<String>,
}

impl Default for DesignLoadStatus {
    fn default() -> Self {
        Self {
            severity: DesignLoadSeverity::Info,
            message: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesignLoadSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Deserialize)]
struct FrameContract {
    source_step: ContractSourceStep,
    frame_transform: ContractFrameTransform,
    generated_glb: ContractGeneratedGlb,
}

#[derive(Deserialize)]
struct ContractSourceStep {
    file_name_timestamp_utc: String,
}

#[derive(Deserialize)]
struct ContractFrameTransform {
    max_reference_bbox_delta_mm: f64,
}

#[derive(Deserialize)]
struct ContractGeneratedGlb {
    mesh_nodes_total: usize,
    mesh_triangles_total: usize,
}

impl CadOverlayInfo {
    fn from_contract() -> Self {
        let contract: FrameContract =
            serde_json::from_str(FRAME_CONTRACT).expect("bundled frame_contract.json must parse");
        Self {
            step_exported_at_utc: contract.source_step.file_name_timestamp_utc,
            mesh_nodes_total: contract.generated_glb.mesh_nodes_total,
            mesh_triangles_total: contract.generated_glb.mesh_triangles_total,
            max_reference_bbox_delta_mm: contract.frame_transform.max_reference_bbox_delta_mm,
        }
    }
}

/// Filament (centerline tube) vs As-built winding-pack display
/// mode. Defaults to As-built so the true coil-pack solids show on launch.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    /// Show conductor tubes only.
    Filament,
    /// Also show the as-built winding packs.
    #[default]
    AsBuilt,
}

/// Colour coils by ±pair grouping or by clearance status.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMode {
    /// Colour by ±pair (circular-mean-φ grouping).
    #[default]
    Pair,
    /// Colour by red/amber/green clearance status.
    Clearance,
}

/// Whether the automatic cross-family overlap highlight dims coils that are *not*
/// part of a banana↔umbilic overlap. Default ON (the historic behaviour): whenever
/// such an overlap exists, every coil outside it drops to a faint alpha so the
/// overlap is visually discoverable. Turned OFF, every coil keeps full opacity — the
/// overlapping coils still recolour red and the cross-family beacon still marks the
/// contact, so the overlap stays discoverable without hiding the rest of the coils.
/// Only gates the *automatic* dim; a coil pair the user hovers or focuses still dims
/// the others as transient interaction feedback.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct DimNonOverlapping(pub bool);

impl Default for DimNonOverlapping {
    fn default() -> Self {
        Self(true)
    }
}

/// Cutaway clip mode (mirrors the HTML `cut-mode` dropdown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CutawayMode {
    /// No clipping.
    #[default]
    Off,
    /// Rotating poloidal clip plane (normal sweeps the toroidal angle).
    Toroidal,
    /// Horizontal clip plane at a given height.
    Equatorial,
}

/// Cutaway state: the mode plus a normalised slider position in `[0, 1]` (toroidal
/// angle fraction, or equatorial-height fraction).
#[derive(Resource, Debug, Clone, Copy, PartialEq, Default)]
pub struct CutawayState {
    pub mode: CutawayMode,
    /// Normalised slider position `[0, 1]`; meaning depends on `mode`.
    pub position: f32,
}

// --- Message (buffered event) -----------------------------------------------

/// Written when the coils or params change (e.g. a CSV reload), so dependent
/// systems recolour, rebuild geometry, redraw the callout, and refit the camera.
/// In Bevy 0.18 buffered events are `Message`s (read via `MessageReader`); the
/// `Event` trait is reserved for observer-triggered events.
#[derive(Message, Debug, Clone, Copy)]
pub struct CoilsChanged;

// --- Group material table (ported from the HTML `GROUPS`) -------------------

/// A machine part group. Each maps to a `StandardMaterial` and a default
/// visibility, ported verbatim from the HTML `GROUPS` table plus the two new
/// `banana_*` nodes the HTML never rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Vessel,
    Shells,
    Sensors,
    Solenoid,
    Remc,
    FramePieces,
    Sample,
    Banana,
    LimiterSections,
    QuartzSpoolsGeneric,
    QuartzSpoolsThick,
    Umbilic,
    CadCoil,
    GeneratedCoil,
}

impl Group {
    /// All groups, for building per-group UI toggles.
    pub const ALL: [Group; 14] = [
        Group::Vessel,
        Group::Shells,
        Group::Sensors,
        Group::Solenoid,
        Group::Remc,
        Group::FramePieces,
        Group::Sample,
        Group::Banana,
        Group::LimiterSections,
        Group::QuartzSpoolsGeneric,
        Group::QuartzSpoolsThick,
        Group::Umbilic,
        Group::CadCoil,
        Group::GeneratedCoil,
    ];

    pub fn from_hardware_group(group: HardwareGroup) -> Self {
        match group {
            HardwareGroup::Vessel => Group::Vessel,
            HardwareGroup::Shells => Group::Shells,
            HardwareGroup::Sensors => Group::Sensors,
            HardwareGroup::Solenoid => Group::Solenoid,
            HardwareGroup::Remc => Group::Remc,
            HardwareGroup::FramePieces => Group::FramePieces,
            HardwareGroup::Sample => Group::Sample,
            HardwareGroup::Banana => Group::Banana,
            HardwareGroup::LimiterSections => Group::LimiterSections,
            HardwareGroup::QuartzSpoolsGeneric => Group::QuartzSpoolsGeneric,
            HardwareGroup::QuartzSpoolsThick => Group::QuartzSpoolsThick,
            HardwareGroup::Umbilic => Group::Umbilic,
            HardwareGroup::CadCoil => Group::CadCoil,
            HardwareGroup::GeneratedCoil => Group::GeneratedCoil,
        }
    }

    pub fn hardware_group(&self) -> HardwareGroup {
        match self {
            Group::Vessel => HardwareGroup::Vessel,
            Group::Shells => HardwareGroup::Shells,
            Group::Sensors => HardwareGroup::Sensors,
            Group::Solenoid => HardwareGroup::Solenoid,
            Group::Remc => HardwareGroup::Remc,
            Group::FramePieces => HardwareGroup::FramePieces,
            Group::Sample => HardwareGroup::Sample,
            Group::Banana => HardwareGroup::Banana,
            Group::LimiterSections => HardwareGroup::LimiterSections,
            Group::QuartzSpoolsGeneric => HardwareGroup::QuartzSpoolsGeneric,
            Group::QuartzSpoolsThick => HardwareGroup::QuartzSpoolsThick,
            Group::Umbilic => HardwareGroup::Umbilic,
            Group::CadCoil => HardwareGroup::CadCoil,
            Group::GeneratedCoil => HardwareGroup::GeneratedCoil,
        }
    }

    pub fn target_key(&self) -> &'static str {
        self.hardware_group().key()
    }

    /// Legend label for this group (the HTML `GROUPS[g].label`).
    pub fn label(&self) -> &'static str {
        self.hardware_group().label()
    }

    /// Whether the group is shown by default (HTML `on` flag; `false` for
    /// `frame_pieces`, `sample`, the new `banana_*` reference nodes, and the
    /// static generated overlay that is superseded by loaded Boozer JSON designs).
    pub fn default_visible(&self) -> bool {
        !matches!(
            self,
            Group::FramePieces | Group::Sample | Group::Banana | Group::GeneratedCoil
        )
    }

    /// Convenience: the default `Visibility` for this group.
    pub fn default_visibility(&self) -> Visibility {
        if self.default_visible() {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        }
    }

    /// Whether this group is static machine hardware that loaded coils must not
    /// collide with. Render-only context groups still map and draw, but the shared
    /// core inventory decides whether the contact check harvests them.
    pub fn is_static_hardware(&self) -> bool {
        self.hardware_group().is_static_hardware()
    }

    /// Per-group `StandardMaterial`, ported from the HTML `GROUPS` table. Defaults
    /// are metallic 0.25 / roughness 0.55 / opaque / single-sided unless a group
    /// overrides them. Transparent groups use `AlphaMode::Blend`; the vessel is
    /// additionally double-sided with depth-write off (matches `side:2, dw:false`).
    pub fn material(&self) -> StandardMaterial {
        match self {
            Group::Vessel => StandardMaterial {
                base_color: Color::srgb_u8(0x9f, 0xb6, 0xc9).with_alpha(0.16),
                metallic: 0.25,
                perceptual_roughness: 0.55,
                alpha_mode: AlphaMode::Blend,
                cull_mode: None,
                double_sided: true,
                ..default()
            },
            Group::Shells => StandardMaterial {
                base_color: Color::srgb_u8(0xc7, 0xcc, 0xd3).with_alpha(0.50),
                metallic: 0.4,
                perceptual_roughness: 0.45,
                alpha_mode: AlphaMode::Blend,
                ..default()
            },
            Group::Sensors => opaque(Color::srgb_u8(0x33, 0xd1, 0x7a), 0.95),
            Group::Solenoid => opaque(Color::srgb_u8(0xb0, 0x72, 0xe0), 0.95),
            Group::Remc => opaque(Color::srgb_u8(0xe0, 0x82, 0x3c), 0.95),
            Group::FramePieces => StandardMaterial {
                base_color: Color::srgb_u8(0x7f, 0x88, 0x96),
                metallic: 0.5,
                perceptual_roughness: 0.4,
                ..default()
            },
            Group::Sample => opaque(Color::srgb_u8(0xd9, 0xc0, 0x8a), 1.0),
            Group::Banana => opaque(Color::srgb_u8(0x8a, 0xa0, 0xc0), 1.0),
            // Limiter sections: machined metallic grey, opaque like the frame pieces.
            Group::LimiterSections => StandardMaterial {
                base_color: Color::srgb_u8(0x8a, 0x93, 0xa3),
                metallic: 0.5,
                perceptual_roughness: 0.4,
                ..default()
            },
            // Quartz spools: pale translucent blue-white (quartz), so the rings read
            // through to the structure behind them. Blended like the vessel/shells.
            Group::QuartzSpoolsGeneric => StandardMaterial {
                base_color: Color::srgb_u8(0xcf, 0xe0, 0xff).with_alpha(0.50),
                metallic: 0.1,
                perceptual_roughness: 0.3,
                alpha_mode: AlphaMode::Blend,
                ..default()
            },
            // Thick quartz spools: a warmer pale tint to distinguish them from the
            // generic ring while keeping the translucent quartz read.
            Group::QuartzSpoolsThick => StandardMaterial {
                base_color: Color::srgb_u8(0xe6, 0xe0, 0xff).with_alpha(0.55),
                metallic: 0.1,
                perceptual_roughness: 0.3,
                alpha_mode: AlphaMode::Blend,
                ..default()
            },
            // Umbilic duct (teal), opaque like the other vacuum-system structure.
            Group::Umbilic => opaque(Color::srgb_u8(0x2a, 0xa1, 0x98), 0.95),
            Group::CadCoil => StandardMaterial {
                base_color: Color::srgb_u8(0xf0, 0xc4, 0x38).with_alpha(0.72),
                metallic: 0.35,
                perceptual_roughness: 0.5,
                alpha_mode: AlphaMode::Blend,
                double_sided: true,
                cull_mode: None,
                ..default()
            },
            // Sim-generated coil solids (cyan), distinct from the as-drawn CAD gold
            // and the simsopt filament tubes; same translucent style as `CadCoil` so
            // the two solid layers read as a pair.
            Group::GeneratedCoil => StandardMaterial {
                base_color: Color::srgb_u8(0x30, 0xc8, 0xd0).with_alpha(0.72),
                metallic: 0.35,
                perceptual_roughness: 0.5,
                alpha_mode: AlphaMode::Blend,
                double_sided: true,
                cull_mode: None,
                ..default()
            },
        }
    }

    /// Map a GLB node/mesh name to its group (the HTML `MANIFEST[].group`), plus
    /// the two new `banana_*` nodes. Returns `None` for an unrecognised name so
    /// the caller can decide how to handle it (skip + warn).
    pub fn from_node_name(name: &str) -> Option<Group> {
        HardwareGroup::from_node_name(name).map(Group::from_hardware_group)
    }
}

/// Default opaque material with the group's standard metallic/roughness; `alpha`
/// stays in `base_color` so semi-opaque groups (sensors/solenoid/remc at 0.95)
/// match the HTML without flipping to blended rendering.
fn opaque(color: Color, alpha: f32) -> StandardMaterial {
    StandardMaterial {
        base_color: color.with_alpha(alpha),
        metallic: 0.25,
        perceptual_roughness: 0.55,
        ..default()
    }
}

/// Human-readable part label for a GLB node name (the HTML `NICE` map), falling
/// back to a title-cased version of the raw name for anything unmapped.
pub fn nice_label(name: &str) -> String {
    let mapped = match name {
        "vessel_large_ports" => "Vessel - large ports",
        "vessel_small_ports" => "Vessel - small ports",
        "shells" => "Conducting shells",
        "sensors_PA" => "PA sensor shields",
        "sensors_TA" => "TA frames & sensors",
        "mounts_HFS_sol" => "HFS solenoid mounts",
        "mounts_LFS_sol" => "LFS solenoid",
        "remc_end_flange" => "REMC end-flange",
        "remc_mid_chamber" => "REMC mid-chamber",
        "remc_shaft_collars" => "REMC shaft collars",
        "sample_HFS_angled" => "HFS angled (sample)",
        "sample_HFS_flat" => "HFS flat (sample)",
        "sample_LFS_angled" => "LFS angled (sample)",
        "frame_piece_bend" => "Frame piece - bend",
        "frame_piece_body1" => "Frame piece - body 1",
        "frame_piece_body2" => "Frame piece - body 2",
        "frame_piece_body3" => "Frame piece - body 3",
        "frame_piece_body4" => "Frame piece - body 4",
        "frame_piece_body5" => "Frame piece - body 5",
        "frame_piece_body6" => "Frame piece - body 6",
        "frame_piece_end" => "Frame piece - end",
        "banana_frame_channel" => "Banana - frame channel",
        "banana_collars" => "Banana - collars",
        "limiter_sections" => "Limiter sections",
        "quartz_spools_generic" => "Quartz spools - generic ring",
        "quartz_spools_thick" => "Quartz spools - thick",
        "umbilic" => "Umbilic circle",
        _ => return title_case(name),
    };
    mapped.to_string()
}

/// Title-case fallback: split on `_`, capitalise each word, join with spaces.
fn title_case(name: &str) -> String {
    name.split('_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    /// Mistake Book Pattern 12: the `json{N}:` → design-id `+1` round trip is
    /// exactly the arithmetic that pattern says must carry a DIRECT unit test,
    /// and `design_group_of` now decides which coil↔coil pairs are measured at
    /// all (the HUD `cc` path through `compute_grouped`).
    #[test]
    fn design_group_of_round_trips_scene_ids_and_buckets_the_rest() {
        use super::{design_group_of, scene_coil_id};
        // A loaded design's group is its human-visible 1-based id.
        assert_eq!(design_group_of(&scene_coil_id(0, "banana_001")), 1);
        assert_eq!(design_group_of(&scene_coil_id(41, "banana_007")), 42);
        // Every non-design coil (raw CSV load) shares group 0, which no loaded
        // design can collide with because loaded groups start at 1.
        assert_eq!(design_group_of("banana_001"), 0);
        assert_eq!(design_group_of("json:missing_index"), 0);
        assert_eq!(
            design_group_of("json0:underflow"),
            0,
            "human ids are 1-based"
        );
    }

    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct ContractProvenance {
        sample_coils: ContractSampleCoils,
    }

    #[derive(Deserialize)]
    struct ContractSampleCoils {
        run_id: String,
        source_biot_savart: String,
        source_biot_savart_sha256: String,
        source_git_hash: String,
    }

    fn meta_value<'a>(meta: &'a [(String, String)], key: &str) -> &'a str {
        meta.iter()
            .find_map(|(name, value)| (name == key).then_some(value.as_str()))
            .expect("sample CSV metadata key exists")
    }

    #[test]
    fn node_map_covers_every_known_node() {
        // The assembly GLB nodes (HTML MANIFEST names), the two banana nodes, and the
        // three spliced-in Vectorworks STEP parts (limiter + quartz spools) all map.
        for name in [
            "vessel_large_ports",
            "vessel_small_ports",
            "shells",
            "sensors_PA",
            "sensors_TA",
            "mounts_HFS_sol",
            "mounts_LFS_sol",
            "remc_end_flange",
            "remc_mid_chamber",
            "remc_shaft_collars",
            "sample_HFS_angled",
            "sample_HFS_flat",
            "sample_LFS_angled",
            "frame_piece_bend",
            "frame_piece_body1",
            "frame_piece_body2",
            "frame_piece_body3",
            "frame_piece_body4",
            "frame_piece_body5",
            "frame_piece_body6",
            "frame_piece_end",
            "banana_frame_channel",
            "banana_collars",
            "limiter_sections",
            "quartz_spools_generic",
            "quartz_spools_thick",
            "banana_coil_1",
            "generated_coil_1",
        ] {
            assert!(
                Group::from_node_name(name).is_some(),
                "unmapped GLB node: {name}"
            );
        }
        assert!(Group::from_node_name("nonexistent_node").is_none());
    }

    #[test]
    fn default_visibility_matches_html_on_flags() {
        // HTML: frame_pieces/sample default off; everything else on. Banana off (new).
        assert!(Group::Vessel.default_visible());
        assert!(Group::Shells.default_visible());
        assert!(!Group::FramePieces.default_visible());
        assert!(!Group::Sample.default_visible());
        assert!(!Group::Banana.default_visible());
        assert!(Group::CadCoil.default_visible());
    }

    #[test]
    fn nice_label_falls_back_to_title_case() {
        assert_eq!(nice_label("remc_mid_chamber"), "REMC mid-chamber");
        assert_eq!(nice_label("frame_piece_body1"), "Frame piece - body 1");
        assert_eq!(nice_label("some_new_part"), "Some New Part");
    }

    #[test]
    fn is_static_hardware_excludes_render_only_groups() {
        for group in Group::ALL {
            let expected = !matches!(
                group,
                Group::Banana | Group::CadCoil | Group::GeneratedCoil | Group::Umbilic
            );
            assert_eq!(
                group.is_static_hardware(),
                expected,
                "{group:?} hardware classification"
            );
        }
        assert!(!Group::Banana.is_static_hardware());
        assert!(!Group::CadCoil.is_static_hardware());
        assert!(!Group::GeneratedCoil.is_static_hardware());
        assert!(!Group::Umbilic.is_static_hardware());
        // Render-only context still maps; visibility policy is separate from contact policy.
        assert!(!Group::Banana.default_visible());
        assert_eq!(
            Group::from_node_name("banana_frame_channel"),
            Some(Group::Banana)
        );
        assert!(Group::Umbilic.default_visible());
        assert_eq!(Group::from_node_name("umbilic"), Some(Group::Umbilic));
    }

    #[test]
    fn app_group_mapping_uses_core_hardware_inventory() {
        for group in HardwareGroup::ALL {
            assert_eq!(Group::from_hardware_group(group).hardware_group(), group);
            for name in group.exact_node_names() {
                assert_eq!(
                    Group::from_node_name(name).map(|mapped| mapped.hardware_group()),
                    Some(group)
                );
            }
        }
        assert_eq!(Group::from_node_name("banana_coil_1"), Some(Group::CadCoil));
        assert_eq!(
            Group::from_node_name("generated_coil_1"),
            Some(Group::GeneratedCoil)
        );
    }

    #[test]
    fn toggle_visible_drives_visible_coils_and_active_params() {
        // The state machine behind the per-design "x" toggle: flipping `visible`
        // adds/removes exactly that design's coils from `visible_coils` (scene-id
        // namespaced) and re-points `active_params` at the last still-visible design.
        let design = |coil_id: &str| {
            CoilSet::from_coils(vec![Coil {
                id: coil_id.to_string(),
                points: vec![[0.0, 0.0, 0.0]],
                frames: None,
                section: None,
            }])
        };
        let mut designs = LoadedJsonDesigns::default();
        let a = designs.add(
            LoadedDesignInfo::csv("a", 1),
            Params::default(),
            design("ca"),
            None,
        );
        let b = designs.add(
            LoadedDesignInfo::csv("b", 1),
            Params::default(),
            design("cb"),
            None,
        );

        // Both visible on load: both designs' coils present under their scene ids.
        let ids: Vec<String> = designs
            .visible_coils()
            .iter()
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(ids, vec!["json1:ca".to_string(), "json2:cb".to_string()]);

        // Toggle design `a` off → only `b`'s coil remains; `active_params` follows the
        // last visible design (`b`).
        assert_eq!(designs.toggle_visible(a), Some(false));
        let ids: Vec<String> = designs
            .visible_coils()
            .iter()
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(ids, vec!["json2:cb".to_string()]);

        // Toggle `b` off too → no coils visible; `active_params` falls back to default.
        assert_eq!(designs.toggle_visible(b), Some(false));
        assert!(designs.visible_coils().is_empty());
        assert_eq!(designs.active_params(), Params::default());

        // Toggling `a` back on restores exactly its coil (idempotent, no duplication).
        assert_eq!(designs.toggle_visible(a), Some(true));
        let ids: Vec<String> = designs
            .visible_coils()
            .iter()
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(ids, vec!["json1:ca".to_string()]);

        // An unknown id never mutates state.
        assert_eq!(designs.toggle_visible(99), None);
    }

    #[test]
    fn remove_drops_one_design_and_leaves_the_rest_intact() {
        let design = |coil_id: &str| {
            CoilSet::from_coils(vec![Coil {
                id: coil_id.to_string(),
                points: vec![[0.0, 0.0, 0.0]],
                frames: None,
                section: None,
            }])
        };
        let mut designs = LoadedJsonDesigns::default();
        let a = designs.add(
            LoadedDesignInfo::csv("a", 1),
            Params::default(),
            design("ca"),
            None,
        );
        let b = designs.add(
            LoadedDesignInfo::csv("b", 1),
            Params::default(),
            design("cb"),
            None,
        );

        // Removing the first design returns it and drops exactly its coil from the
        // visible set; the second design keeps its id and scene coil id.
        let removed = designs.remove(a).expect("design a present");
        assert_eq!(removed.id, a);
        let ids: Vec<String> = designs
            .visible_coils()
            .iter()
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(ids, vec!["json2:cb".to_string()]);
        assert_eq!(designs.designs.len(), 1);

        // Removing the last leaves an empty set; an unknown id is a no-op.
        assert!(designs.remove(b).is_some());
        assert!(designs.is_empty());
        assert!(designs.remove(a).is_none());
    }

    #[test]
    fn scene_coil_id_round_trips_to_design_id() {
        // `visible_coils` emits json{design_id+1}:{coil}; the rollup recovers it.
        assert_eq!(scene_coil_id(0, "banana_001"), "json1:banana_001");
        assert_eq!(scene_coil_id(4, "c"), "json5:c");
        assert_eq!(design_id_of_scene_coil("json1:banana_001"), Some(0));
        assert_eq!(design_id_of_scene_coil("json5:c"), Some(4));
        // Raw CSV ids carry no design prefix, so the rollup skips them.
        assert_eq!(design_id_of_scene_coil("banana_001"), None);
        assert_eq!(
            split_scene_coil_id("json1:other:banana_001"),
            Some((0, "other:banana_001")),
            "local-id delimiters remain part of the local identity"
        );
        assert_eq!(design_id_of_scene_coil("json:notanumber"), None);
    }

    #[test]
    fn trailing_number_pairs_meshes_with_coils() {
        // The numeric-correspondence rule: solid `generated_coil_006` shows the
        // verdict of coil `json1:banana_006`.
        assert_eq!(trailing_number("banana_006"), Some(6));
        assert_eq!(trailing_number("generated_coil_006"), Some(6));
        assert_eq!(trailing_number("json1:banana_006"), Some(6));
        assert_eq!(trailing_number("frame_piece_body1"), Some(1));
        assert_eq!(trailing_number("001"), Some(1));
        // No trailing digits → no per-coil identity.
        assert_eq!(trailing_number("shells"), None);
        assert_eq!(trailing_number(""), None);
    }

    #[test]
    fn coil_solid_identity_uses_design_scope_when_present() {
        let coils = CoilSet::from_coils(vec![
            Coil::new(scene_coil_id(0, "banana_001"), Vec::new()),
            Coil::new(scene_coil_id(1, "banana_001"), Vec::new()),
            Coil::new("2".to_string(), Vec::new()),
        ]);

        let design_solid = CoilSolidTag {
            mesh_id: "generated_coil_001".to_string(),
            design_id: Some(1),
            fallback_group: Group::GeneratedCoil,
        };
        assert_eq!(
            coil_id_for_solid(&coils, &design_solid),
            Some("json2:banana_001"),
            "loaded-design solids should color from the matching design's scene coil"
        );

        let built_in_solid = CoilSolidTag {
            mesh_id: "banana_coil_2".to_string(),
            design_id: None,
            fallback_group: Group::CadCoil,
        };
        assert_eq!(
            coil_id_for_solid(&coils, &built_in_solid),
            Some("2"),
            "built-in coil solids should color from the visible coil with the same suffix"
        );
    }

    #[test]
    fn design_violation_summary_rolls_up_hit_and_near_coils_per_design() {
        let violation = |coil: &str, severity: HardwareSeverity| HardwareViolation {
            coil: coil.to_string(),
            targets: match severity {
                HardwareSeverity::Clear => Vec::new(),
                HardwareSeverity::Near => vec![hbt_clearance_core::HardwareTargetContact {
                    target_key: "sensors".to_string(),
                    target_label: "Sensor arrays".to_string(),
                    contact: hbt_clearance_core::Contact {
                        gap_mm: 2.0,
                        witness: None,
                        overlapping: false,
                    },
                    severity: HardwareSeverity::Near,
                    marker: None,
                    regions: Vec::new(),
                    target_convex: true,
                }],
                HardwareSeverity::Hit => vec![hbt_clearance_core::HardwareTargetContact {
                    target_key: "vessel".to_string(),
                    target_label: "Vacuum vessel".to_string(),
                    contact: hbt_clearance_core::Contact {
                        gap_mm: 0.0,
                        witness: None,
                        overlapping: true,
                    },
                    severity: HardwareSeverity::Hit,
                    marker: None,
                    regions: Vec::new(),
                    target_convex: true,
                }],
            },
        };
        // design 0 -> json1:, design 1 -> json2: (scene_coil_id is design.id + 1).
        let report = HardwareContacts(Some(vec![
            violation("json1:a", HardwareSeverity::Hit),
            violation("json1:b", HardwareSeverity::Clear),
            violation("json1:c", HardwareSeverity::Near),
            violation("json2:a", HardwareSeverity::Hit),
            violation("plaincsvid", HardwareSeverity::Hit),
        ]));

        assert_eq!(
            design_violation_summary(&report, 0),
            Some(DesignViolationSummary {
                hit_coils: 1,
                near_coils: 1
            })
        );
        assert_eq!(
            design_violation_summary(&report, 1),
            Some(DesignViolationSummary {
                hit_coils: 1,
                near_coils: 0
            })
        );
        assert_eq!(
            design_violation_summary(&report, 7),
            Some(DesignViolationSummary {
                hit_coils: 0,
                near_coils: 0
            })
        );
        // No report computed yet → None (consumers show no badge/tint change, not
        // a false "clear").
        assert_eq!(design_violation_summary(&HardwareContacts(None), 0), None);
    }

    #[test]
    fn hit_helpers_select_only_report_hit_coils_and_keys() {
        use hbt_clearance_core::{Contact, HardwareTargetContact};
        let target =
            |key: &str, severity: HardwareSeverity, overlapping: bool| HardwareTargetContact {
                target_key: key.to_string(),
                target_label: key.to_string(),
                contact: Contact {
                    gap_mm: if severity == HardwareSeverity::Hit {
                        0.0
                    } else {
                        3.0
                    },
                    witness: None,
                    overlapping,
                },
                severity,
                marker: None,
                regions: Vec::new(),
                target_convex: true,
            };
        // banana_003 hits sensors (and is near remc); banana_002 is near vessel only;
        // banana_005 is clear. The overlap flags are deliberately inverted on the
        // non-clear rows so this pins the report severity as the single authority.
        let report = HardwareContacts(Some(vec![
            HardwareViolation {
                coil: "json1:banana_003".to_string(),
                targets: vec![
                    target("sensors", HardwareSeverity::Hit, false),
                    target("remc", HardwareSeverity::Near, true),
                ],
            },
            HardwareViolation {
                coil: "json1:banana_002".to_string(),
                targets: vec![target("vessel", HardwareSeverity::Near, false)],
            },
            HardwareViolation {
                coil: "json1:banana_005".to_string(),
                targets: Vec::new(),
            },
        ]));

        let hits = hit_coil_ids(&report);
        assert_eq!(hits.len(), 1);
        assert!(hits.contains("json1:banana_003"));

        // Only the hit target key is returned; near-only keys are excluded.
        let keys = hit_target_keys(&report);
        assert_eq!(keys.len(), 1);
        assert!(keys.contains("sensors"));
        assert!(!keys.contains("remc"));
        assert!(!keys.contains("vessel"));

        // No report computed yet → empty sets, never a panic.
        assert!(hit_coil_ids(&HardwareContacts(None)).is_empty());
        assert!(hit_target_keys(&HardwareContacts(None)).is_empty());
    }

    #[test]
    fn bundled_dataset_parses_sample_coils() {
        let (_, coils) = bundled_dataset();
        assert!(!coils.is_empty(), "sample CSV must yield coils");
        // Boot runs no analysis, but the bundled coils must still be a valid
        // clearance input once a real design path computes them.
        let report = hbt_clearance_core::compute(&coils, &Params::default());
        assert!(report.cc_min.is_finite());
    }

    #[test]
    fn state_plugin_boots_with_bundled_reference_scene() {
        let (_, expected_coils) = bundled_dataset();
        let mut app = App::new();
        app.add_plugins(StatePlugin);

        let coils = app.world().resource::<Coils>();
        let loaded_info = app.world().resource::<LoadedDesignInfo>();

        assert_eq!(
            coils.0.len(),
            expected_coils.len(),
            "startup must expose the bundled sample coils to the render/color systems"
        );
        // The bundled boot scene is render-only: no analysis runs until a real
        // design is loaded, so every report resource is empty.
        assert!(
            app.world().resource::<Clearance>().0.is_none(),
            "no clearance analysis at boot"
        );
        assert!(
            app.world().resource::<Interference>().0.is_none(),
            "no interference analysis at boot"
        );
        assert!(
            app.world().resource::<HardwareContacts>().0.is_none(),
            "no hardware-contact analysis at boot"
        );
        assert!(
            app.world().resource::<CadDeviation>().0.is_none(),
            "no CAD-deviation analysis at boot"
        );
        assert!(
            loaded_info.is_bundled_default(),
            "boot state is the bundled default until a design is loaded"
        );
        assert_eq!(
            loaded_info.coil_count,
            expected_coils.len(),
            "startup HUD provenance should match the visible bundled sample"
        );
    }

    #[test]
    fn sample_coils_provenance_matches_frame_contract() {
        let parsed = parse_coil_csv(SAMPLE_CSV).expect("bundled sample_coils.csv must parse");
        let contract: ContractProvenance =
            serde_json::from_str(FRAME_CONTRACT).expect("frame_contract.json parses");
        let sample = contract.sample_coils;

        assert_eq!(sample.run_id, meta_value(&parsed.meta, "run_id"));
        assert_eq!(
            sample.source_biot_savart,
            meta_value(&parsed.meta, "source_biot_savart")
        );
        assert_eq!(
            sample.source_biot_savart_sha256,
            meta_value(&parsed.meta, "source_biot_savart_sha256")
        );
        assert_eq!(
            sample.source_git_hash,
            meta_value(&parsed.meta, "source_git_hash")
        );
        assert_eq!(
            meta_value(&parsed.meta, "mounting_layout"),
            hbt_clearance_core::BANANA_TIP_MOUNTING_LAYOUT,
            "the checked-in sample and its exporter carry the typed mounting capability"
        );
    }

    #[test]
    fn frame_contract_pins_identity_contact_query_units() {
        let contract: serde_json::Value =
            serde_json::from_str(FRAME_CONTRACT).expect("frame_contract.json parses");

        assert_eq!(contract["sample_coils"]["units"], "m");
        assert_eq!(contract["generated_from_sim_overlay"]["glb"]["units"], "m");
        assert_eq!(
            contract["generated_from_sim_overlay"]["glb"]["node_prefix"],
            "generated_coil_"
        );
        assert_eq!(
            contract["frame_transform"]["display_root_transform"],
            "viewer applies root_transform(): rotate Z-up physical frame to Y-up display at render time"
        );
        assert_eq!(
            contract["frame_transform"]["raw_step_mm_to_viewer_m_4x4_row_major"][0][0],
            0.001
        );
        assert_eq!(
            contract["frame_transform"]["fusion_api_cm_to_viewer_m_4x4_row_major"][0][0],
            0.01
        );

        let generated_node = format!(
            "{}1",
            contract["generated_from_sim_overlay"]["glb"]["node_prefix"]
                .as_str()
                .expect("node prefix is a string")
        );
        assert_eq!(
            Group::from_node_name(&generated_node),
            Some(Group::GeneratedCoil)
        );
    }
}

#[cfg(test)]
mod coil_envelope_tests {
    use super::*;

    fn square_coil(id: &str) -> Coil {
        Coil::new(
            id.to_string(),
            vec![
                [0.9, 0.0, 0.0],
                [0.0, 0.9, 0.0],
                [-0.9, 0.0, 0.0],
                [0.0, -0.9, 0.0],
            ],
        )
    }

    fn radial_span_m(mesh: &hbt_clearance_core::Mesh) -> f64 {
        let radii: Vec<f64> = mesh
            .positions
            .iter()
            .map(|p| (p[0] as f64).hypot(p[1] as f64))
            .collect();
        let lo = radii.iter().cloned().fold(f64::INFINITY, f64::min);
        let hi = radii.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        hi - lo
    }

    /// Two designs declaring DIFFERENT coil sections must each be swept at their
    /// own. Before this, the report took one `Params` — the most recently loaded
    /// visible design's — and swept every coil with it, so loading a second design
    /// silently restated the first design's hardware clearances without touching
    /// its geometry.
    fn designs_with_two_sections() -> (LoadedJsonDesigns, CoilSet) {
        let mut designs = LoadedJsonDesigns::default();
        let thin = Params {
            bracket_w_mm: 46.1772,
            bracket_d_mm: 16.256,
            ..Params::default()
        };
        let wide = Params {
            bracket_w_mm: 52.5564,
            bracket_d_mm: 13.0821,
            ..Params::default()
        };
        let a = designs.add(
            LoadedDesignInfo::none(),
            thin,
            CoilSet::from_coils(vec![square_coil("banana_001")]),
            None,
        );
        let b = designs.add(
            LoadedDesignInfo::none(),
            wide,
            CoilSet::from_coils(vec![square_coil("banana_001")]),
            None,
        );
        let coils = CoilSet::from_coils(vec![
            square_coil(&scene_coil_id(a, "banana_001")),
            square_coil(&scene_coil_id(b, "banana_001")),
        ]);
        (designs, coils)
    }

    #[test]
    fn each_design_is_swept_at_its_own_section() {
        let (designs, coils) = designs_with_two_sections();
        let per_coil = designs.coil_design_params(&coils, &Params::default());
        assert_eq!(per_coil.len(), 2);

        // Same assertion as before the async-task move, one layer earlier: the
        // envelope is a pure function of (coil, params), pinned elsewhere, so
        // the per-design resolution is what this test owns.
        let first = radial_span_m(
            &hbt_clearance_core::coil_assembly_from_params_framed(
                coils.iter().next().unwrap(),
                &per_coil[0],
            )
            .mesh,
        );
        let second = radial_span_m(
            &hbt_clearance_core::coil_assembly_from_params_framed(
                coils.iter().nth(1).unwrap(),
                &per_coil[1],
            )
            .mesh,
        );
        assert!(
            (first - 0.016256).abs() < 1e-6,
            "design 1 must keep its own 16.256 mm depth, got {:.6} m",
            first
        );
        assert!(
            (second - 0.0130821).abs() < 1e-6,
            "design 2 must keep its own 13.0821 mm depth, got {:.6} m",
            second
        );
    }

    #[test]
    fn disagreeing_sections_are_detected() {
        let (designs, _) = designs_with_two_sections();
        assert!(designs.visible_sections_disagree());
    }

    /// The display source must cover coils the visible set has dropped, so a hidden
    /// design's meshes can be kept and merely hidden. `visible_coils` deliberately
    /// omits them, which is why the display asks a different question.
    #[test]
    fn display_coils_covers_hidden_designs_at_their_own_params() {
        let (mut designs, _) = designs_with_two_sections();
        let hidden_id = designs.designs[1].id;
        designs.set_visible(hidden_id, false);
        let visible = designs.visible_coils();
        assert_eq!(visible.len(), 1, "the visible set drops the hidden design");

        let display = designs.display_coils(&visible, &Params::default());

        let ids: Vec<String> = display.iter().map(|d| d.coil.id.clone()).collect();
        assert_eq!(
            ids,
            vec![
                scene_coil_id(designs.designs[0].id, "banana_001"),
                scene_coil_id(hidden_id, "banana_001"),
            ],
            "both designs' coils are built; only the shown one is in the visible set"
        );
        assert!(
            (display[1].params.bracket_d_mm - 13.0821).abs() < 1e-9,
            "the hidden design's coil keeps its own section, not the fallback"
        );
    }

    /// A dragged coil lives only in `Coils` — `LoadedJsonDesigns` still holds the
    /// pristine centerline. The display must sweep what is actually in the scene, so
    /// the shown half of the display source comes from `Coils`, not from the designs.
    #[test]
    fn display_coils_take_shown_geometry_from_the_live_coil_set() {
        let (designs, _) = designs_with_two_sections();
        let mut live: Vec<Coil> = designs.visible_coils().iter().cloned().collect();
        live[0].points[0][2] += 0.05;
        let live = CoilSet::from_coils(live);

        let display = designs.display_coils(&live, &Params::default());

        assert_eq!(display.len(), 2, "both designs are visible here");
        assert!(
            (display[0].coil.points[0][2] - 0.05).abs() < 1e-12,
            "the perturbed centerline must reach the display, not the design's pristine copy"
        );
    }

    #[test]
    fn coil_source_shown_follows_the_owning_designs_flag() {
        let (mut designs, _) = designs_with_two_sections();
        let hidden_id = designs.designs[1].id;
        let hidden_coil = scene_coil_id(hidden_id, "banana_001");
        let shown_coil = scene_coil_id(designs.designs[0].id, "banana_001");

        assert!(designs.coil_source_shown(&hidden_coil));
        designs.set_visible(hidden_id, false);
        assert!(!designs.coil_source_shown(&hidden_coil));
        assert!(designs.coil_source_shown(&shown_coil));
        // A CSV coil carries no design prefix, so no design list has a say over it.
        assert!(designs.coil_source_shown("banana_001"));
    }

    /// A scene coil left over from a design that is no longer loaded must not be
    /// shown. `apply_remove_requests` drops the design a frame (or more) before the
    /// coils plugin despawns its entities, and the old `is_none_or` reading answered
    /// "shown" for that window — so a design removed while hidden came BACK on screen
    /// as an orphan with no list row left to hide it again.
    #[test]
    fn a_coil_of_a_design_that_is_no_longer_loaded_is_not_shown() {
        let (mut designs, _) = designs_with_two_sections();
        let removed_id = designs.designs[1].id;
        let orphan = scene_coil_id(removed_id, "banana_001");
        assert!(designs.coil_source_shown(&orphan));

        assert!(designs.remove(removed_id).is_some());

        assert!(
            !designs.coil_source_shown(&orphan),
            "a coil whose design was removed must not be drawn"
        );
        assert!(
            !designs.coil_source_shown("json99:banana_001"),
            "an id naming a design that was never loaded is equally nobody's to show"
        );
    }

    #[test]
    fn flux_opacity_is_clamped_away_from_invisible_and_opaque() {
        assert!((clamped_flux_opacity(0.0) - 0.02).abs() < 1e-12);
        assert!((clamped_flux_opacity(1.0) - 0.95).abs() < 1e-12);
        assert!((clamped_flux_opacity(0.4) - 0.4).abs() < 1e-12);
    }

    /// The setter must not restate the bounds: it stores exactly what
    /// [`clamped_flux_opacity`] yields, so the slider can compare against that
    /// function instead of re-deriving them.
    #[test]
    fn set_flux_surface_opacity_stores_the_clamped_value() {
        let mut designs = LoadedJsonDesigns::default();
        let id = designs.add(
            LoadedDesignInfo::none(),
            Params::default(),
            CoilSet::default(),
            None,
        );
        designs.designs[0].flux_surfaces = vec![FluxSurfaceDisplay {
            id: "surface_0".to_string(),
            volume_label: None,
            visible: true,
            opacity: 0.34,
        }];

        for requested in [0.0f32, 1.0, 0.4] {
            assert!(designs.set_flux_surface_opacity(id, 0, requested));
            let stored = designs
                .flux_surface_control(id, 0)
                .expect("surface control");
            assert_eq!(
                stored.opacity,
                clamped_flux_opacity(f64::from(requested)) as f32,
                "stored opacity for {requested} must be exactly what clamped_flux_opacity yields"
            );
        }
    }

    /// A coil whose id carries no design prefix (bundled boot scene, CSV loads)
    /// still resolves, through the caller-supplied fallback.
    #[test]
    fn a_prefixless_coil_falls_back_to_the_supplied_params() {
        let designs = LoadedJsonDesigns::default();
        let coils = CoilSet::from_coils(vec![square_coil("banana_001")]);
        let fallback = Params {
            bracket_d_mm: 13.0821,
            ..Params::default()
        };
        let per_coil = designs.coil_design_params(&coils, &fallback);
        assert_eq!(per_coil.len(), 1);
        assert!((per_coil[0].bracket_d_mm - 13.0821).abs() < 1e-9);
    }
}
