# /// script
# requires-python = ">=3.10"
# dependencies = ["build123d>=0.10", "trimesh>=4", "numpy"]
# ///
"""Canonical raw-fact inventory for the STEP -> GLB -> Bevy display verification.

Emits two JSON artifacts of *measured facts only* (no verdicts):

  out/glb_inventory.json   per-node world-frame AABB / triangle / vertex counts for
                           every geometry node in each viewer GLB (the geometry the
                           Bevy viewer actually spawns), in the GLB's native unit (m).
  out/step_inventory.json  per-file and per-solid bounding box (native STEP unit, mm),
                           volume, face/edge counts, and a face geom-type histogram
                           (curvature presence) for every source STEP file.

The verdict layer (correspondence, unit factor, %error, curvature adequacy, coverage)
is computed by downstream auditors against these facts, so the measurement is a single
deterministic source of truth and the judgement is independently reproducible.

  uv run tools/verify_step_display/inventory.py
"""

from __future__ import annotations

import json
from pathlib import Path

import numpy as np
import trimesh
from build123d import import_step

REPO = Path(__file__).resolve().parent.parent.parent          # hbt_clearance_viewer/
BANANA = REPO.parent                                          # CAD/banana_coils/
STEP_DIR = REPO.parent.parent / "CAD_files" / "STEP_files_exported_from_VW"
STEP_GEN_DIR = REPO.parent.parent / "CAD_files" / "STEP_files_generated_from_simsopt"
OUT = Path(__file__).resolve().parent / "out"

# The three GLBs the viewer loads (crates/app/src/scene.rs:101-105), plus the
# canonical machine-GLB source build.rs stages from, so a divergence is visible.
GLBS = {
    "assets/hbt_assembly.glb": REPO / "crates/app/assets/hbt_assembly.glb",
    "assets/bananas_from_step.glb": REPO / "crates/app/assets/bananas_from_step.glb",
    "assets/bananas_generated.glb": REPO / "crates/app/assets/bananas_generated.glb",
    "source/hbt_assembly.glb": BANANA / "hbt_assembly.glb",
}


def glb_node_inventory(path: Path) -> dict:
    """Per-geometry-node world-frame AABB + tri/vertex counts, matching the viewer's
    harvest (node transform applied; these assets are identity, but we apply it to be
    exact). Native unit = metres."""
    scene = trimesh.load(path, force="scene")
    nodes: dict[str, dict] = {}
    for name in scene.graph.nodes_geometry:
        transform, geom_name = scene.graph[name]
        mesh = scene.geometry[geom_name].copy()
        mesh.apply_transform(transform)
        lo, hi = mesh.bounds
        nodes[name] = {
            "geometry": geom_name,
            "vertices": int(len(mesh.vertices)),
            "triangles": int(len(mesh.faces)),
            "bounds_min_m": [float(v) for v in lo],
            "bounds_max_m": [float(v) for v in hi],
            "extents_m": [float(v) for v in (hi - lo)],
            "centroid_m": [float(v) for v in (hi + lo) * 0.5],
            "watertight": bool(mesh.is_watertight),
            "volume_m3": float(mesh.volume) if mesh.is_watertight else None,
        }
    return {
        "node_count": len(nodes),
        "all_graph_nodes": sorted(scene.graph.nodes),
        "nodes": dict(sorted(nodes.items())),
    }


def _geomtype_name(face) -> str:
    gt = face.geom_type
    return getattr(gt, "name", str(gt))


def step_inventory(path: Path) -> dict:
    """Per-file + per-solid AABB (native unit, mm), volume, face/edge counts, and a
    face geom-type histogram (PLANE vs CYLINDER/BSPLINE/... = curvature presence)."""
    shape = import_step(str(path))
    solids = shape.solids()
    whole = shape.bounding_box()
    file_hist: dict[str, int] = {}
    solid_rows = []
    for i, solid in enumerate(solids):
        bb = solid.bounding_box()
        hist: dict[str, int] = {}
        for face in solid.faces():
            key = _geomtype_name(face)
            hist[key] = hist.get(key, 0) + 1
            file_hist[key] = file_hist.get(key, 0) + 1
        solid_rows.append({
            "index": i,
            "bbox_min_mm": [bb.min.X, bb.min.Y, bb.min.Z],
            "bbox_max_mm": [bb.max.X, bb.max.Y, bb.max.Z],
            "extents_mm": [bb.size.X, bb.size.Y, bb.size.Z],
            "volume_mm3": float(solid.volume),
            "faces": len(solid.faces()),
            "edges": len(solid.edges()),
            "face_geomtypes": dict(sorted(hist.items())),
        })
    return {
        "solid_count": len(solids),
        "overall_bbox_min_mm": [whole.min.X, whole.min.Y, whole.min.Z],
        "overall_bbox_max_mm": [whole.max.X, whole.max.Y, whole.max.Z],
        "overall_extents_mm": [whole.size.X, whole.size.Y, whole.size.Z],
        "face_geomtypes_total": dict(sorted(file_hist.items())),
        "solids": solid_rows,
    }


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)

    glb_out = {}
    for label, path in GLBS.items():
        if not path.exists():
            glb_out[label] = {"error": "missing", "path": str(path)}
            continue
        inv = glb_node_inventory(path)
        inv["path"] = str(path)
        glb_out[label] = inv
        print(f"[GLB] {label}: {inv['node_count']} geometry nodes -> {sorted(inv['nodes'])}")
    (OUT / "glb_inventory.json").write_text(json.dumps(glb_out, indent=2) + "\n")

    step_files = sorted(STEP_DIR.glob("*.stp")) + sorted(STEP_GEN_DIR.glob("*.stp"))
    step_out = {}
    for path in step_files:
        inv = step_inventory(path)
        inv["path"] = str(path)
        step_out[path.name] = inv
        e = inv["overall_extents_mm"]
        print(
            f"[STEP] {path.name}: {inv['solid_count']} solids, "
            f"span_mm=({e[0]:.1f},{e[1]:.1f},{e[2]:.1f}), "
            f"faces={sum(s['faces'] for s in inv['solids'])}, "
            f"curved={inv['face_geomtypes_total']}"
        )
    (OUT / "step_inventory.json").write_text(json.dumps(step_out, indent=2) + "\n")

    print(f"\nwrote {OUT/'glb_inventory.json'} and {OUT/'step_inventory.json'}")


if __name__ == "__main__":
    main()
