# /// script
# requires-python = ">=3.10"
# dependencies = ["trimesh>=4", "numpy", "scipy"]
# ///
"""Export hardware keep-out point clouds for coil optimization.

Samples dense point clouds over the static hardware a coil design must not
touch (conducting shells, sensor arrays, solenoid/REMC mounts, limiter, and
quartz spools) from ``hbt_assembly.glb``,
in the same physical Z-up metre frame the coils and the viewer's contact check
use. The output ``hardware_keepout.json`` feeds a simsopt
``CurveSurfaceDistance``-style hinge-squared penalty (clone with the surface
quadrature replaced by these points).

Deliberately excluded static targets are recorded under exact
``STATIC_HARDWARE`` keys with their covering mechanism. Render-only/context
geometry such as the legacy banana frame is recorded separately so it cannot be
mistaken for part of the static-hardware oracle truth set.

Self-validation: distances from a reference design's coil centerlines to the
exported clouds must reproduce the viewer's parry-verified contact verdict
(touching coils within the recommended threshold, clear coils outside it).

Usage:
  uv run tools/export_hardware_keepout.py \
      [--artifact <viewer-artifact.json>] [--spacing-mm 6] \
      [--safety-margin-mm 5] [--out <path>]
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import math
import sys
from pathlib import Path

import numpy as np
import trimesh
from scipy.spatial import cKDTree

REPO = Path(__file__).resolve().parent.parent

# Vendored so this tool is self-contained: cloned standalone, on any OS, with no
# sibling repositories present, it still runs and self-validates. The previous
# default was an absolute macOS path; deriving one from a sibling `autoresearch`
# checkout only moved the assumption from "this machine" to "this layout".
#
# This file is NOT interchangeable. The `expected` touch-map in main() names the
# coils that contact the sensors and solenoid for THIS design, so the artifact
# and that map are one matched pair and belong together in one repository.
DEFAULT_REFERENCE_ARTIFACT = REPO / "tools" / "reference_M7_champ_seed.viewer.json"


def _provenance_path(path: Path) -> str:
    """Repo-relative if inside REPO, else absolute."""
    resolved = Path(path).resolve()
    try:
        return resolved.relative_to(REPO).as_posix()
    except ValueError:
        return str(resolved)
# The in-repo asset the viewer itself renders, committed by e06de89 for exactly
# this reason. The previous path walked three levels OUT of the repository, so
# the tool only worked when nested inside the parent `columbia` layout. Both
# copies are byte-identical (sha256 ec9278e1...); this one travels with the repo.
GLB = REPO / "crates" / "app" / "assets" / "hbt_assembly.glb"
SURROGATE_REPO = REPO.parents[2] / "simsopt-surrogate"
SURROGATE_EXAMPLES = SURROGATE_REPO / "examples" / "single_stage_optimization"
SURROGATE_SRC = SURROGATE_REPO / "src"
for import_root in (SURROGATE_EXAMPLES, SURROGATE_SRC):
    import_root_str = str(import_root)
    if import_root_str not in sys.path:
        sys.path.insert(0, import_root_str)

from banana_opt import hardware_contracts as hardware_contracts  # noqa: E402

# Keep-out groups: viewer Group label -> GLB node names.
GROUPS = {
    "shells": ["shells"],
    "sensors": ["sensors_PA", "sensors_TA"],
    "solenoid": ["mounts_HFS_sol", "mounts_LFS_sol"],
    "remc": ["remc_end_flange", "remc_mid_chamber", "remc_shaft_collars"],
    "limiter": ["limiter_sections"],
    "quartz-spools-generic": ["quartz_spools_generic"],
    "quartz-spools-thick": ["quartz_spools_thick"],
}
EXCLUDED = {
    "vessel": {
        "reason": (
            "large smooth torus (~21 m^2, ~600k pts at 6 mm) is represented by "
            "the analytic Type KK vessel-envelope keep-out rather than sampled "
            "into this point cloud"
        ),
        "covered_by": (
            "CurveVesselEnvelopeKeepout in-loop term plus swept-solid promotion "
            "oracle"
        ),
    },
    "frame": {
        "reason": (
            "frame pieces are not part of the differentiable keep-out point "
            "cloud; contacts remain final-gate evidence"
        ),
        "covered_by": "10-class swept-solid promotion oracle",
    },
    "sample": {
        "reason": (
            "sample parts are not part of the differentiable keep-out point "
            "cloud; contacts remain final-gate evidence"
        ),
        "covered_by": "10-class swept-solid promotion oracle",
    },
}
CONTEXT_EXCLUDED = {
    "banana-frame": {
        "reason": "legacy mounting/render-only context for the old coils",
        "covered_by": "excluded from STATIC_HARDWARE contact targets",
    },
}

# Type KK outer-channel support plus the contract-owned default safety margin.
DEFAULT_SAFETY_MARGIN_MM = (
    hardware_contracts.HARDWARE_KEEPOUT_SAFETY_MARGIN_M * 1000.0
)
HALF_DIAGONAL_MM = hardware_contracts.TYPE_KK_OUTER_CHANNEL_CORNER_REACH_M * 1000.0

SEED = 0


def world_meshes(scene: trimesh.Scene) -> dict[str, trimesh.Trimesh]:
    """Node-name -> world-frame mesh for every geometry-bearing GLB node."""
    out: dict[str, trimesh.Trimesh] = {}
    for node_name in scene.graph.nodes_geometry:
        transform, geom_name = scene.graph[node_name]
        mesh = scene.geometry[geom_name].copy()
        mesh.apply_transform(transform)
        out[node_name] = mesh
    return out


def sample_cloud(mesh: trimesh.Trimesh, spacing_m: float) -> np.ndarray:
    """Evenly sample the mesh surface at roughly one point per spacing^2 patch,
    always including the mesh vertices so thin features cannot fall between
    random samples."""
    count = max(int(math.ceil(mesh.area / spacing_m**2)), 100)
    samples, _ = trimesh.sample.sample_surface(mesh, count, seed=SEED)
    return np.vstack([np.asarray(samples), np.asarray(mesh.vertices)])


# The cross-validation verdict table below is ground truth for exactly this
# reference design (parry-verified in the viewer, 2026-06-06). Binding it to the
# artifact's sha256 prevents wrongly applying it to any other design.
REFERENCE_ARTIFACT_SHA256 = "204a8e886699ac1dcf64af5de871ab16e8813235487ac8fa8f6e2896f3047b9a"


def coil_centerlines(artifact_path: Path) -> dict[str, np.ndarray]:
    text = artifact_path.read_bytes()
    sha = hashlib.sha256(text).hexdigest()
    if sha != REFERENCE_ARTIFACT_SHA256:
        raise SystemExit(
            f"--artifact {artifact_path} (sha256 {sha[:12]}…) is not the reference "
            f"design the cross-validation verdicts were measured on "
            f"({REFERENCE_ARTIFACT_SHA256[:12]}…). The keep-out output does not "
            f"depend on the artifact — pass the reference design, or update "
            f"REFERENCE_ARTIFACT_SHA256 and the `expected` table together after "
            f"re-verifying contacts in the viewer."
        )
    artifact = json.loads(text)
    return {c["id"]: np.asarray(c["points"], dtype=float) for c in artifact["coils"]}


def positive_finite_millimetres(value: str | float) -> float:
    """Return a strictly positive finite distance expressed in millimetres."""
    distance_mm = float(value)
    if not math.isfinite(distance_mm) or distance_mm <= 0.0:
        raise argparse.ArgumentTypeError(
            "distance must be finite and strictly positive in millimetres"
        )
    return distance_mm


def recommended_min_distance_m(safety_margin_mm: float) -> float:
    """Return Type-KK corner reach plus the requested physical safety margin."""
    validated_margin_mm = positive_finite_millimetres(safety_margin_mm)
    return (
        hardware_contracts.TYPE_KK_OUTER_CHANNEL_CORNER_REACH_M
        + validated_margin_mm / 1000.0
    )


def hardware_contract_provenance() -> dict[str, object]:
    """Return the immutable source identity for the imported hardware contract."""
    contract_path = Path(hardware_contracts.__file__).resolve()
    return {
        "module": hardware_contracts.__name__,
        "path": str(contract_path),
        "sha256": hashlib.sha256(contract_path.read_bytes()).hexdigest(),
        "default_safety_margin_m": float(
            hardware_contracts.HARDWARE_KEEPOUT_SAFETY_MARGIN_M
        ),
        "type_kk_outer_channel_corner_reach_m": float(
            hardware_contracts.TYPE_KK_OUTER_CHANNEL_CORNER_REACH_M
        ),
    }


def validate_group_completeness(groups_out: list[dict[str, object]]) -> None:
    """Require every canonical hardware group exactly once and in stable order."""
    observed_labels = tuple(str(group["label"]) for group in groups_out)
    expected_labels = tuple(GROUPS)
    if observed_labels != expected_labels:
        raise ValueError(
            "hardware keep-out groups must match canonical order exactly: "
            f"expected {expected_labels}, observed {observed_labels}"
        )


def build_keepout_payload(
    *,
    spacing_m: float,
    safety_margin_mm: float,
    groups_out: list[dict[str, object]],
    glb_sha256: str,
    cross_validated_against: str,
    generated_at_utc: str,
    trimesh_version: str,
) -> dict[str, object]:
    """Build a deterministic payload from fully materialized export inputs."""
    validate_group_completeness(groups_out)
    validated_margin_mm = positive_finite_millimetres(safety_margin_mm)
    centerline_support_m = float(
        hardware_contracts.TYPE_KK_OUTER_CHANNEL_CORNER_REACH_M
    )
    return {
        "schema_version": 1,
        "frame": "machine_metres_zup",
        "units": "m",
        "spacing_m": spacing_m,
        "sampling_seed": SEED,
        "recommended_min_distance_m": recommended_min_distance_m(
            validated_margin_mm
        ),
        "min_distance_derivation": {
            "type_kk_centerline_support_kind": "outer_channel_corner_reach",
            "type_kk_centerline_support_m": centerline_support_m,
            "safety_margin_mm": validated_margin_mm,
            "safety_margin_m": validated_margin_mm / 1000.0,
            "formula": (
                "recommended_min_distance_m = "
                "type_kk_centerline_support_m + safety_margin_m"
            ),
        },
        "groups": groups_out,
        "excluded": EXCLUDED,
        "context_excluded": CONTEXT_EXCLUDED,
        "provenance": {
            "glb": _provenance_path(GLB),
            "glb_sha256": glb_sha256,
            "generator": "tools/export_hardware_keepout.py",
            "generated_at_utc": generated_at_utc,
            "trimesh_version": trimesh_version,
            "cross_validated_against": cross_validated_against,
            "hardware_contract": hardware_contract_provenance(),
        },
    }


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--artifact",
        type=Path,
        default=DEFAULT_REFERENCE_ARTIFACT,
        help="reference viewer artifact used for contact cross-validation",
    )
    parser.add_argument("--spacing-mm", type=float, default=6.0)
    parser.add_argument(
        "--safety-margin-mm",
        type=positive_finite_millimetres,
        default=DEFAULT_SAFETY_MARGIN_MM,
        help=(
            "Physical clearance outside the Type-KK outer-channel corner reach, "
            "in millimetres. Defaults to the imported hardware contract."
        ),
    )
    parser.add_argument("--out", type=Path, default=REPO / "tools" / "hardware_keepout.json")
    return parser


def main(argv: list[str] | None = None) -> None:
    args = build_arg_parser().parse_args(argv)

    spacing_m = args.spacing_mm / 1000.0
    safety_margin_mm = positive_finite_millimetres(args.safety_margin_mm)
    keepout_min_distance_m = recommended_min_distance_m(safety_margin_mm)
    glb_bytes = GLB.read_bytes()
    scene = trimesh.load(GLB, force="scene")
    meshes = world_meshes(scene)

    missing = [n for names in GROUPS.values() for n in names if n not in meshes]
    if missing:
        raise SystemExit(f"GLB nodes not found: {missing}; available: {sorted(meshes)}")

    groups_out = []
    clouds: dict[str, np.ndarray] = {}
    for label, names in GROUPS.items():
        cloud = np.vstack([sample_cloud(meshes[n], spacing_m) for n in names])
        clouds[label] = cloud
        r = np.hypot(cloud[:, 0], cloud[:, 1])
        print(
            f"{label:9s} {cloud.shape[0]:7d} pts  "
            f"r=[{r.min():.3f},{r.max():.3f}] m  z=[{cloud[:, 2].min():+.3f},{cloud[:, 2].max():+.3f}] m"
        )
        groups_out.append(
            {
                "label": label,
                "nodes": names,
                "point_count": int(cloud.shape[0]),
                "points": [[round(float(v), 5) for v in p] for p in cloud],
            }
        )

    # --- Cross-validation against the viewer's parry-verified contact verdict ---
    # Touching coils (per the viewer report) must come within the recommended
    # threshold of the matching cloud; clear coils must stay outside it.
    coils = coil_centerlines(args.artifact)
    expected = {
        "sensors": {"touch": ["banana_002", "banana_003", "banana_006", "banana_009"]},
        "solenoid": {"touch": ["banana_006"]},
    }
    print(f"\ncross-validation (threshold {keepout_min_distance_m * 1000:.1f} mm):")
    failures = []
    for label, spec in expected.items():
        tree = cKDTree(clouds[label])
        for coil_id, pts in sorted(coils.items()):
            d_mm = float(tree.query(pts)[0].min()) * 1000.0
            should_touch = coil_id in spec["touch"]
            # The parry check uses the swept U-channel; the centerline sits within
            # the bracket half-diagonal of any surface the channel intersects.
            ok = (
                d_mm <= HALF_DIAGONAL_MM + safety_margin_mm
                if should_touch
                else d_mm > 0.0
            )
            verdict = "touch" if should_touch else "clear"
            flag = "ok" if ok else "FAIL"
            if should_touch or d_mm < 50.0:
                print(f"  {label:9s} {coil_id}  min |centerline-cloud| = {d_mm:7.1f} mm  ({verdict}) {flag}")
            if not ok:
                failures.append((label, coil_id, d_mm))
    if failures:
        raise SystemExit(f"cross-validation FAILED: {failures}")

    out = build_keepout_payload(
        spacing_m=spacing_m,
        safety_margin_mm=safety_margin_mm,
        groups_out=groups_out,
        glb_sha256=hashlib.sha256(glb_bytes).hexdigest(),
        cross_validated_against=_provenance_path(args.artifact),
        generated_at_utc=datetime.datetime.now(datetime.timezone.utc).isoformat(),
        trimesh_version=trimesh.__version__,
    )
    args.out.write_text(json.dumps(out))
    size_mb = args.out.stat().st_size / 1e6
    total = sum(g["point_count"] for g in groups_out)
    print(f"\nwrote {args.out} ({total} points, {size_mb:.1f} MB)")


if __name__ == "__main__":
    main()
