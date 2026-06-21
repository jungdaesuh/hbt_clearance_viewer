# /// script
# requires-python = ">=3.10"
# dependencies = ["trimesh>=4", "numpy", "rtree", "networkx", "scipy", "libigl"]
# ///
"""Export CAD-derived hardware SDF grids for banana-coil optimization.

The existing ``export_hardware_keepout.py`` point-cloud contract is left intact.
This tool emits a manifest/data pair for the opt-in SDF backend in
simsopt-surrogate; single-spacing mode writes ``hardware_sdf.json`` plus
``hardware_sdf.npz``, while sweep mode writes one suffixed pair per spacing.
The SDF is optimizer proxy evidence only: ``hardware_contact_report`` remains
the direct CAD oracle.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import math
import os
import re
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Mapping, Sequence

import numpy as np

REPO = Path(__file__).resolve().parent.parent
GLB = REPO.parent.parent.parent / "CAD" / "banana_coils" / "hbt_assembly.glb"
STATIC_HARDWARE_KEYS_PATH = Path(__file__).resolve().parent / "static_hardware_keys.json"
SEED = 0
SIGN_METHOD = "watertight_pseudonormal_libigl"
TRIMESH_FALLBACK_SIGN_METHOD = "watertight_contains_trimesh_nearest"
COMPONENT_UNION_SIGN_METHOD = "component_union_watertight_pseudonormal_libigl"
REPAIR_METHOD = "split_fill_redundant_singletons_v1"
COMPONENT_UNION_METHOD = "split_component_union_watertight_v1"
PER_GROUP_DENSE_BBOX_STORAGE_KIND = "per_group_dense_bbox_grid"
SPARSE_NARROW_BAND_SHELL_STORAGE_KIND = "sparse_narrow_band_shell"
SPARSE_NARROW_BAND_SHELL_LAYOUT = "per_group_sparse_narrow_band_shell_v1"
REPAIR_REDUNDANT_FRAGMENT_TOLERANCE_M = 1.0e-8
ERROR_BUDGET_COMPONENT_KEYS = (
    "e_sweep_sample_m",
    "e_grid_m",
    "e_sign_m",
    "e_mesh_m",
    "e_oracle_mapping_m",
)
SDF_SIGN_CONVENTION = {
    "distance_field": "signed_distance_m",
    "negative": "inside_static_hardware",
    "positive": "outside_static_hardware",
    "zero_level": "hardware_surface",
}
SDF_MARGIN_CONVENTION = {
    "effective_margin_m": "safety_margin_m + error_budget_m.e_total_m",
    "unsafe_when": "sdf_min_m <= effective_margin_m",
    "narrow_band_m": "must_cover_effective_margin_m",
}

SDF_GROUPS: dict[str, tuple[str, ...]] = {
    "shells": ("shells",),
    "sensors": ("sensors_PA", "sensors_TA"),
    "solenoid": ("mounts_HFS_sol", "mounts_LFS_sol"),
    "remc": ("remc_end_flange", "remc_mid_chamber", "remc_shaft_collars"),
    "limiter": ("limiter_sections",),
    "quartz-spools-generic": ("quartz_spools_generic",),
    "quartz-spools-thick": ("quartz_spools_thick",),
}
REPRESENTED_SDF_ROLE = "represented_sdf"
EXTRA_REPRESENTED_SDF_ROLE = "extra_represented_sdf"
COVERED_BY_OTHER_IN_LOOP_ROLE = "covered_by_other_in_loop"
DOCUMENTED_GATE_ONLY_ROLE = "documented_gate_only"
SIGNED_FIELD_KIND = "signed"
SIGN_AMBIGUOUS_FIELD_KIND = "sign_ambiguous_diagnostic_only"

COVERED_BY_OTHER_IN_LOOP = {
    "vessel": {
        "reason": "represented by the analytic Type KK vessel-envelope term",
        "covered_by": "CurveVesselEnvelopeKeepout plus hardware_contact_report oracle",
    },
}

DOCUMENTED_GATE_ONLY = {
    "frame": {
        "reason": "frame pieces are not represented in the first SDF milestone",
        "covered_by": "10-class swept-solid hardware_contact_report oracle",
    },
    "sample": {
        "reason": "sample parts are not represented in the first SDF milestone",
        "covered_by": "10-class swept-solid hardware_contact_report oracle",
    },
}


@dataclass(frozen=True)
class ComponentUnionNearest:
    components: tuple[object, ...]

    def on_surface(self, points: np.ndarray) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
        query = np.ascontiguousarray(points, dtype=np.float64)
        best_points = np.empty(query.shape, dtype=np.float64)
        best_distances = np.full(query.shape[0], np.inf, dtype=np.float64)
        best_components = np.full(query.shape[0], -1, dtype=np.int64)
        for component_index, component in enumerate(self.components):
            lower_bound = _aabb_distance(query, np.asarray(component.bounds, dtype=np.float64))
            candidate = lower_bound <= best_distances
            if not np.any(candidate):
                continue
            nearest_points, distances, _ = component.nearest.on_surface(query[candidate])
            nearest_points = np.asarray(nearest_points, dtype=np.float64)
            distances = np.asarray(distances, dtype=np.float64)
            if nearest_points.shape != query[candidate].shape or distances.shape != best_distances[candidate].shape:
                raise ValueError("component-union nearest query returned an unexpected shape")
            if not np.isfinite(nearest_points).all() or not np.isfinite(distances).all():
                raise ValueError("component-union nearest query returned non-finite values")
            candidate_indices = np.flatnonzero(candidate)
            closer = distances < best_distances[candidate_indices]
            closer_indices = candidate_indices[closer]
            best_points[closer_indices] = nearest_points[closer]
            best_distances[closer_indices] = distances[closer]
            best_components[closer_indices] = component_index
        if np.any(best_components < 0):
            raise ValueError("component-union nearest query has no components")
        return best_points, best_distances, best_components


@dataclass(frozen=True)
class ComponentUnionMesh:
    """Signed union over independently watertight component meshes."""

    components: tuple[object, ...]

    @property
    def is_watertight(self) -> bool:
        return True

    @property
    def is_winding_consistent(self) -> bool:
        return True

    @property
    def sign_method(self) -> str:
        return COMPONENT_UNION_SIGN_METHOD

    @property
    def nearest(self) -> ComponentUnionNearest:
        return ComponentUnionNearest(self.components)

    @property
    def bounds(self) -> np.ndarray:
        bounds = np.asarray(
            [np.asarray(component.bounds, dtype=np.float64) for component in self.components],
            dtype=np.float64,
        )
        return np.vstack((bounds[:, 0, :].min(axis=0), bounds[:, 1, :].max(axis=0)))

    @property
    def faces(self) -> np.ndarray:
        triangle_count = sum(len(component.faces) for component in self.components)
        return np.empty((triangle_count, 3), dtype=np.int64)

    @property
    def vertices(self) -> np.ndarray:
        vertex_count = sum(len(component.vertices) for component in self.components)
        return np.empty((vertex_count, 3), dtype=np.float64)

    @property
    def edges_unique_length(self) -> np.ndarray:
        edge_lengths = [
            np.asarray(getattr(component, "edges_unique_length", ()), dtype=np.float64)
            for component in self.components
        ]
        if not edge_lengths:
            return np.empty((0,), dtype=np.float64)
        return np.concatenate(edge_lengths)

    @property
    def component_count(self) -> int:
        return len(self.components)

    @property
    def component_mesh_qualities(self) -> tuple[dict[str, object], ...]:
        return tuple(mesh_quality(component) for component in self.components)

    def contains(self, points: np.ndarray) -> np.ndarray:
        query = np.ascontiguousarray(points, dtype=np.float64)
        inside = np.zeros(query.shape[0], dtype=bool)
        for component in self.components:
            bounds = np.asarray(component.bounds, dtype=np.float64)
            candidate = (
                (~inside)
                & np.all(query >= bounds[0], axis=1)
                & np.all(query <= bounds[1], axis=1)
            )
            if not np.any(candidate):
                continue
            component_inside = np.asarray(component.contains(query[candidate]), dtype=bool)
            if component_inside.shape != inside[candidate].shape:
                raise ValueError("component-union contains query returned an unexpected shape")
            candidate_indices = np.flatnonzero(candidate)
            inside[candidate_indices] = component_inside
        return inside


@dataclass(frozen=True)
class SparseSignedDistanceShell:
    indices: np.ndarray
    values: np.ndarray
    origin: np.ndarray
    shape: tuple[int, int, int]
    dense_cell_count: int
    candidate_cell_count: int


def _aabb_distance(points: np.ndarray, bounds: np.ndarray) -> np.ndarray:
    below = np.maximum(bounds[0] - points, 0.0)
    above = np.maximum(points - bounds[1], 0.0)
    return np.linalg.norm(below + above, axis=1)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def source_commit(repo: Path) -> str:
    return subprocess.check_output(
        ["git", "rev-parse", "HEAD"],
        cwd=repo,
        text=True,
        stderr=subprocess.DEVNULL,
    ).strip()


def load_static_hardware_keys(path: Path = STATIC_HARDWARE_KEYS_PATH) -> list[str]:
    payload = json.loads(path.read_text())
    return [str(key) for key in payload["static_hardware_keys"]]


def _keys(payload: Mapping[str, object] | Sequence[str]) -> set[str]:
    if isinstance(payload, Mapping):
        return {str(key) for key in payload}
    return {str(key) for key in payload}


def validate_static_hardware_coverage(
    *,
    represented_groups: Sequence[str],
    documented_gate_only: Mapping[str, object],
    covered_by_other_in_loop: Mapping[str, object],
    static_hardware_keys: Sequence[str],
) -> None:
    represented = _keys(represented_groups)
    gate_only = _keys(documented_gate_only)
    other_in_loop = _keys(covered_by_other_in_loop)
    static = _keys(static_hardware_keys)
    missing = sorted(static - represented - gate_only - other_in_loop)
    if missing:
        raise ValueError(
            "SDF export coverage is incomplete for STATIC_HARDWARE keys "
            f"{missing}; represent them, mark them gate-only, or document the "
            "other in-loop coverage"
        )


def field_key(label: str) -> str:
    return re.sub(r"[^A-Za-z0-9_]+", "_", label).strip("_")


def world_meshes(scene) -> dict[str, object]:
    out = {}
    for node_name in scene.graph.nodes_geometry:
        transform, geom_name = scene.graph[node_name]
        mesh = scene.geometry[geom_name].copy()
        mesh.apply_transform(transform)
        out[node_name] = mesh
    return out


def resolve_group_nodes(meshes: Mapping[str, object], nodes: Sequence[str]) -> tuple[str, ...]:
    resolved = []
    missing = []
    for node in nodes:
        split_nodes = sorted(
            name for name in meshes if name.startswith(f"{node}__solid_")
        )
        if node in meshes and split_nodes:
            raise ValueError(
                f"GLB contains both aggregate node {node!r} and split solid "
                f"nodes {split_nodes}; refusing to double-count hardware"
            )
        if node in meshes:
            resolved.append(node)
        elif split_nodes:
            resolved.extend(split_nodes)
        else:
            missing.append(node)
    if missing:
        raise ValueError(f"GLB nodes not found: {missing}; available: {sorted(meshes)}")
    return tuple(resolved)


def group_mesh(meshes: Mapping[str, object], nodes: Sequence[str]):
    import trimesh

    resolved_nodes = resolve_group_nodes(meshes, nodes)
    node_meshes = tuple(meshes[node] for node in resolved_nodes)
    if len(node_meshes) > 1 and all(
        bool(getattr(mesh, "is_watertight", False))
        and bool(getattr(mesh, "is_winding_consistent", False))
        for mesh in node_meshes
    ):
        return ComponentUnionMesh(components=node_meshes)
    return trimesh.util.concatenate(node_meshes)


def represented_group_meshes(
    meshes: Mapping[str, object],
) -> dict[str, tuple[tuple[str, ...], object]]:
    return {
        label: (resolve_group_nodes(meshes, nodes), group_mesh(meshes, nodes))
        for label, nodes in SDF_GROUPS.items()
    }


def mesh_quality(mesh) -> dict[str, object]:
    if isinstance(mesh, ComponentUnionMesh):
        bounds = mesh.bounds
        triangle_counts = [len(component.faces) for component in mesh.components]
        vertex_counts = [len(component.vertices) for component in mesh.components]
        return {
            "watertight": True,
            "winding_consistent": True,
            "triangle_count": int(sum(triangle_counts)),
            "vertex_count": int(sum(vertex_counts)),
            "bounds_m": bounds.tolist(),
            "extents_m": (bounds[1] - bounds[0]).tolist(),
            "smallest_edge_length_m": None,
            "component_union": True,
            "component_count": mesh.component_count,
            "component_triangle_count_min": int(min(triangle_counts)),
            "component_triangle_count_max": int(max(triangle_counts)),
            "component_vertex_count_min": int(min(vertex_counts)),
            "component_vertex_count_max": int(max(vertex_counts)),
        }
    bounds = np.asarray(mesh.bounds, dtype=float)
    edge_lengths = np.asarray(
        getattr(mesh, "edges_unique_length", ()),
        dtype=float,
    )
    finite_positive_edges = edge_lengths[
        np.isfinite(edge_lengths) & (edge_lengths > 0.0)
    ]
    smallest_edge_length_m = (
        None
        if finite_positive_edges.size == 0
        else float(np.min(finite_positive_edges))
    )
    quality = {
        "watertight": bool(getattr(mesh, "is_watertight", False)),
        "winding_consistent": bool(getattr(mesh, "is_winding_consistent", False)),
        "triangle_count": int(len(mesh.faces)),
        "vertex_count": int(len(mesh.vertices)),
        "bounds_m": bounds.tolist(),
        "extents_m": (bounds[1] - bounds[0]).tolist(),
        "smallest_edge_length_m": smallest_edge_length_m,
    }
    return quality


def sign_method_for_mesh(mesh) -> str:
    return str(getattr(mesh, "sign_method", SIGN_METHOD))


def non_watertight_represented_groups(
    represented_meshes: Mapping[str, tuple[Sequence[str], object]],
) -> list[str]:
    return [
        label
        for label, (_, mesh) in represented_meshes.items()
        if not bool(getattr(mesh, "is_watertight", False))
    ]


def hardware_sdf_diagnostics(
    *,
    represented_meshes: Mapping[str, tuple[Sequence[str], object]],
    static_hardware_keys: Sequence[str],
    mesh_repairs: Mapping[str, Mapping[str, object]] | None = None,
) -> dict[str, object]:
    repairs = {} if mesh_repairs is None else mesh_repairs
    represented = set(represented_meshes)
    static = list(static_hardware_keys)
    records: list[dict[str, object]] = []
    non_watertight = non_watertight_represented_groups(represented_meshes)
    for label in static:
        if label in represented_meshes:
            nodes, mesh = represented_meshes[label]
            quality = mesh_quality(mesh)
            exportable = bool(quality["watertight"])
            field_kind = SIGNED_FIELD_KIND if exportable else SIGN_AMBIGUOUS_FIELD_KIND
            record = {
                "label": label,
                "role": REPRESENTED_SDF_ROLE,
                "nodes": list(nodes),
                "exportable": exportable,
                "field_kind": field_kind,
                "sign_method": sign_method_for_mesh(mesh),
                "mesh_quality": quality,
                "reason": (
                    "signed SDF export requires a watertight mesh"
                    if not exportable
                    else "represented in the optimizer SDF proxy"
                ),
            }
            if label in repairs:
                record["mesh_repair"] = dict(repairs[label])
            records.append(record)
        elif label in COVERED_BY_OTHER_IN_LOOP:
            records.append(
                {
                    "label": label,
                    "role": COVERED_BY_OTHER_IN_LOOP_ROLE,
                    "exportable": False,
                    "reason": COVERED_BY_OTHER_IN_LOOP[label]["reason"],
                    "covered_by": COVERED_BY_OTHER_IN_LOOP[label]["covered_by"],
                }
            )
        elif label in DOCUMENTED_GATE_ONLY:
            records.append(
                {
                    "label": label,
                    "role": DOCUMENTED_GATE_ONLY_ROLE,
                    "exportable": False,
                    "reason": DOCUMENTED_GATE_ONLY[label]["reason"],
                    "covered_by": DOCUMENTED_GATE_ONLY[label]["covered_by"],
                }
            )
        else:
            records.append(
                {
                    "label": label,
                    "role": "missing",
                    "exportable": False,
                    "reason": "STATIC_HARDWARE key has no SDF, gate-only, or other in-loop coverage",
                }
            )

    extra_represented = sorted(represented - set(static))
    for label in extra_represented:
        nodes, mesh = represented_meshes[label]
        quality = mesh_quality(mesh)
        record = {
            "label": label,
            "role": EXTRA_REPRESENTED_SDF_ROLE,
            "nodes": list(nodes),
            "exportable": bool(quality["watertight"]),
            "field_kind": (
                SIGNED_FIELD_KIND
                if bool(quality["watertight"])
                else SIGN_AMBIGUOUS_FIELD_KIND
            ),
            "sign_method": sign_method_for_mesh(mesh),
            "mesh_quality": quality,
            "reason": "represented in SDF_GROUPS but absent from STATIC_HARDWARE",
        }
        if label in repairs:
            record["mesh_repair"] = dict(repairs[label])
        records.append(record)
    return {
        "schema_version": 1,
        "kind": "hardware_sdf_mesh_diagnostics",
        "sign_method": SIGN_METHOD,
        "sign_methods": sorted(
            {sign_method_for_mesh(mesh) for _, mesh in represented_meshes.values()}
        ),
        "static_hardware_keys": static,
        "represented_sdf_groups": sorted(represented),
        "covered_by_other_in_loop": COVERED_BY_OTHER_IN_LOOP,
        "documented_gate_only": DOCUMENTED_GATE_ONLY,
        "groups": records,
        "summary": {
            "non_watertight_represented_groups": non_watertight,
            "extra_represented_groups": extra_represented,
        },
    }


def write_hardware_sdf_diagnostics(
    path: Path,
    diagnostics: Mapping[str, object],
) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(diagnostics, indent=2, sort_keys=True))


def validate_represented_meshes_exportable(
    represented_meshes: Mapping[str, tuple[Sequence[str], object]],
) -> None:
    non_watertight = non_watertight_represented_groups(represented_meshes)
    if non_watertight:
        raise ValueError(
            "cannot export optimizer-safe hardware SDF for non-watertight "
            f"represented groups {non_watertight}; repair the CAD groups or "
            "mark them gate-only before producing optimizer-loadable SDF manifests"
        )


def _edge_counts(mesh) -> tuple[int, int]:
    edges = np.asarray(mesh.edges_sorted)
    if edges.size == 0:
        return 0, 0
    _, counts = np.unique(edges, axis=0, return_counts=True)
    return int(np.count_nonzero(counts == 1)), int(np.count_nonzero(counts > 2))


def _face_centroids(mesh) -> np.ndarray:
    triangles = np.asarray(mesh.triangles, dtype=np.float64)
    if triangles.size == 0:
        return np.empty((0, 3), dtype=np.float64)
    return triangles.mean(axis=1)


def _surface_validation_points(mesh) -> np.ndarray:
    if isinstance(mesh, ComponentUnionMesh):
        centroids = [
            _face_centroids(component)
            for component in mesh.components
            if len(component.faces) > 0
        ]
        if not centroids:
            return np.empty((0, 3), dtype=np.float64)
        return np.concatenate(centroids, axis=0)
    return _face_centroids(mesh)


def _max_nearest_surface_distance(mesh, points: np.ndarray) -> float:
    if points.size == 0:
        return 0.0
    distances = np.asarray(mesh.nearest.on_surface(points)[1], dtype=np.float64)
    if not np.isfinite(distances).all():
        raise ValueError("mesh repair surface-distance validation returned non-finite values")
    return float(np.max(distances))


def _validate_mesh_error_budget(mesh_error_budget_m: float) -> None:
    if not math.isfinite(mesh_error_budget_m) or mesh_error_budget_m < 0.0:
        raise ValueError("--mesh-error-mm must be finite and non-negative")


def _repair_component_for_sdf(
    *,
    label: str,
    component_index: int,
    component,
    mesh_error_budget_m: float,
):
    if bool(getattr(component, "is_watertight", False)) and bool(
        getattr(component, "is_winding_consistent", False)
    ):
        return component, None

    import trimesh

    original_quality = mesh_quality(component)
    repaired = component.copy()
    trimesh.repair.fix_winding(repaired)
    trimesh.repair.fix_normals(repaired)
    trimesh.repair.fill_holes(repaired, use_fan=True)
    if not bool(getattr(repaired, "is_watertight", False)):
        raise ValueError(
            f"mesh repair for group {label!r} component {component_index} "
            "did not produce a watertight mesh"
        )
    if not bool(getattr(repaired, "is_winding_consistent", False)):
        raise ValueError(
            f"mesh repair for group {label!r} component {component_index} "
            "did not produce consistent winding"
        )

    component_to_repaired_m = _max_nearest_surface_distance(
        repaired,
        _surface_validation_points(component),
    )
    repaired_to_component_m = _max_nearest_surface_distance(
        component,
        _surface_validation_points(repaired),
    )
    max_centroid_drift_m = max(component_to_repaired_m, repaired_to_component_m)
    if max_centroid_drift_m > mesh_error_budget_m + 1.0e-12:
        raise ValueError(
            f"mesh repair for group {label!r} component {component_index} has "
            f"centroid drift {max_centroid_drift_m:.6g} m above --mesh-error-mm "
            f"budget {mesh_error_budget_m:.6g} m"
        )

    boundary_edges, nonmanifold_edges = _edge_counts(repaired)
    if boundary_edges or nonmanifold_edges:
        raise ValueError(
            f"mesh repair for group {label!r} component {component_index} left "
            f"boundary/nonmanifold edges: {boundary_edges}/{nonmanifold_edges}"
        )

    return repaired, {
        "component_index": component_index,
        "original_mesh_quality": original_quality,
        "repaired_mesh_quality": mesh_quality(repaired),
        "max_component_to_repaired_centroid_distance_m": component_to_repaired_m,
        "max_repaired_to_component_centroid_distance_m": repaired_to_component_m,
        "max_centroid_surface_drift_m": max_centroid_drift_m,
    }


def repair_nonwatertight_mesh_for_sdf(
    *,
    label: str,
    mesh,
    mesh_error_budget_m: float,
):
    """Return a watertight mesh plus provenance for explicit repair mode."""
    if bool(getattr(mesh, "is_watertight", False)):
        return mesh, None
    _validate_mesh_error_budget(mesh_error_budget_m)

    import trimesh

    original_quality = mesh_quality(mesh)
    parts = mesh.copy().split(only_watertight=False)
    kept_parts = []
    discarded_fragment_points: list[list[float]] = []
    discarded_fragment_area_m2 = 0.0
    discarded_fragment_count = 0
    for part in parts:
        if len(part.faces) <= 1:
            if len(part.faces) == 1:
                triangle = np.asarray(part.vertices[part.faces[0]], dtype=np.float64)
                discarded_fragment_points.extend(triangle.tolist())
                discarded_fragment_points.append(triangle.mean(axis=0).tolist())
                discarded_fragment_area_m2 += float(part.area)
                discarded_fragment_count += 1
            continue
        trimesh.repair.fix_winding(part)
        trimesh.repair.fix_normals(part)
        trimesh.repair.fill_holes(part, use_fan=True)
        kept_parts.append(part)
    if not kept_parts:
        raise ValueError(f"mesh repair for group {label!r} found no nontrivial components")

    repaired = trimesh.util.concatenate(kept_parts)
    if discarded_fragment_points:
        fragment_points = np.asarray(discarded_fragment_points, dtype=np.float64)
        max_fragment_distance_m = _max_nearest_surface_distance(
            repaired,
            fragment_points,
        )
        if max_fragment_distance_m > REPAIR_REDUNDANT_FRAGMENT_TOLERANCE_M:
            raise ValueError(
                f"mesh repair for group {label!r} would discard non-redundant "
                f"single-triangle fragments; max distance {max_fragment_distance_m:.6g} m"
            )
    else:
        max_fragment_distance_m = 0.0

    if not bool(getattr(repaired, "is_watertight", False)):
        raise ValueError(f"mesh repair for group {label!r} did not produce a watertight mesh")
    if not bool(getattr(repaired, "is_winding_consistent", False)):
        raise ValueError(
            f"mesh repair for group {label!r} did not produce consistent winding"
        )

    original_to_repaired_m = _max_nearest_surface_distance(
        repaired,
        _face_centroids(mesh),
    )
    repaired_to_original_m = _max_nearest_surface_distance(
        mesh,
        _face_centroids(repaired),
    )
    max_centroid_drift_m = max(original_to_repaired_m, repaired_to_original_m)
    if max_centroid_drift_m > mesh_error_budget_m + 1.0e-12:
        raise ValueError(
            f"mesh repair for group {label!r} has centroid drift "
            f"{max_centroid_drift_m:.6g} m above --mesh-error-mm budget "
            f"{mesh_error_budget_m:.6g} m"
        )

    boundary_edges, nonmanifold_edges = _edge_counts(repaired)
    if boundary_edges or nonmanifold_edges:
        raise ValueError(
            f"mesh repair for group {label!r} left boundary/nonmanifold edges: "
            f"{boundary_edges}/{nonmanifold_edges}"
        )

    metadata = {
        "method": REPAIR_METHOD,
        "original_mesh_quality": original_quality,
        "repaired_mesh_quality": mesh_quality(repaired),
        "component_count": len(parts),
        "discarded_single_triangle_components": discarded_fragment_count,
        "discarded_single_triangle_area_m2": discarded_fragment_area_m2,
        "max_discarded_fragment_distance_m": max_fragment_distance_m,
        "max_original_to_repaired_centroid_distance_m": original_to_repaired_m,
        "max_repaired_to_original_centroid_distance_m": repaired_to_original_m,
        "max_centroid_surface_drift_m": max_centroid_drift_m,
        "mesh_error_budget_m": mesh_error_budget_m,
        "redundant_fragment_tolerance_m": REPAIR_REDUNDANT_FRAGMENT_TOLERANCE_M,
    }
    return repaired, metadata


def prepare_nonwatertight_mesh_for_sdf(
    *,
    label: str,
    mesh,
    mesh_error_budget_m: float,
):
    """Return an optimizer-safe mesh representation for explicit repair mode.

    Multi-component groups are signed as a union of independently watertight
    components, avoiding artificial caps between adjacent hardware solids.
    """
    if bool(getattr(mesh, "is_watertight", False)):
        return mesh, None
    _validate_mesh_error_budget(mesh_error_budget_m)

    parts = mesh.copy().split(only_watertight=False)
    kept_parts = []
    repaired_components: list[dict[str, object]] = []
    original_to_export_distances_m: list[float] = []
    export_to_original_distances_m: list[float] = []
    component_drifts_m: list[float] = []
    discarded_fragment_points: list[list[float]] = []
    discarded_fragment_area_m2 = 0.0
    discarded_fragment_count = 0
    for component_index, part in enumerate(parts):
        if len(part.faces) <= 1:
            if len(part.faces) == 1:
                triangle = np.asarray(part.vertices[part.faces[0]], dtype=np.float64)
                discarded_fragment_points.extend(triangle.tolist())
                discarded_fragment_points.append(triangle.mean(axis=0).tolist())
                discarded_fragment_area_m2 += float(part.area)
                discarded_fragment_count += 1
            continue
        export_part, component_repair = _repair_component_for_sdf(
            label=label,
            component_index=component_index,
            component=part,
            mesh_error_budget_m=mesh_error_budget_m,
        )
        kept_parts.append(export_part)
        if component_repair is not None:
            repaired_components.append(component_repair)
            original_to_export_distances_m.append(
                float(component_repair["max_component_to_repaired_centroid_distance_m"])
            )
            export_to_original_distances_m.append(
                float(component_repair["max_repaired_to_component_centroid_distance_m"])
            )
            component_drifts_m.append(
                float(component_repair["max_centroid_surface_drift_m"])
            )
        else:
            original_to_export_distances_m.append(0.0)
            export_to_original_distances_m.append(0.0)
            component_drifts_m.append(0.0)

    if not kept_parts:
        raise ValueError(f"mesh repair for group {label!r} found no nontrivial components")
    export_mesh = (
        kept_parts[0]
        if len(kept_parts) == 1
        else ComponentUnionMesh(components=tuple(kept_parts))
    )

    if discarded_fragment_points:
        fragment_points = np.asarray(discarded_fragment_points, dtype=np.float64)
        max_fragment_distance_m = _max_nearest_surface_distance(
            export_mesh,
            fragment_points,
        )
        if max_fragment_distance_m > REPAIR_REDUNDANT_FRAGMENT_TOLERANCE_M:
            raise ValueError(
                f"mesh repair for group {label!r} would discard non-redundant "
                f"single-triangle fragments; max distance {max_fragment_distance_m:.6g} m"
            )
    else:
        max_fragment_distance_m = 0.0

    original_to_export_m = max(original_to_export_distances_m)
    export_to_original_m = max(export_to_original_distances_m)
    max_centroid_drift_m = max(component_drifts_m)
    if max_centroid_drift_m > mesh_error_budget_m + 1.0e-12:
        raise ValueError(
            f"mesh repair for group {label!r} has centroid drift "
            f"{max_centroid_drift_m:.6g} m above --mesh-error-mm budget "
            f"{mesh_error_budget_m:.6g} m"
        )

    metadata = {
        "method": (
            COMPONENT_UNION_METHOD
            if isinstance(export_mesh, ComponentUnionMesh)
            else REPAIR_METHOD
        ),
        "sign_method": sign_method_for_mesh(export_mesh),
        "original_mesh_quality": mesh_quality(mesh),
        "export_mesh_quality": mesh_quality(export_mesh),
        "source_component_count": len(parts),
        "export_component_count": len(kept_parts),
        "discarded_single_triangle_components": discarded_fragment_count,
        "discarded_single_triangle_area_m2": discarded_fragment_area_m2,
        "max_discarded_fragment_distance_m": max_fragment_distance_m,
        "max_original_to_export_centroid_distance_m": original_to_export_m,
        "max_export_to_original_centroid_distance_m": export_to_original_m,
        "max_centroid_surface_drift_m": max_centroid_drift_m,
        "mesh_error_budget_m": mesh_error_budget_m,
        "redundant_fragment_tolerance_m": REPAIR_REDUNDANT_FRAGMENT_TOLERANCE_M,
    }
    if repaired_components:
        metadata["repaired_components"] = repaired_components
    return export_mesh, metadata


def prepare_represented_meshes_for_export(
    represented_meshes: Mapping[str, tuple[Sequence[str], object]],
    *,
    repair_nonwatertight: bool,
    mesh_error_budget_m: float,
) -> tuple[
    dict[str, tuple[Sequence[str], object]],
    dict[str, Mapping[str, object]],
]:
    prepared: dict[str, tuple[Sequence[str], object]] = {}
    repairs: dict[str, Mapping[str, object]] = {}
    for label, (nodes, mesh) in represented_meshes.items():
        if repair_nonwatertight:
            export_mesh, repair = prepare_nonwatertight_mesh_for_sdf(
                label=label,
                mesh=mesh,
                mesh_error_budget_m=mesh_error_budget_m,
            )
        else:
            export_mesh, repair = mesh, None
        prepared[label] = (nodes, export_mesh)
        if repair is not None:
            repairs[label] = repair
    return prepared, repairs


def sdf_error_budget(
    *,
    spacing_m: float,
    sweep_sample_error_m: float,
    sign_error_m: float,
    mesh_error_m: float,
    oracle_mapping_error_m: float,
) -> dict[str, float]:
    """Return the optimizer margin budget carried by the SDF manifest."""
    values = (
        float(sweep_sample_error_m),
        0.5 * math.sqrt(3.0) * float(spacing_m),
        float(sign_error_m),
        float(mesh_error_m),
        float(oracle_mapping_error_m),
    )
    components = dict(zip(ERROR_BUDGET_COMPONENT_KEYS, values))
    for key, value in components.items():
        if not math.isfinite(value) or value < 0.0:
            raise ValueError(f"{key} must be finite and non-negative")
    components["e_total_m"] = sum(components.values())
    return components


def effective_margin(
    safety_margin_m: float,
    error_budget_m: Mapping[str, float],
) -> float:
    if not math.isfinite(safety_margin_m) or safety_margin_m <= 0.0:
        raise ValueError("safety_margin_m must be finite and positive")
    total = float(error_budget_m["e_total_m"])
    if not math.isfinite(total):
        raise ValueError("error_budget_m.e_total_m must be finite")
    return float(safety_margin_m) + total


def validate_narrow_band_margin(narrow_band_m: float, effective_margin_m: float) -> None:
    if not math.isfinite(narrow_band_m) or narrow_band_m <= 0.0:
        raise ValueError("narrow_band_m must be finite and positive")
    if not math.isfinite(effective_margin_m) or effective_margin_m <= 0.0:
        raise ValueError("effective_margin_m must be finite and positive")
    if narrow_band_m + 1.0e-12 < effective_margin_m:
        raise ValueError(
            "narrow_band_m must cover effective_margin_m so outside-grid "
            f"samples are safe ({narrow_band_m} < {effective_margin_m})"
        )


def spacing_slug(spacing_mm: float) -> str:
    if not math.isfinite(spacing_mm) or spacing_mm <= 0.0:
        raise ValueError("spacing_mm must be finite and positive")
    return f"{spacing_mm:g}".replace(".", "p") + "mm"


def suffixed_sdf_path(path: Path, spacing_mm: float) -> Path:
    return path.with_name(f"{path.stem}_{spacing_slug(spacing_mm)}{path.suffix}")


def requested_spacing_mm(args: argparse.Namespace) -> tuple[float, ...]:
    sweep_spacing_mm = getattr(args, "sweep_spacing_mm", None)
    per_group_spacing = getattr(args, "per_group_spacing", None)
    if sweep_spacing_mm is not None and per_group_spacing:
        raise ValueError("--per-group-spacing cannot be combined with --sweep-spacing-mm")
    if sweep_spacing_mm is None:
        spacing_values = (float(args.spacing_mm),)
    else:
        spacing_values = tuple(float(spacing_mm) for spacing_mm in sweep_spacing_mm)
    for spacing_mm in spacing_values:
        spacing_slug(spacing_mm)
    return spacing_values


def planned_sdf_outputs(args: argparse.Namespace) -> tuple[tuple[float, Path, Path], ...]:
    spacing_values_mm = requested_spacing_mm(args)
    sweep_mode = getattr(args, "sweep_spacing_mm", None) is not None
    outputs = tuple(
        (
            spacing_mm,
            suffixed_sdf_path(args.out_manifest, spacing_mm)
            if sweep_mode
            else args.out_manifest,
            suffixed_sdf_path(args.out_data, spacing_mm)
            if sweep_mode
            else args.out_data,
        )
        for spacing_mm in spacing_values_mm
    )
    paths = [path for _, out_manifest, out_data in outputs for path in (out_manifest, out_data)]
    duplicates = sorted({path for path in paths if paths.count(path) > 1})
    if duplicates:
        raise ValueError(f"SDF output paths must be unique: {duplicates}")
    return outputs


def parse_per_group_spacing_mm(
    records: Sequence[str] | None,
    *,
    allowed_labels: Sequence[str],
) -> dict[str, float]:
    if not records:
        return {}
    allowed = set(allowed_labels)
    spacings: dict[str, float] = {}
    for record in records:
        if "=" not in record:
            raise ValueError(
                "--per-group-spacing entries must use label=spacing_mm format"
            )
        label, raw_spacing = record.split("=", 1)
        label = label.strip()
        if label not in allowed:
            raise ValueError(
                f"unknown --per-group-spacing label {label!r}; expected one of "
                f"{sorted(allowed)}"
            )
        if label in spacings:
            raise ValueError(f"duplicate --per-group-spacing label {label!r}")
        try:
            spacing_mm = float(raw_spacing)
        except ValueError as exc:
            raise ValueError(
                f"--per-group-spacing for {label!r} must be numeric"
            ) from exc
        spacing_slug(spacing_mm)
        spacings[label] = spacing_mm
    return spacings


def group_spacing_mm(
    *,
    label: str,
    default_spacing_mm: float,
    per_group_spacing_mm: Mapping[str, float],
) -> float:
    return float(per_group_spacing_mm.get(label, default_spacing_mm))


def _mesh_vertices_faces(mesh) -> tuple[np.ndarray, np.ndarray] | None:
    if isinstance(mesh, ComponentUnionMesh):
        return None
    vertices = getattr(mesh, "vertices", None)
    faces = getattr(mesh, "faces", None)
    if vertices is None or faces is None:
        return None
    vertex_array = np.ascontiguousarray(vertices, dtype=np.float64)
    face_array = np.ascontiguousarray(faces, dtype=np.int64)
    if vertex_array.ndim != 2 or vertex_array.shape[1] != 3:
        return None
    if face_array.ndim != 2 or face_array.shape[1] != 3:
        return None
    if vertex_array.shape[0] == 0 or face_array.shape[0] == 0:
        return None
    return vertex_array, face_array


def _libigl_signed_values(
    vertices: np.ndarray,
    faces: np.ndarray,
    points: np.ndarray,
    batch_size: int,
) -> np.ndarray:
    import igl

    values = np.empty(points.shape[0], dtype=np.float64)
    sign_type = igl.SignedDistanceType.SIGNED_DISTANCE_TYPE_PSEUDONORMAL
    for start in range(0, points.shape[0], batch_size):
        stop = min(start + batch_size, points.shape[0])
        batch = np.ascontiguousarray(points[start:stop], dtype=np.float64)
        signed_distances, _, _, _ = igl.signed_distance(
            batch,
            vertices,
            faces,
            sign_type,
        )
        signed_distances = np.asarray(signed_distances, dtype=np.float64)
        if signed_distances.shape != values[start:stop].shape:
            raise ValueError("libigl signed-distance query returned an unexpected shape")
        if not np.isfinite(signed_distances).all():
            raise ValueError("libigl signed-distance query returned non-finite values")
        values[start:stop] = signed_distances
    return values


def _trimesh_signed_surface_values(
    mesh,
    points: np.ndarray,
    batch_size: int,
) -> np.ndarray:
    values = np.empty(points.shape[0], dtype=np.float64)
    for start in range(0, points.shape[0], batch_size):
        stop = min(start + batch_size, points.shape[0])
        batch = np.ascontiguousarray(points[start:stop], dtype=np.float64)
        _, distances, _ = mesh.nearest.on_surface(batch)
        distances = np.asarray(distances, dtype=np.float64)
        if not np.isfinite(distances).all():
            raise ValueError("SDF surface distances must be finite")
        inside = mesh.contains(batch)
        inside = np.asarray(inside, dtype=bool)
        if inside.shape != distances.shape:
            raise ValueError("mesh.contains returned an unexpected shape")
        values[start:stop] = np.where(inside, -distances, distances)
    return values


def _signed_surface_values(mesh, points: np.ndarray, batch_size: int) -> np.ndarray:
    if isinstance(mesh, ComponentUnionMesh):
        values = np.full(points.shape[0], np.inf, dtype=np.float64)
        for component in mesh.components:
            component_values = _signed_surface_values(component, points, batch_size)
            values = np.minimum(values, component_values)
        if not np.isfinite(values).all():
            raise ValueError("component-union signed-distance query returned no values")
        return values

    mesh_arrays = _mesh_vertices_faces(mesh)
    if mesh_arrays is not None:
        vertices, faces = mesh_arrays
        return _libigl_signed_values(vertices, faces, points, batch_size)

    return _trimesh_signed_surface_values(mesh, points, batch_size)


def signed_distance_grid(
    mesh,
    *,
    spacing_m: float,
    narrow_band_m: float,
    max_cells: int,
    query_batch_size: int,
    group_label: str,
) -> tuple[np.ndarray, np.ndarray]:
    if query_batch_size <= 0:
        raise ValueError("--query-batch-size must be positive")
    if not math.isfinite(spacing_m) or spacing_m <= 0.0:
        raise ValueError("spacing_m must be finite and positive")
    if not math.isfinite(narrow_band_m) or narrow_band_m < 0.0:
        raise ValueError("narrow_band_m must be finite and non-negative")
    if not bool(getattr(mesh, "is_watertight", False)):
        raise ValueError(
            "cannot export optimizer-safe hardware SDF for non-watertight "
            f"group {group_label!r}; repair the CAD group or keep it gate-only"
        )
    bounds = np.asarray(mesh.bounds, dtype=float)
    origin = bounds[0] - narrow_band_m
    upper = bounds[1] + narrow_band_m
    shape = np.ceil((upper - origin) / spacing_m).astype(int) + 1
    cell_count = int(np.prod(shape))
    if cell_count > max_cells:
        raise ValueError(
            f"SDF grid would allocate {cell_count} cells, above --max-cells-per-group "
            f"{max_cells}; increase spacing or reduce narrow-band"
        )

    grid = np.empty(tuple(shape), dtype=np.float32)
    xs = origin[0] + spacing_m * np.arange(shape[0])
    ys = origin[1] + spacing_m * np.arange(shape[1])
    zs = origin[2] + spacing_m * np.arange(shape[2])
    yy, zz = np.meshgrid(ys, zs, indexing="ij")
    yz = np.column_stack([yy.ravel(), zz.ravel()])
    for i, x in enumerate(xs):
        query_points = np.column_stack(
            [np.full(yz.shape[0], x), yz[:, 0], yz[:, 1]]
        )
        values = _signed_surface_values(mesh, query_points, query_batch_size)
        if not np.isfinite(values).all():
            raise ValueError(f"SDF values for group {group_label!r} must be finite")
        grid[i, :, :] = values.reshape((shape[1], shape[2]))
    return grid, origin


def _mesh_components(mesh) -> tuple[object, ...]:
    if isinstance(mesh, ComponentUnionMesh):
        return mesh.components
    return (mesh,)


def _sparse_triangle_yz_ranges_by_x(
    mesh,
    *,
    origin: np.ndarray,
    shape: tuple[int, int, int],
    spacing_m: float,
    narrow_band_m: float,
    group_label: str,
) -> list[list[tuple[int, int, int, int]]]:
    ranges_by_x: list[list[tuple[int, int, int, int]]] = [
        [] for _ in range(shape[0])
    ]
    shape_array = np.asarray(shape, dtype=np.int64)
    for component in _mesh_components(mesh):
        mesh_arrays = _mesh_vertices_faces(component)
        if mesh_arrays is None:
            raise ValueError(
                "sparse narrow-band SDF export requires triangle vertices/faces "
                f"for group {group_label!r}"
            )
        vertices, faces = mesh_arrays
        for start in range(0, faces.shape[0], 100_000):
            stop = min(start + 100_000, faces.shape[0])
            triangles = vertices[faces[start:stop]]
            lower = np.min(triangles, axis=1) - narrow_band_m
            upper = np.max(triangles, axis=1) + narrow_band_m
            lower_index = np.floor((lower - origin) / spacing_m).astype(np.int64)
            upper_index = np.ceil((upper - origin) / spacing_m).astype(np.int64)
            lower_index = np.maximum(lower_index, 0)
            upper_index = np.minimum(upper_index, shape_array - 1)
            valid = np.all(lower_index <= upper_index, axis=1)
            for lo, hi in zip(lower_index[valid], upper_index[valid]):
                x_start, y_start, z_start = (int(value) for value in lo)
                x_stop, y_stop, z_stop = (int(value) for value in hi)
                yz_range = (y_start, y_stop + 1, z_start, z_stop + 1)
                for x_index in range(x_start, x_stop + 1):
                    ranges_by_x[x_index].append(yz_range)
    return ranges_by_x


def sparse_signed_distance_shell(
    mesh,
    *,
    spacing_m: float,
    narrow_band_m: float,
    max_cells: int,
    query_batch_size: int,
    group_label: str,
) -> SparseSignedDistanceShell:
    if query_batch_size <= 0:
        raise ValueError("--query-batch-size must be positive")
    if max_cells <= 0:
        raise ValueError("--max-cells-per-group must be positive")
    if not math.isfinite(spacing_m) or spacing_m <= 0.0:
        raise ValueError("spacing_m must be finite and positive")
    if not math.isfinite(narrow_band_m) or narrow_band_m <= 0.0:
        raise ValueError("narrow_band_m must be finite and positive")
    if not bool(getattr(mesh, "is_watertight", False)):
        raise ValueError(
            "cannot export optimizer-safe sparse hardware SDF for non-watertight "
            f"group {group_label!r}; repair the CAD group or keep it gate-only"
        )
    bounds = np.asarray(mesh.bounds, dtype=float)
    origin = bounds[0] - narrow_band_m
    upper = bounds[1] + narrow_band_m
    shape_array = np.ceil((upper - origin) / spacing_m).astype(np.int64) + 1
    shape = (int(shape_array[0]), int(shape_array[1]), int(shape_array[2]))
    dense_cell_count = int(np.prod(shape_array))
    ranges_by_x = _sparse_triangle_yz_ranges_by_x(
        mesh,
        origin=origin,
        shape=shape,
        spacing_m=spacing_m,
        narrow_band_m=narrow_band_m,
        group_label=group_label,
    )

    indices_chunks: list[np.ndarray] = []
    values_chunks: list[np.ndarray] = []
    candidate_cell_count = 0
    stored_cell_count = 0
    ys = origin[1] + spacing_m * np.arange(shape[1])
    zs = origin[2] + spacing_m * np.arange(shape[2])
    for x_index, yz_ranges in enumerate(ranges_by_x):
        if not yz_ranges:
            continue
        yz_mask = np.zeros((shape[1], shape[2]), dtype=bool)
        for y_start, y_stop, z_start, z_stop in yz_ranges:
            yz_mask[y_start:y_stop, z_start:z_stop] = True
        y_indices, z_indices = np.nonzero(yz_mask)
        candidate_cell_count += int(y_indices.size)
        if y_indices.size == 0:
            continue
        x = origin[0] + spacing_m * x_index
        query_points = np.column_stack(
            (
                np.full(y_indices.shape[0], x, dtype=np.float64),
                ys[y_indices],
                zs[z_indices],
            )
        )
        values = _signed_surface_values(mesh, query_points, query_batch_size)
        if not np.isfinite(values).all():
            raise ValueError(f"SDF values for group {group_label!r} must be finite")
        in_band = np.abs(values) <= narrow_band_m + 1.0e-12
        if not np.any(in_band):
            continue
        x_indices = np.full(np.count_nonzero(in_band), x_index, dtype=np.int32)
        stored_indices = np.column_stack(
            (
                x_indices,
                y_indices[in_band].astype(np.int32, copy=False),
                z_indices[in_band].astype(np.int32, copy=False),
            )
        )
        indices_chunks.append(stored_indices)
        values_chunks.append(values[in_band].astype(np.float32, copy=False))
        stored_cell_count += int(stored_indices.shape[0])
        if stored_cell_count > max_cells:
            raise ValueError(
                f"sparse SDF shell would store {stored_cell_count} cells for "
                f"group {group_label!r}, above --max-cells-per-group {max_cells}; "
                "increase spacing or reduce narrow-band"
            )

    if not indices_chunks:
        raise ValueError(f"sparse SDF shell for group {group_label!r} stored no cells")
    indices = np.ascontiguousarray(np.concatenate(indices_chunks, axis=0), dtype=np.int32)
    values = np.ascontiguousarray(np.concatenate(values_chunks, axis=0), dtype=np.float32)
    return SparseSignedDistanceShell(
        indices=indices,
        values=values,
        origin=origin,
        shape=shape,
        dense_cell_count=dense_cell_count,
        candidate_cell_count=candidate_cell_count,
    )


def build_manifest(
    *,
    data_file: Path,
    data_sha256: str,
    glb_path: Path,
    glb_sha256: str,
    groups: Sequence[Mapping[str, object]],
    static_hardware_keys: Sequence[str],
    spacing_m: float,
    narrow_band_m: float,
    safety_margin_m: float,
    error_budget_m: Mapping[str, float],
    exporter_commit: str,
    storage_kind: str | None = None,
    storage_layout: str | None = None,
    per_group_spacing_policy_m: Mapping[str, float] | None = None,
) -> dict[str, object]:
    represented_groups = [str(group["label"]) for group in groups]
    validate_static_hardware_coverage(
        represented_groups=represented_groups,
        documented_gate_only=DOCUMENTED_GATE_ONLY,
        covered_by_other_in_loop=COVERED_BY_OTHER_IN_LOOP,
        static_hardware_keys=static_hardware_keys,
    )
    effective_margin_m = effective_margin(safety_margin_m, error_budget_m)
    validate_narrow_band_margin(narrow_band_m, effective_margin_m)
    manifest: dict[str, object] = {
        "schema_version": 1,
        "kind": "hardware_sdf",
        "frame": "machine_metres_zup",
        "units": "m",
        "data_file": str(data_file),
        "data_sha256": data_sha256,
        "spacing_m": spacing_m,
        "narrow_band_m": narrow_band_m,
        "safety_margin_m": safety_margin_m,
        "error_budget_m": dict(error_budget_m),
        "effective_margin_m": effective_margin_m,
        "sign_convention": SDF_SIGN_CONVENTION,
        "margin_convention": SDF_MARGIN_CONVENTION,
        "sampling_seed": SEED,
        "static_hardware_keys": list(static_hardware_keys),
        "groups": list(groups),
        "covered_by_other_in_loop": COVERED_BY_OTHER_IN_LOOP,
        "documented_gate_only": DOCUMENTED_GATE_ONLY,
        "provenance": {
            "glb": str(glb_path),
            "glb_sha256": glb_sha256,
            "generator": "tools/export_hardware_sdf.py",
            "source_commit": exporter_commit,
            "generated_at_utc": datetime.datetime.now(
                datetime.timezone.utc
            ).isoformat(),
        },
    }
    if storage_kind is not None:
        manifest["storage_kind"] = storage_kind
    if storage_layout is not None:
        manifest["storage_layout"] = storage_layout
    if per_group_spacing_policy_m is not None:
        group_labels = {str(group["label"]) for group in groups}
        unknown_labels = sorted(set(per_group_spacing_policy_m) - group_labels)
        if unknown_labels:
            raise ValueError(
                "per_group_spacing_policy_m contains labels not present in groups: "
                f"{unknown_labels}"
            )
        policy: dict[str, float] = {}
        for label in sorted(per_group_spacing_policy_m):
            spacing_m = float(per_group_spacing_policy_m[label])
            if not math.isfinite(spacing_m) or spacing_m <= 0.0:
                raise ValueError(
                    "per_group_spacing_policy_m values must be finite and positive"
                )
            policy[label] = spacing_m
        manifest["spacing_mode"] = "per_group"
        manifest["per_group_spacing_policy"] = policy
    return manifest


def export_hardware_sdf_at_spacing(
    *,
    args: argparse.Namespace,
    represented_meshes: Mapping[str, tuple[Sequence[str], object]],
    static_hardware_keys: Sequence[str],
    spacing_mm: float,
    out_manifest: Path,
    out_data: Path,
    mesh_repairs: Mapping[str, Mapping[str, object]] | None = None,
    per_group_spacing_mm: Mapping[str, float] | None = None,
) -> None:
    spacing_m = spacing_mm / 1000.0
    narrow_band_m = args.narrow_band_mm / 1000.0
    safety_margin_m = args.safety_margin_mm / 1000.0
    error_budget_m = sdf_error_budget(
        spacing_m=spacing_m,
        sweep_sample_error_m=args.sweep_sample_error_mm / 1000.0,
        sign_error_m=args.sign_error_mm / 1000.0,
        mesh_error_m=args.mesh_error_mm / 1000.0,
        oracle_mapping_error_m=args.oracle_mapping_error_mm / 1000.0,
    )
    effective_margin_m = effective_margin(safety_margin_m, error_budget_m)
    if not math.isfinite(spacing_m) or spacing_m <= 0.0:
        raise ValueError("--spacing-mm must be finite and positive")
    if not math.isfinite(narrow_band_m) or narrow_band_m <= 0.0:
        raise ValueError("--narrow-band-mm must be finite and positive")
    validate_narrow_band_margin(narrow_band_m, effective_margin_m)

    fields: dict[str, np.ndarray] = {}
    group_specs = []
    repairs = {} if mesh_repairs is None else mesh_repairs
    spacing_overrides = {} if per_group_spacing_mm is None else per_group_spacing_mm
    use_sparse_shell = bool(getattr(args, "sparse_narrow_band_shell", False))
    per_group_spacing_policy_m: dict[str, float] | None = (
        {}
        if spacing_overrides
        else None
    )
    for label, (nodes, mesh) in represented_meshes.items():
        group_spacing_m = (
            group_spacing_mm(
                label=label,
                default_spacing_mm=spacing_mm,
                per_group_spacing_mm=spacing_overrides,
            )
            / 1000.0
        )
        group_error_budget_m = sdf_error_budget(
            spacing_m=group_spacing_m,
            sweep_sample_error_m=args.sweep_sample_error_mm / 1000.0,
            sign_error_m=args.sign_error_mm / 1000.0,
            mesh_error_m=args.mesh_error_mm / 1000.0,
            oracle_mapping_error_m=args.oracle_mapping_error_mm / 1000.0,
        )
        group_effective_margin_m = effective_margin(
            safety_margin_m,
            group_error_budget_m,
        )
        validate_narrow_band_margin(narrow_band_m, group_effective_margin_m)
        key = field_key(label)
        if use_sparse_shell:
            shell = sparse_signed_distance_shell(
                mesh,
                spacing_m=group_spacing_m,
                narrow_band_m=narrow_band_m,
                max_cells=args.max_cells_per_group,
                query_batch_size=args.query_batch_size,
                group_label=label,
            )
            sparse_indices_key = f"{key}_sparse_indices"
            sparse_values_key = f"{key}_sparse_values"
            fields[sparse_indices_key] = shell.indices
            fields[sparse_values_key] = shell.values
            group_spec = {
                "label": label,
                "field_key": key,
                "nodes": list(nodes),
                "origin_m": [float(v) for v in shell.origin],
                "spacing_m": group_spacing_m,
                "shape": list(shell.shape),
                "storage_layout": SPARSE_NARROW_BAND_SHELL_LAYOUT,
                "sparse_indices_key": sparse_indices_key,
                "sparse_values_key": sparse_values_key,
                "stored_cell_count": int(shell.indices.shape[0]),
                "sparse_default_value_m": group_effective_margin_m,
                "dense_cell_count": shell.dense_cell_count,
                "candidate_cell_count": shell.candidate_cell_count,
                "sign_method": sign_method_for_mesh(mesh),
                "effective_margin_m": group_effective_margin_m,
                "error_budget_m": group_error_budget_m,
                "mesh_quality": mesh_quality(mesh),
            }
            print(
                f"{label:23s} sparse_cells={shell.indices.shape[0]} "
                f"dense_shape={shell.shape} spacing={1000.0 * group_spacing_m:.3g} mm "
                f"origin={[round(float(v), 5) for v in shell.origin]}",
                flush=True,
            )
        else:
            grid, origin = signed_distance_grid(
                mesh,
                spacing_m=group_spacing_m,
                narrow_band_m=narrow_band_m,
                max_cells=args.max_cells_per_group,
                query_batch_size=args.query_batch_size,
                group_label=label,
            )
            fields[key] = grid
            group_spec = {
                "label": label,
                "field_key": key,
                "nodes": list(nodes),
                "origin_m": [float(v) for v in origin],
                "spacing_m": group_spacing_m,
                "shape": list(grid.shape),
                "sign_method": sign_method_for_mesh(mesh),
                "effective_margin_m": group_effective_margin_m,
                "error_budget_m": group_error_budget_m,
                "mesh_quality": mesh_quality(mesh),
            }
            print(
                f"{label:23s} grid={grid.shape} spacing={1000.0 * group_spacing_m:.3g} mm "
                f"origin={[round(float(v), 5) for v in origin]}",
                flush=True,
            )
        if per_group_spacing_policy_m is not None:
            per_group_spacing_policy_m[label] = group_spacing_m
        if label in repairs:
            group_spec["mesh_repair"] = dict(repairs[label])
        group_specs.append(group_spec)

    out_data.parent.mkdir(parents=True, exist_ok=True)
    out_manifest.parent.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(out_data, **fields)
    storage_kind: str | None = None
    storage_layout: str | None = None
    if use_sparse_shell:
        storage_kind = SPARSE_NARROW_BAND_SHELL_STORAGE_KIND
        storage_layout = SPARSE_NARROW_BAND_SHELL_LAYOUT
    elif spacing_overrides:
        storage_kind = PER_GROUP_DENSE_BBOX_STORAGE_KIND
    manifest = build_manifest(
        data_file=Path(os.path.relpath(out_data, out_manifest.parent)),
        data_sha256=sha256_file(out_data),
        glb_path=args.glb,
        glb_sha256=sha256_file(args.glb),
        groups=group_specs,
        static_hardware_keys=static_hardware_keys,
        spacing_m=spacing_m,
        narrow_band_m=narrow_band_m,
        safety_margin_m=safety_margin_m,
        error_budget_m=error_budget_m,
        exporter_commit=source_commit(REPO),
        storage_kind=storage_kind,
        storage_layout=storage_layout,
        per_group_spacing_policy_m=per_group_spacing_policy_m,
    )
    out_manifest.write_text(json.dumps(manifest, indent=2, sort_keys=True))
    print(f"wrote {out_manifest}", flush=True)
    print(f"wrote {out_data}", flush=True)


def export_hardware_sdf(args: argparse.Namespace) -> None:
    outputs = planned_sdf_outputs(args)
    per_group_spacing_mm = parse_per_group_spacing_mm(
        getattr(args, "per_group_spacing", None),
        allowed_labels=tuple(SDF_GROUPS),
    )

    import trimesh

    scene = trimesh.load(args.glb, force="scene")
    meshes = world_meshes(scene)
    represented_meshes = represented_group_meshes(meshes)
    represented_meshes, mesh_repairs = prepare_represented_meshes_for_export(
        represented_meshes,
        repair_nonwatertight=bool(getattr(args, "repair_nonwatertight", False)),
        mesh_error_budget_m=args.mesh_error_mm / 1000.0,
    )
    static_hardware_keys = load_static_hardware_keys(args.static_hardware_keys)
    diagnostics = hardware_sdf_diagnostics(
        represented_meshes=represented_meshes,
        static_hardware_keys=static_hardware_keys,
        mesh_repairs=mesh_repairs,
    )
    write_hardware_sdf_diagnostics(args.diagnostics_json, diagnostics)
    validate_static_hardware_coverage(
        represented_groups=tuple(represented_meshes),
        documented_gate_only=DOCUMENTED_GATE_ONLY,
        covered_by_other_in_loop=COVERED_BY_OTHER_IN_LOOP,
        static_hardware_keys=static_hardware_keys,
    )
    validate_represented_meshes_exportable(represented_meshes)
    for spacing_mm, out_manifest, out_data in outputs:
        export_hardware_sdf_at_spacing(
            args=args,
            represented_meshes=represented_meshes,
            static_hardware_keys=static_hardware_keys,
            spacing_mm=spacing_mm,
            out_manifest=out_manifest,
            out_data=out_data,
            mesh_repairs=mesh_repairs,
            per_group_spacing_mm=per_group_spacing_mm,
        )
    print(f"wrote {args.diagnostics_json}", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--glb", type=Path, default=GLB)
    parser.add_argument(
        "--static-hardware-keys",
        type=Path,
        default=STATIC_HARDWARE_KEYS_PATH,
    )
    parser.add_argument("--spacing-mm", type=float, default=4.0)
    parser.add_argument(
        "--per-group-spacing",
        action="append",
        metavar="LABEL=MM",
        help=(
            "Override grid spacing for one represented SDF group. Repeat for "
            "multiple groups. This mode writes spacing_mode=per_group, "
            "per_group_spacing_policy, and storage_kind=per_group_dense_bbox_grid "
            "in the manifest; it cannot be combined with --sweep-spacing-mm."
        ),
    )
    parser.add_argument(
        "--sweep-spacing-mm",
        type=float,
        nargs="+",
        help=(
            "Generate one suffixed manifest/data pair for each listed spacing; "
            "when set, this replaces --spacing-mm."
        ),
    )
    parser.add_argument("--narrow-band-mm", type=float, default=35.0)
    parser.add_argument("--safety-margin-mm", type=float, default=8.0)
    parser.add_argument("--sweep-sample-error-mm", type=float, required=True)
    parser.add_argument("--sign-error-mm", type=float, required=True)
    parser.add_argument("--mesh-error-mm", type=float, required=True)
    parser.add_argument("--oracle-mapping-error-mm", type=float, required=True)
    parser.add_argument(
        "--repair-nonwatertight",
        action="store_true",
        help=(
            "Explicitly prepare non-watertight represented groups before SDF export. "
            "Independently watertight components are signed as a union; any hole-fill "
            "or fragment-drop drift must fit within --mesh-error-mm, with provenance "
            "written to diagnostics and the manifest."
        ),
    )
    parser.add_argument(
        "--sparse-narrow-band-shell",
        action="store_true",
        help=(
            "Write sparse narrow-band shell payloads instead of dense local "
            "bounding-box grids. Each group stores sparse index/value arrays and "
            "manifest storage_layout=per_group_sparse_narrow_band_shell_v1, with "
            "sparse_default_value_m declaring omitted-cell semantics."
        ),
    )
    parser.add_argument("--max-cells-per-group", type=int, default=8_000_000)
    parser.add_argument("--query-batch-size", type=int, default=200_000)
    parser.add_argument(
        "--out-manifest",
        type=Path,
        default=Path(__file__).resolve().parent / "hardware_sdf.json",
    )
    parser.add_argument(
        "--out-data",
        type=Path,
        default=Path(__file__).resolve().parent / "hardware_sdf.npz",
    )
    parser.add_argument(
        "--diagnostics-json",
        type=Path,
        default=Path(__file__).resolve().parent / "hardware_sdf_diagnostics.json",
    )
    export_hardware_sdf(parser.parse_args())


if __name__ == "__main__":
    main()
