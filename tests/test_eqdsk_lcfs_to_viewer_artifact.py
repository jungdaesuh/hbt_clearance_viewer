"""Contract tests for EQDSK LCFS viewer-artifact conversion."""

from __future__ import annotations

import json
import math
import sys
import tempfile
import unittest
from pathlib import Path

VIEWER_ROOT = Path(__file__).resolve().parents[1]
TOOLS_ROOT = VIEWER_ROOT / "tools"
if str(TOOLS_ROOT) not in sys.path:
    sys.path.insert(0, str(TOOLS_ROOT))

import eqdsk_lcfs_to_viewer_artifact as converter  # noqa: E402


class EqdskLcfsConverterTests(unittest.TestCase):
    def test_synthetic_circular_lcfs_exports_surface_only_viewer_artifact(self) -> None:
        major_radius = 0.91
        minor_radius = 0.16
        boundary = circle_boundary(major_radius, minor_radius, count=128)
        text = synthetic_eqdsk(boundary)

        lcfs = converter.parse_eqdsk_lcfs(
            text,
            display_name="synthetic_circle.eqdsk",
            source_sha256="abc123",
        )
        artifact = converter.artifact_from_lcfs(lcfs, toroidal_segments=96)
        surface = artifact["flux_surfaces"][0]
        validation = artifact["validation"]

        self.assertEqual(artifact["artifact_type"], converter.ARTIFACT_TYPE)
        self.assertEqual(artifact["schema_version"], converter.SCHEMA_VERSION)
        self.assertEqual(artifact["units"], "m")
        self.assertEqual(artifact["coordinate_frame"], converter.COORDINATE_FRAME)
        self.assertEqual(artifact["coils"], [])
        self.assertEqual(artifact["generated_meshes"], [])
        self.assertEqual(
            artifact["source"]["contract_family"],
            converter.SOURCE_CONTRACT_FAMILY,
        )
        self.assertEqual(
            artifact["source"]["source_object_class"],
            converter.SOURCE_OBJECT_CLASS,
        )
        self.assertEqual(surface["id"], "eqdsk_lcfs")
        self.assertEqual(len(surface["positions"]), 96 * 128)
        self.assertEqual(len(surface["indices"]), 96 * 128 * 6)
        self.assertEqual(validation["lcfs_boundary_points"], 128)
        self.assertEqual(validation["toroidal_segments"], 96)

        analytic_volume = 2.0 * math.pi * math.pi * major_radius * minor_radius**2
        pappus_volume = surface["volume_label"]
        self.assertLess(abs(pappus_volume - analytic_volume) / analytic_volume, 0.001)
        self.assertLess(validation["mesh_volume_relative_error"], 0.001)

    def test_closed_boundary_duplicate_is_removed_before_meshing(self) -> None:
        boundary = circle_boundary(0.91, 0.16, count=16)
        text = synthetic_eqdsk([*boundary, boundary[0]])

        lcfs = converter.parse_eqdsk_lcfs(text, "closed.eqdsk", "abc123")
        artifact = converter.artifact_from_lcfs(lcfs, toroidal_segments=12)
        validation = artifact["validation"]

        self.assertEqual(validation["lcfs_boundary_points"], 16)
        self.assertEqual(len(artifact["flux_surfaces"][0]["positions"]), 12 * 16)

    def test_missing_explicit_boundary_is_rejected(self) -> None:
        text = synthetic_eqdsk([])

        with self.assertRaisesRegex(ValueError, "no explicit LCFS boundary"):
            converter.parse_eqdsk_lcfs(text, "missing.eqdsk", "abc123")

    def test_cli_writes_json_artifact(self) -> None:
        boundary = circle_boundary(0.91, 0.16, count=32)
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "circle.eqdsk"
            output = Path(tmp) / "circle.viewer.json"
            source.write_text(synthetic_eqdsk(boundary))

            exit_code = converter.main([str(source), "-o", str(output)])

            self.assertEqual(exit_code, 0)
            artifact = json.loads(output.read_text())
            self.assertEqual(
                artifact["source"]["contract_family"],
                converter.SOURCE_CONTRACT_FAMILY,
            )
            self.assertEqual(artifact["source"]["display_name"], "circle.eqdsk")


def circle_boundary(
    major_radius: float,
    minor_radius: float,
    *,
    count: int,
) -> list[tuple[float, float]]:
    return [
        (
            major_radius + (minor_radius * math.cos((2.0 * math.pi * index) / count)),
            minor_radius * math.sin((2.0 * math.pi * index) / count),
        )
        for index in range(count)
    ]


def synthetic_eqdsk(boundary: list[tuple[float, float]]) -> str:
    nw = 3
    nh = 2
    scalar_values = [0.0] * (20 + (5 * nw) + (nw * nh))
    boundary_values = [
        coordinate for point in boundary for coordinate in (point[0], point[1])
    ]
    lines = ["SYNTHETIC EQDSK 3 2"]
    lines.extend(float_lines(scalar_values))
    lines.append(f"{len(boundary):5d}{0:5d}")
    lines.extend(float_lines(boundary_values))
    return "\n".join(lines) + "\n"


def float_lines(values: list[float]) -> list[str]:
    return [
        "".join(f"{value:16.9E}" for value in values[index : index + 5])
        for index in range(0, len(values), 5)
    ]


if __name__ == "__main__":
    unittest.main()
