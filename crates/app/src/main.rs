//! HBT-EP banana-coil clearance viewer — binary entry point.
//!
//! Thin wrapper: the full `App` wiring lives in the library crate's
//! [`hbt_clearance_app::build_app`] (SSOT), so the binary, tests, and any headless
//! harness all share one assembly. Adding a feature plugin never touches this file.

fn main() {
    hbt_clearance_app::build_app().run();
}
