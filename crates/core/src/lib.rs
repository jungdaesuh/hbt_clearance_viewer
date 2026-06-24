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
mod simson_graph;
mod source_hash;
pub mod surface_fourier;
mod tri_geom;

pub use boozer_decode::{decode_boozer_surface_json, BoozerDecodeError};
pub use clearance::{compute, ClearanceReport, PerCoil, Status};
pub use coils::{Coil, CoilSet, Point};
pub use csv::{parse_coil_csv, CsvParseError, ParsedCsv};
pub use geom::{
    frames, tube, u_channel, u_channel_from_params, u_channel_inboard_relief,
    u_channel_inboard_relief_from_params, winding_pack, winding_pack_from_params,
    wrapped_grid_mesh, Frame, Mesh,
};
pub use hardware_targets::HardwareGroup;
pub use interference::{
    cad_surface_deviation, hardware_contacts, hardware_violations,
    hardware_violations_with_coil_meshes, hardware_violations_with_threshold, interference,
    trimesh_from_mesh, CadCoilDeviation, CadDeviationError, CadDeviationReport, Contact,
    ContactRegion, DeviationWitness, HardwareContact, HardwareSeverity, HardwareTarget,
    HardwareTargetContact, HardwareViolation, InterferenceReport, MachineReport, MachineShapes,
    MachineShapesError, MeshToTriMeshError, PairContact, StructureContact, Witness,
    HARDWARE_NEAR_MISS_MM,
};
pub use params::Params;
pub use render_artifact::{
    parse_boozer_render_artifact, BoozerRenderArtifact, BoozerRenderSource, FluxSurfaceMesh,
    RenderArtifactError, RenderValidationMetrics, RenderedCoil, RenderedMesh, WindingSurface,
    ARTIFACT_TYPE, COORDINATE_FRAME, SCHEMA_VERSION,
};
pub use surface_fourier::{
    decode_flux_surface_json, decode_flux_surface_render_artifact,
    decode_flux_surface_set_render_artifact, FluxSurface, FluxSurfaceInput,
    SurfaceXYZTensorFourier,
};
