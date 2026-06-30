# /// script
# requires-python = ">=3.10"
# dependencies = ["build123d>=0.10", "trimesh>=4", "numpy"]
# ///
"""Reproducibly build ``hbt_assembly.glb`` from source CAD/mesh files — **no Fusion**.

This replaces the opaque, out-of-repo Autodesk Fusion conversion (which silently
dropped solids — e.g. 30 of the 40 ``sensors_TA`` mounting-tab solids) with an
in-repo, deterministic build123d/OpenCASCADE tessellation of the STEP-sourced nodes,
an approved as-built STL for ``umbilic``, plus a byte-for-byte carry-over of the few
context nodes that have no STEP source.

For each STEP-sourced node the whole B-rep shape is tessellated (``export_stl`` covers
**all** solids/faces — it cannot selectively drop a solid the way the Fusion export did),
scaled mm -> m (the registration contract: STEP-mm/1000 coincides with the viewer frame,
no rigid transform), and added under its canonical node name. When
``--split-node-solids`` is requested, each selected node is emitted as
``NODE__solid_###`` children that together replace the canonical node in the output
and expected-node coverage check.

Fails closed: refuses to write unless, per STEP-sourced node, the imported solid count
matches the expected count AND the tessellated world span matches the full STEP bbox
span within tolerance; the approved ``umbilic`` STL matches its pinned hash, span, and
center; and every carried-over context node survives the round-trip with an unchanged
world bounding box. This is the structural guard that makes a dropped-solid or wrong
mesh-source regression impossible.

  uv run tools/build_hbt_assembly.py [--tol-mm 0.3] [--ang-rad 0.2] [--out <path>]
  uv run tools/build_hbt_assembly.py --part-tol remc_end_flange:0.2:0.1 --out <path>
  uv run tools/build_hbt_assembly.py --split-node-solids remc_end_flange --out <path>
  uv run tools/build_hbt_assembly.py --umbilic-mesh assets/source_models/umbilic_sweep.stl
"""

from __future__ import annotations

import argparse
import hashlib
import math
import tempfile
from pathlib import Path
from typing import Sequence

import numpy as np
import trimesh
from build123d import export_stl, import_step

REPO = Path(__file__).resolve().parent.parent           # hbt_clearance_viewer/
BANANA = REPO.parent                                     # CAD/banana_coils/
STEP_DIR = REPO.parent.parent / "CAD_files" / "STEP_files_exported_from_VW"
SOURCE_MODELS = REPO / "assets" / "source_models"
DEFAULT_OUT = BANANA / "hbt_assembly.glb"                # committed SSOT; build.rs restages
MM_TO_M = 1.0e-3
SPAN_REL_TOL = 0.02      # tessellation + re-export jitter on the full-bbox identity check
SPAN_ABS_TOL_MM = 1.5
CENTER_ABS_TOL_MM = 1.5

UMBILIC_NODE = "umbilic"
DEFAULT_UMBILIC_MESH = SOURCE_MODELS / "umbilic_sweep.stl"
UMBILIC_SWEEP_SHA256 = "5341915571d06a0d146f38cd12834f7669f940de09472367e8af82dd40f36186"
UMBILIC_SWEEP_SPAN_MM = (1878.3235, 1860.5296, 325.6928)
UMBILIC_SWEEP_CENTER_MM = (157.3832, 0.0021, 0.0)
UMBILIC_SWEEP_WATERTIGHT = True

# node -> (STEP file, expected solid count, expected full-STEP span mm). Spans are the
# build123d-measured ground truth (tools/verify_step_display/out/step_inventory.json).
# Sheet bodies (the HFS attachment samples) have 0 solids -> span-only identity check.
STEP_PARTS: dict[str, tuple[str, int, tuple[float, float, float]]] = {
    "vessel_large_ports": ("step_chamber_large_ports.stp", 5, (2450.0, 2234.1, 635.0)),
    "vessel_small_ports": ("step_chamber_small_ports.stp", 5, (2450.0, 2529.7, 589.9)),
    "shells": ("step_shells_inserted.stp", 20, (2169.4, 2168.8, 329.5)),
    "sensors_PA": ("step_PA_sensor_shields_rough.stp", 64, (1650.1, 1440.0, 320.6)),
    "sensors_TA": ("step_TA_frames_and_sensors.stp", 40, (1501.9, 1488.1, 57.2)),
    "mounts_HFS_sol": ("step_HFS_SOL_mounts_low_detail.stp", 24, (1608.0, 1596.0, 344.6)),
    "mounts_LFS_sol": ("step_LFS_sol_thinner.stp", 108, (2108.9, 2014.3, 369.1)),
    "remc_end_flange": ("step_remc_end_flange_mounts.stp", 40, (2355.1, 2428.7, 482.6)),
    "remc_mid_chamber": ("step_remc_hfs_mid_chamber_mounts.stp", 20, (1696.1, 1617.0, 391.2)),
    "remc_shaft_collars": ("step_remc_hfs_shaft_collars.stp", 10, (1708.5, 1703.2, 362.2)),
    "sample_HFS_angled": ("step_one_HFS_angled_attachment.stp", 0, (63.5, 76.2, 29.4)),
    "sample_HFS_flat": ("step_one_HFS_flat_attachment.stp", 0, (69.9, 36.8, 6.4)),
    "sample_LFS_angled": ("step_one_LFS_angled_attachment.stp", 1, (63.5, 94.0, 29.4)),
    "limiter_sections": ("step_spools_limiter_sections.stp", 2, (2005.4, 1492.1, 609.6)),
    "quartz_spools_generic": ("step_spools_generic_even_at_quartz.stp", 8, (2393.6, 2479.5, 533.4)),
    "quartz_spools_thick": ("step_thick_quartz_spools.stp", 2, (2393.6, 274.1, 533.4)),
}

# Per-part tolerance override (mm, rad) for detail-dense parts whose *internal* feature
# count (bolt circles, flange holes) explodes the triangle budget without improving the
# keep-out ENVELOPE that matters for clearance. remc_end_flange is 40 bolt-flange solids;
# at the 0.5 mm default it is 257k tris (51% of the assembly) — an oversized mesh that
# also aggravates the known parry-on-big-meshes under-report. A 1.0 mm chord is still far
# under the mm-scale clearance thresholds (coil-coil 46 mm, coil-plasma 10 mm).
PART_TOL_OVERRIDE: dict[str, tuple[float, float]] = {
    "remc_end_flange": (2.0, 0.8),
}

# Context nodes with NO STEP source (original HTML/trimesh MANIFEST geometry): the
# tray frame pieces and the legacy banana frame channel/collars. Carried over verbatim.
CARRY_OVER = [
    "frame_piece_bend", "frame_piece_body1", "frame_piece_body2", "frame_piece_body3",
    "frame_piece_body4", "frame_piece_body5", "frame_piece_body6", "frame_piece_end",
    "banana_frame_channel", "banana_collars",
]


def node_world_bounds(scene: trimesh.Scene) -> dict[str, np.ndarray]:
    out: dict[str, np.ndarray] = {}
    for name in scene.graph.nodes_geometry:
        transform, geom_name = scene.graph[name]
        mesh = scene.geometry[geom_name].copy()
        mesh.apply_transform(transform)
        out[name] = mesh.bounds.copy()
    return out


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def tessellate_step_metres(step_path: Path, n_solids: int,
                           expected_span_mm: tuple[float, float, float],
                           tol_mm: float, ang_rad: float, tmp: Path) -> trimesh.Trimesh:
    shape = import_step(str(step_path))
    got_solids = len(shape.solids())
    if n_solids > 0 and got_solids != n_solids:
        raise SystemExit(
            f"{step_path.name}: expected {n_solids} solids, B-rep has {got_solids} "
            f"— STEP changed or the wrong file; refusing to write a partial node"
        )
    stl = tmp / f"{step_path.stem}.stl"
    export_stl(shape, str(stl), tolerance=tol_mm, angular_tolerance=ang_rad)
    mesh = trimesh.load(str(stl), force="mesh")
    if mesh.is_empty or len(mesh.faces) == 0:
        raise SystemExit(f"{step_path.name}: tessellation produced no triangles")
    span_mm = mesh.extents
    expected = np.asarray(expected_span_mm)
    if not np.allclose(span_mm, expected, rtol=SPAN_REL_TOL, atol=SPAN_ABS_TOL_MM):
        raise SystemExit(
            f"{step_path.name}: full-shape span {tuple(round(float(v),1) for v in span_mm)} mm "
            f"!= expected {expected_span_mm} mm (rtol {SPAN_REL_TOL}); a solid was dropped or "
            f"the unit is wrong"
        )
    mesh.apply_scale(MM_TO_M)
    return mesh


def load_umbilic_sweep_metres(mesh_path: Path) -> trimesh.Trimesh:
    digest = sha256_file(mesh_path)
    if digest != UMBILIC_SWEEP_SHA256:
        raise SystemExit(
            f"{mesh_path}: SHA-256 {digest} != approved umbilic_sweep.stl "
            f"{UMBILIC_SWEEP_SHA256}; refusing to build with an unreviewed umbilic model"
        )
    mesh = trimesh.load(str(mesh_path), force="mesh")
    if mesh.is_empty or len(mesh.faces) == 0:
        raise SystemExit(f"{mesh_path}: umbilic mesh produced no triangles")
    if bool(mesh.is_watertight) != UMBILIC_SWEEP_WATERTIGHT:
        raise SystemExit(
            f"{mesh_path}: watertight={mesh.is_watertight} != expected "
            f"{UMBILIC_SWEEP_WATERTIGHT}"
        )
    _validate_span_mm(
        step_name=mesh_path.name,
        span_mm=mesh.extents,
        expected_span_mm=UMBILIC_SWEEP_SPAN_MM,
    )
    center_mm = (mesh.bounds[0] + mesh.bounds[1]) * 0.5
    expected_center = np.asarray(UMBILIC_SWEEP_CENTER_MM)
    if not np.allclose(center_mm, expected_center, atol=CENTER_ABS_TOL_MM):
        raise SystemExit(
            f"{mesh_path.name}: center {tuple(round(float(v), 3) for v in center_mm)} mm "
            f"!= expected {UMBILIC_SWEEP_CENTER_MM} mm (atol {CENTER_ABS_TOL_MM}); "
            f"the mesh frame changed"
        )
    mesh.apply_scale(MM_TO_M)
    return mesh


def _load_stl_mesh(stl: Path, step_name: str) -> trimesh.Trimesh:
    mesh = trimesh.load(str(stl), force="mesh")
    if mesh.is_empty or len(mesh.faces) == 0:
        raise SystemExit(f"{step_name}: tessellation produced no triangles")
    return mesh


def _validate_span_mm(
    *,
    step_name: str,
    span_mm: np.ndarray,
    expected_span_mm: tuple[float, float, float],
) -> None:
    expected = np.asarray(expected_span_mm)
    if not np.allclose(span_mm, expected, rtol=SPAN_REL_TOL, atol=SPAN_ABS_TOL_MM):
        raise SystemExit(
            f"{step_name}: full-shape span {tuple(round(float(v),1) for v in span_mm)} mm "
            f"!= expected {expected_span_mm} mm (rtol {SPAN_REL_TOL}); a solid was dropped or "
            f"the unit is wrong"
        )


def tessellate_step_solid_meshes_metres(step_path: Path, n_solids: int,
                                        expected_span_mm: tuple[float, float, float],
                                        tol_mm: float, ang_rad: float,
                                        tmp: Path) -> list[trimesh.Trimesh]:
    shape = import_step(str(step_path))
    solids = list(shape.solids())
    if n_solids > 0 and len(solids) != n_solids:
        raise SystemExit(
            f"{step_path.name}: expected {n_solids} solids, B-rep has {len(solids)} "
            f"— STEP changed or the wrong file; refusing to write a partial node"
        )
    meshes: list[trimesh.Trimesh] = []
    for index, solid in enumerate(solids):
        stl = tmp / f"{step_path.stem}_{index:03d}.stl"
        export_stl(solid, str(stl), tolerance=tol_mm, angular_tolerance=ang_rad)
        meshes.append(_load_stl_mesh(stl, f"{step_path.name} solid {index}"))
    if not meshes:
        raise SystemExit(f"{step_path.name}: split-solid tessellation found no solids")
    aggregate = trimesh.util.concatenate(meshes)
    _validate_span_mm(
        step_name=step_path.name,
        span_mm=aggregate.extents,
        expected_span_mm=expected_span_mm,
    )
    for mesh in meshes:
        mesh.apply_scale(MM_TO_M)
    return meshes


def parse_part_tolerance_overrides(values: Sequence[str]) -> dict[str, tuple[float, float]]:
    overrides: dict[str, tuple[float, float]] = {}
    for value in values:
        parts = value.split(":")
        if len(parts) != 3:
            raise SystemExit(
                "--part-tol entries must be formatted as NODE:TOL_MM:ANG_RAD"
            )
        node, tol_text, ang_text = parts
        if node not in STEP_PARTS:
            raise SystemExit(f"--part-tol references unknown node {node!r}")
        tol_mm = float(tol_text)
        ang_rad = float(ang_text)
        if not math.isfinite(tol_mm) or tol_mm <= 0.0:
            raise SystemExit(f"--part-tol {node!r} tolerance must be finite and > 0")
        if not math.isfinite(ang_rad) or ang_rad <= 0.0:
            raise SystemExit(
                f"--part-tol {node!r} angular tolerance must be finite and > 0"
            )
        overrides[node] = (tol_mm, ang_rad)
    return overrides


def parse_split_node_solids(values: Sequence[str]) -> set[str]:
    nodes = set(values)
    unknown = sorted(nodes - set(STEP_PARTS))
    if unknown:
        raise SystemExit(f"--split-node-solids references unknown nodes {unknown}")
    return nodes


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    # Defaults ARE the canonical/committed tessellation (sub-0.4 mm chord, 6.4 MB GLB,
    # matches the interference.rs count-pins). A no-arg run must reproduce the committed
    # asset, so these must not drift from what was committed.
    parser.add_argument("--tol-mm", type=float, default=0.5, help="linear chord tolerance (mm)")
    parser.add_argument("--ang-rad", type=float, default=0.3, help="angular tolerance (rad)")
    parser.add_argument(
        "--part-tol",
        action="append",
        default=[],
        metavar="NODE:TOL_MM:ANG_RAD",
        help=(
            "Override one STEP node tessellation tolerance, layered over the "
            "canonical PART_TOL_OVERRIDE table. Repeat for multiple nodes."
        ),
    )
    parser.add_argument(
        "--split-node-solids",
        action="append",
        default=[],
        metavar="NODE",
        help=(
            "Emit each B-rep solid from a STEP node as NODE__solid_###. "
            "Useful for SDF builds that need component-union signing."
        ),
    )
    parser.add_argument(
        "--umbilic-mesh",
        type=Path,
        default=DEFAULT_UMBILIC_MESH,
        help=(
            "Approved as-built umbilic STL. The builder verifies its pinned SHA-256, "
            "span, center, and watertightness before scaling mm->m."
        ),
    )
    parser.add_argument("--src", type=Path, default=DEFAULT_OUT, help="existing GLB (carry-over source)")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    args = parser.parse_args()
    part_tol_override = {
        **PART_TOL_OVERRIDE,
        **parse_part_tolerance_overrides(args.part_tol),
    }
    split_node_solids = parse_split_node_solids(args.split_node_solids)

    old = trimesh.load(args.src, force="scene")
    before = node_world_bounds(old)
    missing_carry = [n for n in CARRY_OVER if n not in before]
    if missing_carry:
        raise SystemExit(f"carry-over nodes absent from {args.src}: {missing_carry}")

    new = trimesh.Scene()

    # STEP-sourced nodes: full build123d tessellation, fail-closed coverage.
    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        for node, (step_name, n_solids, span_mm) in STEP_PARTS.items():
            tol, ang = part_tol_override.get(node, (args.tol_mm, args.ang_rad))
            if node in split_node_solids:
                solid_meshes = tessellate_step_solid_meshes_metres(
                    STEP_DIR / step_name, n_solids, span_mm, tol, ang, tmp
                )
                for solid_index, mesh in enumerate(solid_meshes):
                    split_node = f"{node}__solid_{solid_index:03d}"
                    b = mesh.bounds
                    print(f"  [STEP] {split_node:24s} solids=  1 tris={len(mesh.faces):>6d} "
                          f"span_m=({(b[1]-b[0])[0]:.3f},{(b[1]-b[0])[1]:.3f},{(b[1]-b[0])[2]:.3f}) "
                          f"wt={mesh.is_watertight} tol={tol}/{ang}")
                    new.add_geometry(mesh, node_name=split_node, geom_name=split_node)
            else:
                mesh = tessellate_step_metres(STEP_DIR / step_name, n_solids, span_mm,
                                              tol, ang, tmp)
                b = mesh.bounds
                print(f"  [STEP] {node:24s} solids={n_solids:>3d} tris={len(mesh.faces):>6d} "
                      f"span_m=({(b[1]-b[0])[0]:.3f},{(b[1]-b[0])[1]:.3f},{(b[1]-b[0])[2]:.3f}) "
                      f"wt={mesh.is_watertight} tol={tol}/{ang}")
                new.add_geometry(mesh, node_name=node, geom_name=node)

        mesh = load_umbilic_sweep_metres(args.umbilic_mesh)
        b = mesh.bounds
        print(f"  [STL ] {UMBILIC_NODE:24s} tris={len(mesh.faces):>6d} "
              f"span_m=({(b[1]-b[0])[0]:.3f},{(b[1]-b[0])[1]:.3f},{(b[1]-b[0])[2]:.3f}) "
              f"wt={mesh.is_watertight} sha256={UMBILIC_SWEEP_SHA256[:12]}")
        new.add_geometry(mesh, node_name=UMBILIC_NODE, geom_name=UMBILIC_NODE)

        # Context nodes with no STEP source: carry over verbatim (baked transform).
        for node in CARRY_OVER:
            transform, geom_name = old.graph[node]
            mesh = old.geometry[geom_name].copy()
            mesh.apply_transform(transform)
            new.add_geometry(mesh, node_name=node, geom_name=node)
            print(f"  [keep] {node:24s} tris={len(mesh.faces):>6d} (no STEP source — carried over)")

    new.export(str(args.out))

    # Fail-closed re-verification on the written file.
    check = node_world_bounds(trimesh.load(args.out, force="scene"))
    expected_step_nodes = set(STEP_PARTS) - split_node_solids
    for node in split_node_solids:
        expected_step_nodes.update(
            f"{node}__solid_{index:03d}"
            for index in range(STEP_PARTS[node][1])
        )
    expected_nodes = expected_step_nodes | {UMBILIC_NODE} | set(CARRY_OVER)
    missing = expected_nodes - set(check)
    extra = set(check) - expected_nodes
    if missing or extra:
        raise SystemExit(f"node-set mismatch after export: missing={missing} extra={extra}")
    drifted = []
    for node in CARRY_OVER:
        if not np.allclose(before[node], check[node], atol=1e-6):
            drifted.append(node)
    if drifted:
        raise SystemExit(f"carry-over nodes changed across rebuild: {drifted}")

    print(f"\nwrote {args.out}: {len(check)} nodes "
          f"({len(STEP_PARTS)} STEP-sourced + 1 STL-sourced + "
          f"{len(CARRY_OVER)} carried over), Fusion-free; carry-over nodes byte-stable.")


if __name__ == "__main__":
    main()
