"""Convert an EQDSK explicit LCFS boundary into a viewer artifact JSON."""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path

ARTIFACT_TYPE = "hbt_clearance_boozer_render_artifact"
SCHEMA_VERSION = 1
COORDINATE_FRAME = "simsopt_xyz_m"
SOURCE_CONTRACT_FAMILY = "hbt_ep_eqdsk_equilibrium"
SOURCE_OBJECT_CLASS = "EQDSKLCFS"
CONVERSION_MODE = "flux_surface_only"
DEFAULT_TOROIDAL_SEGMENTS = 192
FLOAT_FIELD_WIDTH = 16

_FLOAT_RE = re.compile(
    r"[+-]?(?:(?:\d+\.\d*)|(?:\.\d+)|(?:\d+))(?:[EeDd][+-]?\d+)?"
)
_INT_RE = re.compile(r"[+-]?\d+")


@dataclass(frozen=True)
class BoundaryPoint:
    r_m: float
    z_m: float


@dataclass(frozen=True)
class EqdskLcfs:
    display_name: str
    source_sha256: str
    nw: int
    nh: int
    boundary: tuple[BoundaryPoint, ...]
    limiter: tuple[BoundaryPoint, ...]


@dataclass(frozen=True)
class PolygonMetrics:
    area_m2: float
    centroid_r_m: float
    centroid_z_m: float
    pappus_volume_m3: float
    geometric_major_radius_m: float
    minor_radius_estimate_m: float
    r_min_m: float
    r_max_m: float
    z_min_m: float
    z_max_m: float


def parse_eqdsk_lcfs(text: str, display_name: str, source_sha256: str) -> EqdskLcfs:
    lines = text.splitlines()
    header_index = next((idx for idx, line in enumerate(lines) if line.strip()), None)
    if header_index is None:
        raise ValueError("EQDSK file is empty")

    header = lines[header_index]
    header_ints = _integers_from_text(header)
    if len(header_ints) < 2:
        raise ValueError("EQDSK header does not end with grid dimensions")
    nw, nh = header_ints[-2], header_ints[-1]
    if nw <= 0 or nh <= 0:
        raise ValueError("EQDSK grid dimensions must be positive")

    data_lines = lines[header_index + 1 :]
    float_count_before_boundary = 20 + (5 * nw) + (nw * nh)
    _, consumed_lines = _consume_float_lines(data_lines, float_count_before_boundary)

    counts_index = _next_nonempty_line(data_lines, consumed_lines)
    counts = _integers_from_text(data_lines[counts_index])
    if len(counts) < 2:
        raise ValueError("EQDSK boundary-count line must contain nbbbs and limitr")
    nbbbs, limitr = counts[0], counts[1]
    if nbbbs <= 0:
        raise ValueError("EQDSK file has no explicit LCFS boundary points")
    if limitr < 0:
        raise ValueError("EQDSK limiter point count cannot be negative")

    boundary_values, boundary_lines = _consume_float_lines(
        data_lines[counts_index + 1 :],
        2 * nbbbs,
    )
    limiter_values, _ = _consume_float_lines(
        data_lines[counts_index + 1 + boundary_lines :],
        2 * limitr,
    )

    boundary = _points_from_flat_values(boundary_values)
    limiter = _points_from_flat_values(limiter_values)
    return EqdskLcfs(
        display_name=display_name,
        source_sha256=source_sha256,
        nw=nw,
        nh=nh,
        boundary=boundary,
        limiter=limiter,
    )


def read_eqdsk_lcfs(path: Path) -> EqdskLcfs:
    content = path.read_text()
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    return parse_eqdsk_lcfs(content, path.name, digest)


def artifact_from_lcfs(
    lcfs: EqdskLcfs,
    toroidal_segments: int = DEFAULT_TOROIDAL_SEGMENTS,
) -> dict[str, object]:
    if toroidal_segments < 3:
        raise ValueError("toroidal_segments must be at least 3")

    boundary = normalize_boundary(lcfs.boundary)
    metrics = polygon_metrics(boundary)
    positions, indices = revolve_boundary(boundary, toroidal_segments)
    mesh_volume_m3 = mesh_signed_volume(positions, indices)
    volume_error = abs(abs(mesh_volume_m3) - metrics.pappus_volume_m3)
    relative_volume_error = volume_error / metrics.pappus_volume_m3

    return {
        "artifact_type": ARTIFACT_TYPE,
        "schema_version": SCHEMA_VERSION,
        "source": {
            "display_name": lcfs.display_name,
            "source_sha256": lcfs.source_sha256,
            "contract_family": SOURCE_CONTRACT_FAMILY,
            "source_object_class": SOURCE_OBJECT_CLASS,
            "conversion_mode": CONVERSION_MODE,
            "vacuum_lineage_ok": False,
            "finite_current_lineage_ok": False,
            "promotion_eligible": False,
        },
        "units": "m",
        "coordinate_frame": COORDINATE_FRAME,
        "coils": [],
        "generated_meshes": [],
        "flux_surfaces": [
            {
                "id": "eqdsk_lcfs",
                "volume_label": metrics.pappus_volume_m3,
                "positions": positions,
                "indices": indices,
            }
        ],
        "validation": {
            "source_sha256": lcfs.source_sha256,
            "eqdsk_grid": {"nw": lcfs.nw, "nh": lcfs.nh},
            "lcfs_boundary_points": len(boundary),
            "limiter_points": len(lcfs.limiter),
            "toroidal_segments": toroidal_segments,
            "flux_surface_triangles": len(indices) // 3,
            "r_extent_m": [metrics.r_min_m, metrics.r_max_m],
            "z_extent_m": [metrics.z_min_m, metrics.z_max_m],
            "geometric_major_radius_m": metrics.geometric_major_radius_m,
            "centroid_radius_m": metrics.centroid_r_m,
            "centroid_z_m": metrics.centroid_z_m,
            "minor_radius_estimate_m": metrics.minor_radius_estimate_m,
            "polygon_area_m2": metrics.area_m2,
            "pappus_volume_m3": metrics.pappus_volume_m3,
            "mesh_signed_volume_m3": mesh_volume_m3,
            "mesh_volume_relative_error": relative_volume_error,
            "dimensional_check": "polygon_area_m2 * centroid_radius_m -> volume_m3",
        },
    }


def normalize_boundary(points: Sequence[BoundaryPoint]) -> tuple[BoundaryPoint, ...]:
    if len(points) < 3:
        raise ValueError("LCFS boundary must contain at least three points")
    normalized = tuple(points)
    if _same_point(normalized[0], normalized[-1]):
        normalized = normalized[:-1]
    if len(normalized) < 3:
        raise ValueError("LCFS boundary must contain at least three unique points")
    if signed_polygon_area(normalized) < 0.0:
        normalized = tuple(reversed(normalized))
    area = signed_polygon_area(normalized)
    if not math.isfinite(area) or area <= 0.0:
        raise ValueError("LCFS boundary polygon area must be positive and finite")
    return normalized


def polygon_metrics(points: Sequence[BoundaryPoint]) -> PolygonMetrics:
    area = signed_polygon_area(points)
    centroid_r_numerator = 0.0
    centroid_z_numerator = 0.0
    for point, next_point in _edges(points):
        cross = (point.r_m * next_point.z_m) - (next_point.r_m * point.z_m)
        centroid_r_numerator += (point.r_m + next_point.r_m) * cross
        centroid_z_numerator += (point.z_m + next_point.z_m) * cross

    centroid_r = centroid_r_numerator / (6.0 * area)
    centroid_z = centroid_z_numerator / (6.0 * area)
    if not math.isfinite(centroid_r) or centroid_r <= 0.0:
        raise ValueError("LCFS boundary centroid radius must be positive and finite")
    if not math.isfinite(centroid_z):
        raise ValueError("LCFS boundary centroid Z must be finite")

    r_values = [point.r_m for point in points]
    z_values = [point.z_m for point in points]
    pappus_volume = 2.0 * math.pi * centroid_r * area
    return PolygonMetrics(
        area_m2=area,
        centroid_r_m=centroid_r,
        centroid_z_m=centroid_z,
        pappus_volume_m3=pappus_volume,
        geometric_major_radius_m=(min(r_values) + max(r_values)) / 2.0,
        minor_radius_estimate_m=math.sqrt(area / math.pi),
        r_min_m=min(r_values),
        r_max_m=max(r_values),
        z_min_m=min(z_values),
        z_max_m=max(z_values),
    )


def signed_polygon_area(points: Sequence[BoundaryPoint]) -> float:
    return 0.5 * sum(
        (point.r_m * next_point.z_m) - (next_point.r_m * point.z_m)
        for point, next_point in _edges(points)
    )


def revolve_boundary(
    points: Sequence[BoundaryPoint],
    toroidal_segments: int,
) -> tuple[list[list[float]], list[int]]:
    positions: list[list[float]] = []
    profile_count = len(points)
    for phi_index in range(toroidal_segments):
        phi = (2.0 * math.pi * phi_index) / toroidal_segments
        cos_phi = math.cos(phi)
        sin_phi = math.sin(phi)
        for point in points:
            positions.append([point.r_m * cos_phi, point.r_m * sin_phi, point.z_m])

    indices: list[int] = []
    for phi_index in range(toroidal_segments):
        next_phi = (phi_index + 1) % toroidal_segments
        for point_index in range(profile_count):
            next_point = (point_index + 1) % profile_count
            a = (phi_index * profile_count) + point_index
            b = (next_phi * profile_count) + point_index
            c = (next_phi * profile_count) + next_point
            d = (phi_index * profile_count) + next_point
            indices.extend((a, b, c, a, c, d))
    return positions, indices


def mesh_signed_volume(positions: Sequence[Sequence[float]], indices: Sequence[int]) -> float:
    volume = 0.0
    for tri_start in range(0, len(indices), 3):
        a = positions[indices[tri_start]]
        b = positions[indices[tri_start + 1]]
        c = positions[indices[tri_start + 2]]
        volume += _dot(a, _cross(b, c)) / 6.0
    return volume


def write_viewer_artifact(artifact: dict[str, object], output_path: Path) -> None:
    output_path.write_text(json.dumps(artifact, indent=2) + "\n")


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Convert an EQDSK explicit LCFS boundary to hbt_clearance_viewer JSON."
    )
    parser.add_argument("input", type=Path, help="EQDSK file with explicit LCFS boundary points")
    parser.add_argument("-o", "--output", type=Path, required=True, help="output viewer JSON")
    parser.add_argument(
        "--toroidal-segments",
        type=int,
        default=DEFAULT_TOROIDAL_SEGMENTS,
        help=f"wrapped toroidal mesh segment count (default: {DEFAULT_TOROIDAL_SEGMENTS})",
    )
    parser.add_argument(
        "--overwrite",
        action="store_true",
        help="replace an existing output file",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = build_arg_parser().parse_args(argv)
    if args.output.exists() and not args.overwrite:
        raise SystemExit(f"output already exists: {args.output}")
    lcfs = read_eqdsk_lcfs(args.input)
    artifact = artifact_from_lcfs(lcfs, args.toroidal_segments)
    write_viewer_artifact(artifact, args.output)
    return 0


def _consume_float_lines(lines: Sequence[str], count: int) -> tuple[list[float], int]:
    if count == 0:
        return [], 0
    values: list[float] = []
    consumed = 0
    for line in lines:
        consumed += 1
        if not line.strip():
            continue
        line_values = _floats_from_line(line)
        if not line_values:
            continue
        if len(values) + len(line_values) > count:
            raise ValueError("EQDSK numeric block contains more values than expected")
        values.extend(line_values)
        if len(values) == count:
            return values, consumed
    raise ValueError(f"EQDSK numeric block ended early: expected {count} values")


def _floats_from_line(line: str) -> list[float]:
    fixed_values = _fixed_width_floats(line)
    if fixed_values:
        return fixed_values
    return [_parse_float(match.group(0)) for match in _FLOAT_RE.finditer(line)]


def _fixed_width_floats(line: str) -> list[float]:
    if len(line.rstrip()) < FLOAT_FIELD_WIDTH:
        return []
    values: list[float] = []
    for start in range(0, len(line), FLOAT_FIELD_WIDTH):
        chunk = line[start : start + FLOAT_FIELD_WIDTH].strip()
        if not chunk:
            continue
        try:
            values.append(_parse_float(chunk))
        except ValueError:
            return []
    return values


def _parse_float(token: str) -> float:
    value = float(token.replace("D", "E").replace("d", "E"))
    if not math.isfinite(value):
        raise ValueError(f"EQDSK numeric value is not finite: {token}")
    return value


def _integers_from_text(text: str) -> list[int]:
    return [int(match.group(0)) for match in _INT_RE.finditer(text)]


def _next_nonempty_line(lines: Sequence[str], start_index: int) -> int:
    for index in range(start_index, len(lines)):
        if lines[index].strip():
            return index
    raise ValueError("EQDSK boundary-count line is missing")


def _points_from_flat_values(values: Sequence[float]) -> tuple[BoundaryPoint, ...]:
    if len(values) % 2 != 0:
        raise ValueError("boundary point block has an odd value count")
    return tuple(
        BoundaryPoint(values[index], values[index + 1])
        for index in range(0, len(values), 2)
    )


def _same_point(first: BoundaryPoint, second: BoundaryPoint) -> bool:
    return math.hypot(first.r_m - second.r_m, first.z_m - second.z_m) <= 1e-10


def _edges(
    points: Sequence[BoundaryPoint],
) -> tuple[tuple[BoundaryPoint, BoundaryPoint], ...]:
    return tuple(
        (point, points[(index + 1) % len(points)]) for index, point in enumerate(points)
    )


def _dot(first: Sequence[float], second: Sequence[float]) -> float:
    return sum(a * b for a, b in zip(first, second, strict=True))


def _cross(first: Sequence[float], second: Sequence[float]) -> tuple[float, float, float]:
    return (
        (first[1] * second[2]) - (first[2] * second[1]),
        (first[2] * second[0]) - (first[0] * second[2]),
        (first[0] * second[1]) - (first[1] * second[0]),
    )


if __name__ == "__main__":
    raise SystemExit(main())
