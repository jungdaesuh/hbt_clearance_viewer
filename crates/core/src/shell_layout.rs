//! Conducting-shell outboard-layout geometry.
//!
//! The assembly GLB welds each toroidal position's upper and lower conducting
//! shell into one edge-connected solid. This module splits that node into the
//! individual physical shells and derives, for each, the translation of an
//! outboard move of a caller-chosen travel along the shell's nominal 45°
//! movement path — equal radial and vertical legs (`travel/√2` each), the
//! radial leg along the shell's cylindrical-radial (outboard) direction and
//! the vertical leg away from the midplane (upper shells up, lower shells
//! down). This reproduces the nominal shell-movement convention
//! (`shell_movement_vectors_Nominal.txt`: every shell's vector has
//! |n_z| = 1/√2 exactly).
//!
//! The direction comes from each shell's own centroid, not the tabulated
//! vectors. In the CAD frame that radial sits within a few degrees of the
//! nominal table (a fixed toroidal frame offset) and is exactly 45° by
//! construction. The measured as-built (ROMER) vectors deviate from 45° by up
//! to ~2°; applying them here would first require calibrating the CAD↔table
//! toroidal clocking, so they are deliberately out of scope — at 13 mm of
//! travel the omission is bounded by ~0.5 mm of position error.

use std::collections::{HashMap, VecDeque};

use glam::{Vec2, Vec3};

use crate::geom::Mesh;

/// One physical conducting shell (a single upper or lower shell) in the
/// nominal (fully inserted) CAD layout, paired with the translation of its
/// outboard move.
#[derive(Debug, Clone, PartialEq)]
pub struct ShellSegment {
    /// The nominal solid mesh in the machine's physical Z-up metre frame.
    pub mesh: Mesh,
    /// Translation for the requested outboard move along this shell's 45°
    /// path: `travel/√2` radial and `travel/√2` vertical (upper shells up,
    /// lower shells down), in metres.
    pub outboard_translation: [f32; 3],
}

/// Split the welded shell node into the individual physical shells and derive
/// each one's 45° outboard translation for a total travel of `travel_m`
/// metres measured along the movement path.
pub fn shell_outboard_segments(mesh: Mesh, travel_m: f32) -> Vec<ShellSegment> {
    // 45° travel splits the total evenly: each leg is the total over √2.
    let leg_m = travel_m / 2.0_f32.sqrt();
    split_shell_solids(mesh)
        .into_iter()
        .flat_map(|solid| split_at_midplane(&solid))
        .map(|mesh| {
            let centroid = mesh_centroid(&mesh);
            let radial = Vec2::new(centroid[0], centroid[1]).normalize();
            let vertical = if centroid[2] >= 0.0 { leg_m } else { -leg_m };
            ShellSegment {
                mesh,
                outboard_translation: [radial.x * leg_m, radial.y * leg_m, vertical],
            }
        })
        .collect()
}

/// Fuse the segments back into one mesh with `factor` of each segment's
/// outboard translation applied: `0.0` reproduces the nominal layout bit-for-
/// bit, `1.0` is the full outboard move.
pub fn translated_fused_mesh(segments: &[ShellSegment], factor: f32) -> Mesh {
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    for segment in segments {
        let base = positions.len() as u32;
        let translation = Vec3::from_array(segment.outboard_translation) * factor;
        positions.extend(
            segment
                .mesh
                .positions
                .iter()
                .map(|point| (Vec3::from_array(*point) + translation).to_array()),
        );
        indices.extend(segment.mesh.indices.iter().map(|index| base + index));
    }
    Mesh { positions, indices }
}

/// Split one welded shell solid into its upper (z ≥ 0) and lower (z < 0)
/// halves at the outboard-midplane seam. Each source shell node fuses a
/// toroidal position's upper and lower shell along a shared z=0 vertex ring,
/// and no triangle crosses that ring, so classifying each triangle by the
/// sign of its centroid z recovers the two physical shells exactly. Returns a
/// single mesh when the solid lies wholly on one side of the midplane (an
/// already-separated shell).
pub fn split_at_midplane(solid: &Mesh) -> Vec<Mesh> {
    let mut upper = Vec::new();
    let mut lower = Vec::new();
    for triangle in 0..solid.indices.len() / 3 {
        let centroid_z = solid.indices[triangle * 3..triangle * 3 + 3]
            .iter()
            .map(|&index| solid.positions[index as usize][2])
            .sum::<f32>()
            / 3.0;
        if centroid_z >= 0.0 {
            upper.push(triangle);
        } else {
            lower.push(triangle);
        }
    }
    [upper, lower]
        .into_iter()
        .filter(|triangles| !triangles.is_empty())
        .map(|triangles| mesh_from_triangles(solid, &triangles))
        .collect()
}

/// Return one mesh per edge-connected solid. The GLB harvest welds coincident
/// vertices to recover manifold topology; adjacent but separate STEP solids
/// can therefore share a point. Grouping by shared edges (rather than
/// vertices) keeps those solids distinct while preserving each solid's
/// collision topology.
pub fn split_shell_solids(mesh: Mesh) -> Vec<Mesh> {
    let triangle_count = mesh.indices.len() / 3;
    let mut triangles_for_edge: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
    for triangle in 0..triangle_count {
        let indices = &mesh.indices[triangle * 3..triangle * 3 + 3];
        for edge in [
            canonical_edge(indices[0], indices[1]),
            canonical_edge(indices[1], indices[2]),
            canonical_edge(indices[2], indices[0]),
        ] {
            triangles_for_edge.entry(edge).or_default().push(triangle);
        }
    }

    let mut visited = vec![false; triangle_count];
    let mut segments = Vec::new();
    for start in 0..triangle_count {
        if visited[start] {
            continue;
        }
        let mut queue = VecDeque::from([start]);
        let mut component = Vec::new();
        visited[start] = true;
        while let Some(triangle) = queue.pop_front() {
            component.push(triangle);
            let indices = &mesh.indices[triangle * 3..triangle * 3 + 3];
            for edge in [
                canonical_edge(indices[0], indices[1]),
                canonical_edge(indices[1], indices[2]),
                canonical_edge(indices[2], indices[0]),
            ] {
                for &neighbor in &triangles_for_edge[&edge] {
                    if !visited[neighbor] {
                        visited[neighbor] = true;
                        queue.push_back(neighbor);
                    }
                }
            }
        }
        segments.push(mesh_from_triangles(&mesh, &component));
    }
    segments
}

fn canonical_edge(a: u32, b: u32) -> (u32, u32) {
    (a.min(b), a.max(b))
}

fn mesh_centroid(mesh: &Mesh) -> [f32; 3] {
    let sum = mesh
        .positions
        .iter()
        .fold(Vec3::ZERO, |sum, point| sum + Vec3::from_array(*point));
    (sum / mesh.positions.len() as f32).to_array()
}

fn mesh_from_triangles(mesh: &Mesh, triangles: &[usize]) -> Mesh {
    let mut positions = Vec::new();
    let mut indices = Vec::with_capacity(triangles.len() * 3);
    let mut new_index_for_old = HashMap::new();
    for &triangle in triangles {
        for &old_index in &mesh.indices[triangle * 3..triangle * 3 + 3] {
            let new_index = *new_index_for_old.entry(old_index).or_insert_with(|| {
                let index = positions.len() as u32;
                positions.push(mesh.positions[old_index as usize]);
                index
            });
            indices.push(new_index);
        }
    }
    Mesh { positions, indices }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube_mesh(center: [f32; 3], half: f32) -> Mesh {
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
            0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 1, 2, 6, 1, 6, 5, 2, 3, 7, 2, 7,
            6, 3, 0, 4, 3, 4, 7,
        ];
        Mesh { positions, indices }
    }

    /// A welded upper+lower pair sharing a z=0 vertex ring, matching a source
    /// shell node's topology.
    fn midplane_band(center: [f32; 2], half: f32, height: f32) -> Mesh {
        let [cx, cy] = center;
        let corners = [
            [cx - half, cy - half],
            [cx + half, cy - half],
            [cx + half, cy + half],
            [cx - half, cy + half],
        ];
        let mut positions = Vec::new();
        for &z in &[-height, 0.0, height] {
            for &[x, y] in &corners {
                positions.push([x, y, z]);
            }
        }
        let mut indices = Vec::new();
        for level in 0..2u32 {
            for corner in 0..4u32 {
                let next = (corner + 1) % 4;
                let a = level * 4 + corner;
                let b = level * 4 + next;
                indices.extend([a, b, b + 4, a, b + 4, a + 4]);
            }
        }
        Mesh { positions, indices }
    }

    /// The exact 45° decomposition must hold at every travel, not just the
    /// viewer's 5 mm scenario — the audit CLI passes arbitrary travels.
    #[test]
    fn outboard_move_is_exact_at_any_travel() {
        for travel_m in [0.005_f32, 0.0093, 0.0132] {
            let upper = cube_mesh([1.0, 0.0, 0.2], 0.05);
            let lower = cube_mesh([0.0, -1.0, -0.2], 0.05);
            let mut positions = upper.positions.clone();
            let mut indices = upper.indices.clone();
            let lower_base = positions.len() as u32;
            positions.extend(lower.positions);
            indices.extend(lower.indices.iter().map(|index| lower_base + index));

            let segments = shell_outboard_segments(Mesh { positions, indices }, travel_m);
            assert_eq!(segments.len(), 2, "disconnected shell solids stay separate");

            let leg_m = travel_m / 2.0_f32.sqrt();
            for segment in &segments {
                let delta = Vec3::from_array(segment.outboard_translation);
                assert!((delta.length() - travel_m).abs() < 1.0e-6);
                assert!((delta.truncate().length() - leg_m).abs() < 1.0e-6);
                assert!((delta.z.abs() - leg_m).abs() < 1.0e-6);
            }
            assert_eq!(
                segments
                    .iter()
                    .filter(|s| s.outboard_translation[2] > 0.0)
                    .count(),
                1,
                "upper shell moves vertically upward"
            );
        }
    }

    #[test]
    fn joined_shell_solid_splits_into_opposite_moving_halves() {
        let solid = midplane_band([1.0, 0.0], 0.05, 0.1);
        let segments = shell_outboard_segments(solid, 0.005);
        assert_eq!(
            segments.len(),
            2,
            "a midplane-spanning solid separates into its upper and lower shells"
        );

        let leg_m = 0.005 / 2.0_f32.sqrt();
        let mut vertical_signs = Vec::new();
        for segment in &segments {
            let delta = Vec3::from_array(segment.outboard_translation);
            assert!((delta.length() - 0.005).abs() < 1.0e-6, "5 mm total travel");
            // The band is centred on +x, so the outboard leg must point along
            // +x — a ground-truth axis, not recomputed from production's
            // centroid formula.
            assert!(
                (delta.truncate().normalize() - Vec2::X).length() < 1.0e-6,
                "horizontal move is radially outboard (+x)"
            );
            assert!((delta.truncate().length() - leg_m).abs() < 1.0e-6);
            vertical_signs.push(delta.z.signum());
        }
        vertical_signs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(
            vertical_signs,
            vec![-1.0, 1.0],
            "upper shell moves up and lower shell moves down"
        );
    }

    /// `factor = 0` must reproduce the nominal layout bit-for-bit and
    /// `factor = 1` must displace every vertex by exactly the segment's
    /// translation — the audit compares nominal vs shifted statics, so any
    /// drift here would masquerade as a physical clearance change.
    #[test]
    fn fused_mesh_applies_the_factor_exactly() {
        let solid = midplane_band([1.0, 0.0], 0.05, 0.1);
        let segments = shell_outboard_segments(solid, 0.0093);

        let nominal = translated_fused_mesh(&segments, 0.0);
        let moved = translated_fused_mesh(&segments, 1.0);
        assert_eq!(nominal.indices, moved.indices);

        let mut offset = 0usize;
        for segment in &segments {
            let delta = Vec3::from_array(segment.outboard_translation);
            for (i, point) in segment.mesh.positions.iter().enumerate() {
                let n = Vec3::from_array(nominal.positions[offset + i]);
                let m = Vec3::from_array(moved.positions[offset + i]);
                assert_eq!(n, Vec3::from_array(*point), "factor 0 is bit-exact nominal");
                assert!((m - n - delta).length() < 1.0e-7);
            }
            offset += segment.mesh.positions.len();
        }
    }
}
