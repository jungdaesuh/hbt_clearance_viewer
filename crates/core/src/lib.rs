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

pub mod clearance;
pub mod coils;
pub mod csv;
pub mod params;

pub use clearance::{compute, ClearanceReport, PerCoil, Status};
pub use coils::{Coil, CoilSet, Point};
pub use csv::{parse_coil_csv, CsvParseError, ParsedCsv};
pub use params::Params;
