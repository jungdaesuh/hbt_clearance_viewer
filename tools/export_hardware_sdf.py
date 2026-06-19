# /// script
# requires-python = ">=3.10"
# dependencies = ["trimesh>=4", "numpy", "rtree"]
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
from pathlib import Path
from typing import Mapping, Sequence

import numpy as np

REPO = Path(__file__).resolve().parent.parent
GLB = REPO.parent.parent.parent / "CAD" / "banana_coils" / "hbt_assembly.glb"
STATIC_HARDWARE_KEYS_PATH = Path(__file__).resolve().parent / "static_hardware_keys.json"
SEED = 0
SIGN_METHOD = "watertight_contains_trimesh_nearest"
SPARSE_NARROW_BAND_SHELL_STORAGE_KIND = "sparse_narrow_band_shell"
ERROR_BUDGET_COMPONENT_KEYS = (
    "e_sweep_sample_m",
    "e_grid_m",
    "e_sign_m",
    "e_mesh_m",
    "e_oracle_mapping_m",
)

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


def group_mesh(meshes: Mapping[str, object], nodes: Sequence[str]):
    import trimesh

    missing = [node for node in nodes if node not in meshes]
    if missing:
        raise ValueError(f"GLB nodes not found: {missing}; available: {sorted(meshes)}")
    return trimesh.util.concatenate([meshes[node] for node in nodes])


def represented_group_meshes(
    meshes: Mapping[str, object],
) -> dict[str, tuple[tuple[str, ...], object]]:
    return {
        label: (tuple(nodes), group_mesh(meshes, nodes))
        for label, nodes in SDF_GROUPS.items()
    }


def mesh_quality(mesh) -> dict[str, object]:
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
    return {
        "watertight": bool(getattr(mesh, "is_watertight", False)),
        "winding_consistent": bool(getattr(mesh, "is_winding_consistent", False)),
        "triangle_count": int(len(mesh.faces)),
        "vertex_count": int(len(mesh.vertices)),
        "bounds_m": bounds.tolist(),
        "extents_m": (bounds[1] - bounds[0]).tolist(),
        "smallest_edge_length_m": smallest_edge_length_m,
    }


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
) -> dict[str, object]:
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
            records.append(
                {
                    "label": label,
                    "role": REPRESENTED_SDF_ROLE,
                    "nodes": list(nodes),
                    "exportable": exportable,
                    "field_kind": field_kind,
                    "sign_method": SIGN_METHOD,
                    "mesh_quality": quality,
                    "reason": (
                        "signed SDF export requires a watertight mesh"
                        if not exportable
                        else "represented in the optimizer SDF proxy"
                    ),
                }
            )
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
        records.append(
            {
                "label": label,
                "role": EXTRA_REPRESENTED_SDF_ROLE,
                "nodes": list(nodes),
                "exportable": bool(quality["watertight"]),
                "field_kind": (
                    SIGNED_FIELD_KIND
                    if bool(quality["watertight"])
                    else SIGN_AMBIGUOUS_FIELD_KIND
                ),
                "sign_method": SIGN_METHOD,
                "mesh_quality": quality,
                "reason": "represented in SDF_GROUPS but absent from STATIC_HARDWARE",
            }
        )
    return {
        "schema_version": 1,
        "kind": "hardware_sdf_mesh_diagnostics",
        "sign_method": SIGN_METHOD,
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


def _signed_surface_values(mesh, points: np.ndarray, batch_size: int) -> np.ndarray:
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
    spacing_overrides = {} if per_group_spacing_mm is None else per_group_spacing_mm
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
        grid, origin = signed_distance_grid(
            mesh,
            spacing_m=group_spacing_m,
            narrow_band_m=narrow_band_m,
            max_cells=args.max_cells_per_group,
            query_batch_size=args.query_batch_size,
            group_label=label,
        )
        key = field_key(label)
        fields[key] = grid
        group_spec = {
            "label": label,
            "field_key": key,
            "nodes": list(nodes),
            "origin_m": [float(v) for v in origin],
            "spacing_m": group_spacing_m,
            "shape": list(grid.shape),
            "sign_method": SIGN_METHOD,
            "effective_margin_m": group_effective_margin_m,
            "error_budget_m": group_error_budget_m,
            "mesh_quality": mesh_quality(mesh),
        }
        if per_group_spacing_policy_m is not None:
            per_group_spacing_policy_m[label] = group_spacing_m
        group_specs.append(group_spec)
        print(
            f"{label:23s} grid={grid.shape} spacing={1000.0 * group_spacing_m:.3g} mm "
            f"origin={[round(float(v), 5) for v in origin]}"
        )

    out_data.parent.mkdir(parents=True, exist_ok=True)
    out_manifest.parent.mkdir(parents=True, exist_ok=True)
    np.savez_compressed(out_data, **fields)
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
        storage_kind=(
            SPARSE_NARROW_BAND_SHELL_STORAGE_KIND if spacing_overrides else None
        ),
        per_group_spacing_policy_m=per_group_spacing_policy_m,
    )
    out_manifest.write_text(json.dumps(manifest, indent=2, sort_keys=True))
    print(f"wrote {out_manifest}")
    print(f"wrote {out_data}")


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
    static_hardware_keys = load_static_hardware_keys(args.static_hardware_keys)
    diagnostics = hardware_sdf_diagnostics(
        represented_meshes=represented_meshes,
        static_hardware_keys=static_hardware_keys,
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
            per_group_spacing_mm=per_group_spacing_mm,
        )
    print(f"wrote {args.diagnostics_json}")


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
            "per_group_spacing_policy, and storage_kind=sparse_narrow_band_shell "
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
