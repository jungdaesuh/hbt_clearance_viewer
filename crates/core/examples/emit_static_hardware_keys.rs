//! Regenerate the checked-in static-hardware key manifest from the SSOT enum.
//!
//! `HardwareGroup::STATIC_HARDWARE` (in `crates/core/src/hardware_targets.rs`) is
//! the single source of truth for which machine parts loaded coils must clear.
//! Cross-repo keep-out coverage tests need that list machine-readable, so this
//! example projects it to `tools/static_hardware_keys.json`. The companion
//! `checked_in_manifest_is_in_sync_with_enum` test fails closed if the file and
//! the enum ever drift, so a new hardware class cannot be added without
//! refreshing the keep-out coverage.
//!
//! Usage:
//!   cargo run -p hbt-clearance-core --example emit_static_hardware_keys

use hbt_clearance_core::hardware_targets::{
    static_hardware_keys_manifest_json, STATIC_HARDWARE_KEYS_MANIFEST_PATH,
};

fn main() {
    // CARGO_MANIFEST_DIR is `<repo>/crates/core`; the manifest path is repo-relative.
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate lives two levels under the repo root");
    let path = repo_root.join(STATIC_HARDWARE_KEYS_MANIFEST_PATH);

    let json = static_hardware_keys_manifest_json();
    std::fs::write(&path, &json)
        .unwrap_or_else(|err| panic!("write {}: {err}", path.display()));

    println!("wrote {}", path.display());
    print!("{json}");
}
