# /// script
# requires-python = ">=3.10"
# dependencies = ["build123d>=0.10", "trimesh>=4", "numpy"]
# ///
"""Reproducibly build ``bananas_from_step.glb`` (the as-drawn CAD overlay) from
``step_bananas_flat_2026-05-25.stp`` — **no Fusion**.

This replaces the Autodesk Fusion ``NormalQualityTriangleMesh`` export with an in-repo
build123d/OpenCASCADE tessellation of the 10 saddle B-rep solids. Node IDENTITY is
preserved: each STEP solid is assigned the ``banana_coil_N`` name of the *nearest
committed ``frame_contract.json`` node centroid*, so the simsopt-coil pairing (``trailing_number`` / the
``frame_contract.json`` ``body_to_simsopt_assignment``) and the documented ~93 mm
CAD-vs-simsopt deviation stay consistent. Nodes are emitted in numeric order 1..10
(the ordered-name test in interference.rs).

Also rewrites the ``generated_glb`` + ``converter`` blocks of ``frame_contract.json``
so the provenance is accurate (build123d, not Fusion) and the pinned triangle count
stays in sync. Prints the new triangle total to update the interference.rs guard.

  uv run tools/build_bananas_from_step.py [--tol-mm 0.5] [--ang-rad 0.3]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import tempfile
from pathlib import Path

import numpy as np
import trimesh
from build123d import export_stl, import_step

REPO = Path(__file__).resolve().parent.parent
STEP = REPO.parent.parent / "CAD_files" / "STEP_files_exported_from_VW" / "step_bananas_flat_2026-05-25.stp"
OUT_GLB = REPO / "crates/app/assets/bananas_from_step.glb"
CONTRACT = REPO / "crates/app/assets/frame_contract.json"
MM_TO_M = 1.0e-3
N_COILS = 10
IDENTITY_TOL_M = 0.02   # new node centroid must land within 20 mm of the same-named node


def reference_node_centroids() -> dict[str, np.ndarray]:
    """Identity reference for ``banana_coil_N`` <-> physical solid: the committed
    ``frame_contract.json`` per-node ``glb_bbox_m`` centroids — the SSOT for the
    ``body_to_simsopt_assignment``. Reproducible from committed artifacts (STEP +
    frame_contract.json); no dependency on a transient/Fusion backup GLB."""
    contract = json.loads(CONTRACT.read_text())
    out: dict[str, np.ndarray] = {}
    for node in contract["generated_glb"]["nodes"]:
        bb = node["glb_bbox_m"]
        out[node["node_name"]] = (np.array(bb["min"]) + np.array(bb["max"])) * 0.5
    return out


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tol-mm", type=float, default=0.5)
    parser.add_argument("--ang-rad", type=float, default=0.3)
    args = parser.parse_args()

    shape = import_step(str(STEP))
    solids = shape.solids()
    if len(solids) != N_COILS:
        raise SystemExit(f"expected {N_COILS} banana solids, got {len(solids)}")

    old_centroids = reference_node_centroids()
    if set(old_centroids) != {f"banana_coil_{i}" for i in range(1, N_COILS + 1)}:
        raise SystemExit(f"frame_contract banana node set unexpected: {sorted(old_centroids)}")

    # Tessellate each solid; assign to the nearest reference node centroid (bijective).
    meshes: dict[str, trimesh.Trimesh] = {}
    vols_cm3: dict[str, float] = {}
    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        assigned: dict[str, str] = {}
        records = []
        for i, solid in enumerate(solids):
            stl = tmp / f"coil_{i}.stl"
            export_stl(solid, str(stl), tolerance=args.tol_mm, angular_tolerance=args.ang_rad)
            m = trimesh.load(str(stl), force="mesh")
            m.apply_scale(MM_TO_M)
            c = m.bounds.mean(axis=0)
            # nearest unused old node
            best, bestd = None, 1e18
            for name, oc in old_centroids.items():
                if name in assigned.values():
                    continue
                d = float(np.linalg.norm(c - oc))
                if d < bestd:
                    best, bestd = name, d
            if bestd > IDENTITY_TOL_M:
                raise SystemExit(
                    f"solid {i} nearest reference node {best} is {bestd*1000:.1f} mm away "
                    f"(> {IDENTITY_TOL_M*1000:.0f} mm) — identity not preserved, refusing to write"
                )
            assigned[i] = best
            meshes[best] = m
            vols_cm3[best] = float(solid.volume) / 1000.0   # build123d mm^3 -> cm^3 (exact CAD volume)
            records.append((best, bestd, m))

    if len(set(assigned.values())) != N_COILS:
        raise SystemExit(f"assignment not bijective: {assigned}")

    # Emit nodes in numeric order 1..10 (ordered-name test).
    scene = trimesh.Scene()
    for i in range(1, N_COILS + 1):
        name = f"banana_coil_{i}"
        scene.add_geometry(meshes[name], node_name=name, geom_name=name)
    scene.export(str(OUT_GLB))

    # Verify order + counts on the written file.
    new = trimesh.load(OUT_GLB, force="scene")
    tris_total = sum(len(g.faces) for g in new.geometry.values())
    verts_total = sum(len(g.vertices) for g in new.geometry.values())
    for name, d, m in sorted(records, key=lambda r: int(r[0].rsplit("_", 1)[1])):
        b = m.bounds
        print(f"  {name:16s} tris={len(m.faces):>5d} span_m=({(b[1]-b[0])[0]:.3f},"
              f"{(b[1]-b[0])[1]:.3f},{(b[1]-b[0])[2]:.3f}) identity_shift={d*1000:.2f}mm")
    print(f"\nbananas_from_step.glb: {len(new.geometry)} nodes, "
          f"{tris_total} triangles, {verts_total} vertices (build123d, Fusion-free)")

    # --- keep frame_contract.json accurate (counts + provenance) ---
    contract = json.loads(CONTRACT.read_text())
    gg = contract["generated_glb"]
    gg["mesh_triangles_total"] = tris_total
    gg["mesh_nodes_total"] = verts_total
    gg["sha256"] = hashlib.sha256(OUT_GLB.read_bytes()).hexdigest()
    for node in gg["nodes"]:
        nm = node["node_name"]
        m = meshes[nm]
        b = m.bounds
        node["mesh_triangles"] = int(len(m.faces))
        node["mesh_nodes"] = int(len(m.vertices))
        node["glb_bbox_m"] = {"min": [float(v) for v in b[0]], "max": [float(v) for v in b[1]]}
        node["volume_cm3"] = round(vols_cm3[nm], 4)
        node.pop("fusion_bbox_cm", None)
        node.pop("fusion_body_name", None)
    contract["converter"]["runtime"] = (
        "in-repo build123d/OpenCASCADE (tools/build_bananas_from_step.py); "
        f"linear tol {args.tol_mm} mm / angular {args.ang_rad} rad; replaced the prior "
        "Autodesk Fusion MCP NormalQualityTriangleMesh export"
    )
    contract["converter"].pop("fusion_api_length_unit", None)
    contract["converter"]["tessellation_quality"] = (
        f"build123d export_stl tolerance={args.tol_mm} mm, angular={args.ang_rad} rad"
    )
    CONTRACT.write_text(json.dumps(contract, indent=2) + "\n")
    print(f"updated {CONTRACT.name}: mesh_triangles_total={tris_total}, mesh_nodes_total={verts_total}")
    print(f"\n>>> update interference.rs banana triangle guard to: {tris_total}")


if __name__ == "__main__":
    main()
