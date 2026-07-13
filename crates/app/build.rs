//! Refreshes this crate's committed `assets/hbt_assembly.glb` (where Bevy's
//! AssetServer looks) from `CAD/banana_coils/hbt_assembly.glb`, the parent
//! monorepo's canonical copy of the machine mesh, whenever that external source
//! is present and newer. `assets/hbt_assembly.glb` is committed so every clone
//! of this repo — including ones without the parent CAD tree checked out —
//! already has a working copy; this staging step only matters to whoever has
//! that tree and just edited the mesh.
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

    // The parent monorepo's copy of the mesh is only present on checkouts that
    // include the wider CAD tree. When it is absent, skip the refresh instead of
    // failing the build — the committed `assets/hbt_assembly.glb` is left in
    // place and used as-is (see the module doc comment).
    let Ok(source) = source.canonicalize() else {
        println!(
            "cargo:warning=machine GLB source {} not found; building without the \
             machine mesh (banana coils still render)",
            source.display()
        );
        return;
    };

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
