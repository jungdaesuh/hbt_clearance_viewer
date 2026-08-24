//! Fixtures shared by more than one module's tests.
//!
//! Only what genuinely has two callers lives here — a fixture used by one module
//! belongs in that module's own `tests`.

use hbt_clearance_core::geom;

/// A single edge-connected solid spanning the midplane through a shared z=0
/// vertex ring — the topology of one source shell node's welded upper+lower
/// pair. An open square band (no caps), so no triangle straddles z=0 and the
/// midplane split is exact.
pub(crate) fn cube_mesh(center: [f32; 3], half: f32) -> geom::Mesh {
    let [cx, cy, cz] = center;
    let positions = vec![
        [cx - half, cy - half, cz - half],
        [cx + half, cy - half, cz - half],
        [cx + half, cy + half, cz - half],
        [cx - half, cy + half, cz - half],
        [cx - half, cy - half, cz + half],
        [cx + half, cy - half, cz + half],
        [cx + half, cy + half, cz + half],
        [cx - half, cy + half, cz + half],
    ];
    let indices = vec![
        0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 1, 2, 6, 1, 6, 5, 2, 3, 7, 2, 7, 6,
        3, 0, 4, 3, 4, 7,
    ];
    geom::Mesh { positions, indices }
}
