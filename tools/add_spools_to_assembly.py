# /// script
# requires-python = ">=3.10"
# dependencies = ["build123d>=0.7", "trimesh>=4", "numpy"]
# ///
"""Add the spool / quartz-spool / limiter hardware nodes to ``hbt_assembly.glb``.

The committed ``hbt_assembly.glb`` is a trimesh-built scene whose named nodes (in
metres, machine Z-up frame) are harvested by the viewer per
``crates/core/src/hardware_targets.rs``. This tool appends three nodes from the
Vectorworks STEP exports under ``CAD/CAD_files/STEP_files_exported_from_VW/`` so the
parts render AND are scanned for coil clearance (they are registered as
``HardwareGroup::STATIC_HARDWARE`` contact targets, unlike the display-only umbilic).

Unlike ``add_umbilic_to_assembly.py`` (which spliced an externally-tessellated STL),
this tool tessellates the STEP B-reps itself via build123d's OCC kernel — so it is
fully reproducible from the committed STEP files, no Fusion/FreeCAD round-trip. The
STEP solids are closed B-reps in millimetres; build123d tessellates each to a
watertight triangle mesh (required by the parry swept-solid interference engine),
and this tool scales mm -> m and splices it in.

Re-run after changing the STEP exports:

  uv run tools/add_spools_to_assembly.py [--glb ../hbt_assembly.glb] [--out <path>]

Fails closed: every pre-existing node must survive the round-trip with an unchanged
world bounding box, each new node must be watertight, and each new node's span must
match the expected STEP span (mm) within tolerance, or the tool refuses to write.
"""

from __future__ import annotations

import argparse
import tempfile
from pathlib import Path

import numpy as np
import trimesh
from build123d import export_stl, import_step

REPO = Path(__file__).resolve().parent.parent
# The assembly GLB lives beside the viewer crate, in CAD/banana_coils/.
DEFAULT_GLB = REPO.parent / "hbt_assembly.glb"
STEP_DIR = REPO.parent.parent / "CAD_files" / "STEP_files_exported_from_VW"
MM_TO_M = 1.0e-3
# build123d tessellation tolerances (mm / rad): fine enough for mm-scale clearance,
# coarse enough to keep the committed GLB small (a few k tris/part).
LINEAR_TOL_MM = 0.5
ANGULAR_TOL_RAD = 0.3

# (glb node name, STEP filename, expected world span in mm) — the span is a
# fail-closed unit/identity check so a wrong or re-exported STEP can't silently
# splice geometry at the wrong scale. Spans verified 2026-06-11 from the STEP B-reps.
PARTS: tuple[tuple[str, str, tuple[float, float, float]], ...] = (
    ("limiter_sections", "step_spools_limiter_sections.stp", (2005.0, 1492.0, 610.0)),
    ("quartz_spools_generic", "step_spools_generic_even_at_quartz.stp", (2393.0, 2479.0, 533.0)),
    ("quartz_spools_thick", "step_thick_quartz_spools.stp", (2393.0, 274.0, 533.0)),
)
# Fractional tolerance on the expected span (tessellation + re-export jitter).
SPAN_REL_TOL = 0.02


def node_world_bounds(scene: trimesh.Scene) -> dict[str, np.ndarray]:
    out: dict[str, np.ndarray] = {}
    for name in scene.graph.nodes_geometry:
        transform, geom_name = scene.graph[name]
        mesh = scene.geometry[geom_name].copy()
        mesh.apply_transform(transform)
        out[name] = mesh.bounds.copy()
    return out


def tessellate_step_metres(step_path: Path, expected_span_mm: tuple[float, float, float],
                           tmp: Path) -> trimesh.Trimesh:
    """STEP B-rep -> watertight ``trimesh`` in metres (machine Z-up frame)."""
    part = import_step(str(step_path))
    stl = tmp / f"{step_path.stem}.stl"
    export_stl(part, str(stl), tolerance=LINEAR_TOL_MM, angular_tolerance=ANGULAR_TOL_RAD)
    mesh = trimesh.load(str(stl), force="mesh")
    if not mesh.is_watertight:
        raise SystemExit(
            f"{step_path.name}: tessellated mesh is NOT watertight — the swept-solid "
            f"contact scan needs closed surfaces; tighten the tolerance or fix the STEP"
        )
    span_mm = mesh.extents  # still mm (scale applied below)
    expected = np.asarray(expected_span_mm)
    if not np.allclose(span_mm, expected, rtol=SPAN_REL_TOL, atol=1.0):
        raise SystemExit(
            f"{step_path.name}: span {tuple(round(float(v),1) for v in span_mm)} mm does not "
            f"match expected {expected_span_mm} mm (rtol {SPAN_REL_TOL}); wrong STEP or unit"
        )
    mesh.apply_scale(MM_TO_M)
    return mesh


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--glb", type=Path, default=DEFAULT_GLB)
    parser.add_argument("--out", type=Path, default=None, help="output GLB (default: in place)")
    args = parser.parse_args()
    out = args.out or args.glb

    scene = trimesh.load(args.glb, force="scene")
    before = node_world_bounds(scene)

    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        for node, step_name, expected_span_mm in PARTS:
            if node in before:
                raise SystemExit(f"node '{node}' already present in {args.glb}")
            mesh = tessellate_step_metres(STEP_DIR / step_name, expected_span_mm, tmp)
            b = mesh.bounds
            print(
                f"{node}: tris={len(mesh.faces)} watertight={mesh.is_watertight} "
                f"span_m=({(b[1]-b[0])[0]:.3f},{(b[1]-b[0])[1]:.3f},{(b[1]-b[0])[2]:.3f}) "
                f"center_m=({(b[1]+b[0])[0]/2:.3f},{(b[1]+b[0])[1]/2:.3f},{(b[1]+b[0])[2]/2:.3f})"
            )
            scene.add_geometry(mesh, node_name=node, geom_name=node)

    # Fail-closed: re-load the exported scene and prove no pre-existing node moved and
    # every new node landed.
    scene.export(str(out))
    check = node_world_bounds(trimesh.load(out, force="scene"))
    new_nodes = [node for node, _, _ in PARTS]
    missing = [n for n in new_nodes if n not in check]
    if missing:
        raise SystemExit(f"export dropped new nodes: {missing}")
    drifted = []
    for name, bounds in before.items():
        if name not in check:
            drifted.append((name, "DROPPED"))
        elif not np.allclose(bounds, check[name], atol=1e-6):
            drifted.append((name, "MOVED"))
    if drifted:
        raise SystemExit(f"round-trip changed existing nodes: {drifted}")

    print(f"wrote {out}: {len(before)} -> {len(check)} nodes (+{len(new_nodes)}), originals preserved")


if __name__ == "__main__":
    main()
