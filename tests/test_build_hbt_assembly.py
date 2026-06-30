"""Contract tests for the deterministic HBT assembly builder."""

from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path

if (
    importlib.util.find_spec("build123d") is None
    or importlib.util.find_spec("numpy") is None
    or importlib.util.find_spec("trimesh") is None
):
    raise unittest.SkipTest("build123d, numpy, and trimesh are required for builder tests")

import numpy as np  # noqa: E402

TOOLS_ROOT = Path(__file__).resolve().parents[1] / "tools"
if str(TOOLS_ROOT) not in sys.path:
    sys.path.insert(0, str(TOOLS_ROOT))

import build_hbt_assembly as builder  # noqa: E402


class BuildHbtAssemblyContractTests(unittest.TestCase):
    def test_part_tolerance_override_parser_accepts_known_node(self) -> None:
        overrides = builder.parse_part_tolerance_overrides(
            ["remc_end_flange:0.2:0.1"]
        )

        self.assertEqual(overrides, {"remc_end_flange": (0.2, 0.1)})

    def test_part_tolerance_override_parser_rejects_unknown_node(self) -> None:
        with self.assertRaisesRegex(SystemExit, "unknown node"):
            builder.parse_part_tolerance_overrides(["missing_node:0.2:0.1"])

    def test_part_tolerance_override_parser_rejects_nonpositive_values(self) -> None:
        with self.assertRaisesRegex(SystemExit, "finite and > 0"):
            builder.parse_part_tolerance_overrides(["remc_end_flange:0.0:0.1"])

    def test_split_node_solids_parser_accepts_known_node(self) -> None:
        self.assertEqual(
            builder.parse_split_node_solids(["remc_end_flange"]),
            {"remc_end_flange"},
        )

    def test_split_node_solids_parser_rejects_unknown_node(self) -> None:
        with self.assertRaisesRegex(SystemExit, "unknown nodes"):
            builder.parse_split_node_solids(["missing_node"])

    def test_umbilic_sweep_source_is_pinned_and_scaled_to_metres(self) -> None:
        mesh = builder.load_umbilic_sweep_metres(builder.DEFAULT_UMBILIC_MESH)

        self.assertEqual(len(mesh.faces), 5632)
        self.assertTrue(mesh.is_watertight)
        self.assertTrue(
            np.allclose(
                mesh.extents,
                np.asarray(builder.UMBILIC_SWEEP_SPAN_MM) * builder.MM_TO_M,
                atol=1e-6,
            )
        )

    def test_step_only_options_reject_umbilic_mesh_node(self) -> None:
        with self.assertRaisesRegex(SystemExit, "unknown node"):
            builder.parse_part_tolerance_overrides(["umbilic:0.2:0.1"])
        with self.assertRaisesRegex(SystemExit, "unknown nodes"):
            builder.parse_split_node_solids(["umbilic"])


if __name__ == "__main__":
    unittest.main()
