//! HBT-EP banana-coil clearance viewer — binary entry point.
//!
//! Thin wrapper: the full `App` wiring lives in the library crate's
//! [`hbt_clearance_app::build_app`] (SSOT), so the binary, tests, and any headless
//! harness all share one assembly. Adding a feature plugin never touches this file.

fn main() {
    // Desktop: platform prep + drag-drop backend notice (macOS/Windows no-op
    // besides status; Linux may apply HBT_FORCE_X11). Must run before winit's
    // event loop is built — see `platform`.
    #[cfg(not(target_arch = "wasm32"))]
    hbt_clearance_app::platform::prepare_native_platform();
    hbt_clearance_app::build_app().run();
}
