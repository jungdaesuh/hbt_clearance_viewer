//! Stages the machine GLB into this crate's `assets/` (where Bevy's AssetServer
//! looks) from its single source of truth, the committed
//! `CAD/banana_coils/hbt_assembly.glb`. The bundled copy is a build artifact
//! (git-ignored), so the 9 MB mesh is never duplicated in version control.
//!
//! Copies only when the destination is missing or older than the source, so it
//! costs nothing on incremental builds.

use std::path::PathBuf;
use std::time::SystemTime;

fn main() {
    let crate_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    // crates/app -> crates -> hbt_clearance_viewer -> banana_coils/hbt_assembly.glb
    let source = crate_dir.join("../../../hbt_assembly.glb");
    let dest = crate_dir.join("assets/hbt_assembly.glb");

    println!("cargo:rerun-if-changed={}", source.display());

    let source = source
        .canonicalize()
        .unwrap_or_else(|e| panic!("machine GLB source {}: {e}", source.display()));

    let needs_copy = match (modified(&dest), modified(&source)) {
        (Some(d), Some(s)) => s > d,
        _ => true,
    };
    if needs_copy {
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::copy(&source, &dest)
            .unwrap_or_else(|e| panic!("staging GLB into {}: {e}", dest.display()));
    }
}

fn modified(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}
