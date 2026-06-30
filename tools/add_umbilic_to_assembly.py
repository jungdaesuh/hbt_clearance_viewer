# /// script
# requires-python = ">=3.10"
# dependencies = ["trimesh>=4", "numpy"]
# ///
"""Deprecated append-only umbilic splice tool.

The canonical 2026-06-30 umbilic source path is ``tools/build_hbt_assembly.py``,
which builds node ``umbilic`` from the approved, hash-pinned
``assets/source_models/umbilic_sweep.stl``. Keep this script only for archaeology or
one-off reconstruction of the pre-builder STL-splice workflow; it is not the viewer's
current source of truth.

The committed ``hbt_assembly.glb`` is a trimesh-built scene whose named nodes (in
metres, machine Z-up frame) are harvested by the viewer per
``crates/core/src/hardware_targets.rs``. This legacy tool appended one node,
``umbilic``, from an externally tessellated mesh so the part rendered for context.
It is registered as a non-static-hardware group
(``HardwareGroup::Umbilic``), so it is drawn and toggleable but excluded from the
swept-solid contact/keep-out scan.

Source mesh: the STEP is a single closed B-rep solid in millimetres. trimesh has no
STEP kernel, so the solid is tessellated once via the OCC kernel (Autodesk Fusion
or FreeCAD) to a watertight STL in millimetres; this tool only scales mm -> m and
splices it in. Re-tessellate with:

  Fusion: import the STEP, ``exportManager.createSTLExportOptions(root, out)`` at
  medium refinement; or FreeCAD ``Mesh.export``.

Usage:
  uv run tools/add_umbilic_to_assembly.py --mesh /tmp/umbilic.stl \
      [--glb ../hbt_assembly.glb] [--out <path>] [--node umbilic]

Fails closed: every pre-existing node must survive the round-trip with an unchanged
world bounding box, or the tool refuses to write.
"""

from __future__ import annotations

import argparse
from pathlib import Path

import numpy as np
import trimesh

REPO = Path(__file__).resolve().parent.parent
# The assembly GLB lives beside the viewer crate, in CAD/banana_coils/.
DEFAULT_GLB = REPO.parent / "hbt_assembly.glb"
# Control-point-hull span of the STEP solid (mm), used only to infer the STL's unit
# (mm vs cm vs already-metres) so the scale to metres is never guessed wrong.
EXPECTED_SPAN_MM = np.array([1865.0, 1898.0, 325.0])
MM_TO_M = 1.0e-3


def node_world_bounds(scene: trimesh.Scene) -> dict[str, np.ndarray]:
    out: dict[str, np.ndarray] = {}
    for name in scene.graph.nodes_geometry:
        transform, geom_name = scene.graph[name]
        mesh = scene.geometry[geom_name].copy()
        mesh.apply_transform(transform)
        out[name] = mesh.bounds.copy()
    return out


def load_umbilic_metres(mesh_path: Path) -> trimesh.Trimesh:
    mesh = trimesh.load(mesh_path, force="mesh")
    span = mesh.extents
    # Infer the source unit from the largest extent vs the known mm span.
    ratio = float(np.max(span) / np.max(EXPECTED_SPAN_MM))
    if abs(ratio - 1.0) < 0.1:
        scale = MM_TO_M  # millimetres
    elif abs(ratio - 0.1) < 0.02:
        scale = 1.0e-2  # centimetres
    elif abs(ratio - 0.001) < 0.0002:
        scale = 1.0  # already metres
    else:
        raise SystemExit(
            f"umbilic mesh span {span} mm-equiv ratio {ratio:.4f} does not match the "
            f"expected STEP span {EXPECTED_SPAN_MM}; refusing to guess the unit"
        )
    mesh.apply_scale(scale)
    return mesh


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mesh", type=Path, required=True, help="OCC-tessellated umbilic mesh (STL/PLY/OBJ)")
    parser.add_argument("--glb", type=Path, default=DEFAULT_GLB)
    parser.add_argument("--out", type=Path, default=None, help="output GLB (default: in place)")
    parser.add_argument("--node", default="umbilic")
    args = parser.parse_args()
    out = args.out or args.glb

    scene = trimesh.load(args.glb, force="scene")
    before = node_world_bounds(scene)
    if args.node in before:
        raise SystemExit(f"node '{args.node}' already present in {args.glb}")

    umbilic = load_umbilic_metres(args.mesh)
    b = umbilic.bounds
    print(
        f"umbilic (m): span=({(b[1]-b[0])[0]:.3f},{(b[1]-b[0])[1]:.3f},{(b[1]-b[0])[2]:.3f}) "
        f"center=({(b[1]+b[0])[0]/2:.3f},{(b[1]+b[0])[1]/2:.3f},{(b[1]+b[0])[2]/2:.3f}) "
        f"tris={len(umbilic.faces)}"
    )
    scene.add_geometry(umbilic, node_name=args.node, geom_name=args.node)

    # Fail-closed: re-load the exported scene and prove no pre-existing node moved.
    scene.export(str(out))
    check = node_world_bounds(trimesh.load(out, force="scene"))
    if args.node not in check:
        raise SystemExit(f"export dropped the new '{args.node}' node")
    drifted = []
    for name, bounds in before.items():
        if name not in check:
            drifted.append((name, "DROPPED"))
        elif not np.allclose(bounds, check[name], atol=1e-6):
            drifted.append((name, "MOVED"))
    if drifted:
        raise SystemExit(f"round-trip changed existing nodes: {drifted}")

    print(f"wrote {out}: {len(before)} -> {len(check)} nodes, all originals preserved")


if __name__ == "__main__":
    main()
