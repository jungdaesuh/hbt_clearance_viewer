# /// script
# requires-python = ">=3.10"
# dependencies = ["trimesh>=4", "numpy", "scipy"]
# ///
"""Export CAD-derived hardware SDF grids for banana-coil optimization.

The existing ``export_hardware_keepout.py`` point-cloud contract is left intact.
This tool emits ``hardware_sdf.json`` plus ``hardware_sdf.npz`` for the opt-in
SDF backend in simsopt-surrogate.  The SDF is optimizer proxy evidence only:
``hardware_contact_report`` remains the direct CAD oracle.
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
from pathlib import Path
from typing import Mapping, Sequence

import numpy as np

REPO = Path(__file__).resolve().parent.parent
GLB = REPO.parent.parent.parent / "CAD" / "banana_coils" / "hbt_assembly.glb"
STATIC_HARDWARE_KEYS_PATH = Path(__file__).resolve().parent / "static_hardware_keys.json"
SEED = 0

SDF_GROUPS: dict[str, tuple[str, ...]] = {
    "shells": ("shells",),
    "sensors": ("sensors_PA", "sensors_TA"),
    "solenoid": ("mounts_HFS_sol", "mounts_LFS_sol"),
    "remc": ("remc_end_flange", "remc_mid_chamber", "remc_shaft_collars"),
    "limiter": ("limiter_sections",),
    "quartz-spools-generic": ("quartz_spools_generic",),
    "quartz-spools-thick": ("quartz_spools_thick",),
}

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


def sample_cloud(mesh, spacing_m: float) -> np.ndarray:
    import trimesh

    count = max(int(math.ceil(mesh.area / spacing_m**2)), 100)
    samples, _ = trimesh.sample.sample_surface(mesh, count, seed=SEED)
    return np.vstack([np.asarray(samples), np.asarray(mesh.vertices)])


def group_mesh(meshes: Mapping[str, object], nodes: Sequence[str]):
    import trimesh

    missing = [node for node in nodes if node not in meshes]
    if missing:
        raise ValueError(f"GLB nodes not found: {missing}; available: {sorted(meshes)}")
    return trimesh.util.concatenate([meshes[node] for node in nodes])


def unsigned_distance_grid(
    mesh,
    *,
    spacing_m: float,
    narrow_band_m: float,
    max_cells: int,
) -> tuple[np.ndarray, np.ndarray]:
    from scipy.spatial import cKDTree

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

    surface_points = sample_cloud(mesh, spacing_m * 0.5)
    tree = cKDTree(surface_points)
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
        distances, _ = tree.query(query_points)
        grid[i, :, :] = distances.reshape((shape[1], shape[2]))
    return grid, origin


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
    effective_margin_m: float,
    exporter_commit: str,
) -> dict[str, object]:
    represented_groups = [str(group["label"]) for group in groups]
    validate_static_hardware_coverage(
        represented_groups=represented_groups,
        documented_gate_only=DOCUMENTED_GATE_ONLY,
        covered_by_other_in_loop=COVERED_BY_OTHER_IN_LOOP,
        static_hardware_keys=static_hardware_keys,
    )
    return {
        "schema_version": 1,
        "kind": "hardware_sdf",
        "frame": "machine_metres_zup",
        "units": "m",
        "data_file": str(data_file),
        "data_sha256": data_sha256,
        "spacing_m": spacing_m,
        "narrow_band_m": narrow_band_m,
        "effective_margin_m": effective_margin_m,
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


def export_hardware_sdf(args: argparse.Namespace) -> None:
    import trimesh

    spacing_m = args.spacing_mm / 1000.0
    narrow_band_m = args.narrow_band_mm / 1000.0
    effective_margin_m = args.effective_margin_mm / 1000.0
    if spacing_m <= 0.0:
        raise ValueError("--spacing-mm must be positive")
    if narrow_band_m <= 0.0:
        raise ValueError("--narrow-band-mm must be positive")
    if effective_margin_m <= 0.0:
        raise ValueError("--effective-margin-mm must be positive")

    scene = trimesh.load(args.glb, force="scene")
    meshes = world_meshes(scene)
    fields: dict[str, np.ndarray] = {}
    group_specs = []
    for label, nodes in SDF_GROUPS.items():
        mesh = group_mesh(meshes, nodes)
        grid, origin = unsigned_distance_grid(
            mesh,
            spacing_m=spacing_m,
            narrow_band_m=narrow_band_m,
            max_cells=args.max_cells_per_group,
        )
        key = field_key(label)
        fields[key] = grid
        group_specs.append(
            {
                "label": label,
                "field_key": key,
                "nodes": list(nodes),
                "origin_m": [float(v) for v in origin],
                "spacing_m": spacing_m,
                "shape": list(grid.shape),
                "sign_method": "unsigned_conservative",
                "effective_margin_m": effective_margin_m,
                "mesh_quality": {
                    "watertight": bool(getattr(mesh, "is_watertight", False)),
                    "triangle_count": int(len(mesh.faces)),
                    "bounds_m": np.asarray(mesh.bounds, dtype=float).tolist(),
                },
            }
        )
        print(
            f"{label:23s} grid={grid.shape} spacing={args.spacing_mm:.3g} mm "
            f"origin={[round(float(v), 5) for v in origin]}"
        )

    args.out_data.parent.mkdir(parents=True, exist_ok=True)
    args.out_manifest.parent.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(args.out_data, **fields)
    manifest = build_manifest(
        data_file=Path(os.path.relpath(args.out_data, args.out_manifest.parent)),
        data_sha256=sha256_file(args.out_data),
        glb_path=args.glb,
        glb_sha256=sha256_file(args.glb),
        groups=group_specs,
        static_hardware_keys=load_static_hardware_keys(args.static_hardware_keys),
        spacing_m=spacing_m,
        narrow_band_m=narrow_band_m,
        effective_margin_m=effective_margin_m,
        exporter_commit=source_commit(REPO),
    )
    args.out_manifest.write_text(json.dumps(manifest, indent=2, sort_keys=True))
    print(f"wrote {args.out_manifest}")
    print(f"wrote {args.out_data}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--glb", type=Path, default=GLB)
    parser.add_argument(
        "--static-hardware-keys",
        type=Path,
        default=STATIC_HARDWARE_KEYS_PATH,
    )
    parser.add_argument("--spacing-mm", type=float, default=4.0)
    parser.add_argument("--narrow-band-mm", type=float, default=35.0)
    parser.add_argument("--effective-margin-mm", type=float, default=8.0)
    parser.add_argument("--max-cells-per-group", type=int, default=8_000_000)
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
    export_hardware_sdf(parser.parse_args())


if __name__ == "__main__":
    main()
