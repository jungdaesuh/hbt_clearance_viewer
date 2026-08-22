//! HBT-EP banana-coil clearance core.
//!
//! Data model, CSV ingest, and the analytic clearance engine for the coil
//! clearance viewer — no rendering and no Bevy dependency, so it stays pure,
//! deterministic, and fast to test. The arithmetic is a faithful port of the
//! original `hbt_coil_clearance_viewer.html` (whose math was "verified in
//! Node"); `tests/parity.rs` pins it against that reference's own output.
//!
//! Units follow the viewer: centerline points and `*_R0`/`*_a` radii in metres,
//! all clearances and bracket/cable sizes in millimetres.

pub mod boozer_decode;
pub mod clearance;
pub mod coils;
pub mod csv;
pub mod geom;
pub mod hardware_targets;
pub mod interference;
pub mod params;
pub mod render_artifact;
pub mod shell_layout;
mod simson_graph;
mod source_hash;
pub mod step_shape;
pub mod surface_fourier;
mod tri_geom;
pub mod umbilic;

pub use boozer_decode::{decode_boozer_surface_json, BoozerDecodeError};
pub use clearance::{compute, compute_grouped, ClearanceReport, PerCoil, Status};
pub use coils::{Coil, CoilFamily, CoilPairFamily, CoilSet, Point};
pub use csv::{parse_coil_csv, CsvParseError, ParsedCsv};
pub use geom::{
    coil_assembly_from_params_framed, coil_assembly_mesh_with_verdict, coil_frames, frames,
    sweep_rings, tube, u_channel, u_channel_from_params, u_channel_from_params_framed,
    u_channel_inboard_relief, u_channel_inboard_relief_from_params,
    u_channel_inboard_relief_from_params_framed, u_channel_with_frames,
    u_channel_with_frames_offset, winding_pack, winding_pack_from_params,
    winding_pack_from_params_framed, winding_pack_with_frames, winding_pack_with_frames_offset,
    wrapped_grid_mesh, CoilAssembly, Frame, Mesh, SectionExtents, UmbilicSection, WireLayout,
};
pub use hardware_targets::HardwareGroup;
pub use interference::{
    cad_surface_deviation, coil_pair_contacts, coil_pair_contacts_grouped,
    coil_pair_contacts_with_degraded, hardware_clearances, hardware_clearances_with_coil_meshes,
    hardware_clearances_with_degraded, hardware_contacts, hardware_violations,
    hardware_violations_with_coil_meshes, hardware_violations_with_degraded,
    hardware_violations_with_threshold, interference, oriented_coil_trimesh, trimesh_from_mesh,
    AuditCoil, CadCoilDeviation, CadDeviationError, CadDeviationReport, CoilAuditKey,
    CoilPairSeverity, Contact, ContactRegion, DegradedCoils, DeviationWitness, HardwareContact,
    HardwareSeverity, HardwareTarget, HardwareTargetContact, HardwareViolation, InterferenceReport,
    MachineReport, MachineShapes, MachineShapesError, MeshToTriMeshError, PairContact,
    SignedClearance, StructureContact, Witness, COIL_COIL_NEAR_MISS_MM, HARDWARE_NEAR_MISS_MM,
};
pub use params::{
    Params, SectionShape, DEFAULT_CC_SURFACE_LIMIT_MM, STEP_52MM_DEPTH_MM, STEP_52MM_WIDTH_MM,
};
/// Re-exported so [`AuditCoil`] callers can name the cached trimesh type
/// without pinning their own parry3d version.
pub use parry3d::shape::TriMesh;
pub use render_artifact::{
    parse_boozer_render_artifact, step_52mm_hardware_contract, BoozerRenderArtifact,
    BoozerRenderSource, CoilForce, FluxSurfaceMesh, RenderArtifactError, RenderHardwareContract,
    RenderValidationMetrics, RenderedCoil, RenderedMesh, WindingSurface, ARTIFACT_TYPE,
    BANANA_TIP_MOUNTING_COIL_COUNT, BANANA_TIP_MOUNTING_LAYOUT,
    BANANA_TIP_MOUNTING_LAYOUT_META_KEY, COORDINATE_FRAME, SCHEMA_VERSION,
};
pub use shell_layout::{
    shell_outboard_segments, split_at_midplane, split_shell_solids, translated_fused_mesh,
    ShellSegment,
};
pub use step_shape::{
    accessory_meshes, arc_fractions, basis_displacement_mm, interpenetrating_accessories,
    parting_rings, sweep_measured, Accessory, PartingLine, ShapeProfile, Station, MEASURED,
};
pub use surface_fourier::{
    decode_flux_surface_json, decode_flux_surface_render_artifact,
    decode_flux_surface_set_render_artifact, FluxSurface, FluxSurfaceInput,
    SurfaceXYZTensorFourier,
};
pub use umbilic::{decode_umbilic_coil_txt, UmbilicDecodeError};
