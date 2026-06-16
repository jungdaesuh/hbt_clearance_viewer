"""Contract tests for the hardware SDF exporter."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

import numpy as np

VIEWER_ROOT = Path(__file__).resolve().parents[1]
TOOLS_ROOT = VIEWER_ROOT / "tools"
if str(TOOLS_ROOT) not in sys.path:
    sys.path.insert(0, str(TOOLS_ROOT))

import export_hardware_sdf as exporter  # noqa: E402


class HardwareSdfExporterContractTests(unittest.TestCase):
    def test_field_keys_are_npz_safe_and_stable(self) -> None:
        self.assertEqual(
            exporter.field_key("quartz-spools-generic"),
            "quartz_spools_generic",
        )

    def test_static_hardware_coverage_allows_explicit_gate_only_groups(self) -> None:
        exporter.validate_static_hardware_coverage(
            represented_groups=tuple(exporter.SDF_GROUPS),
            documented_gate_only=exporter.DOCUMENTED_GATE_ONLY,
            covered_by_other_in_loop=exporter.COVERED_BY_OTHER_IN_LOOP,
            static_hardware_keys=exporter.load_static_hardware_keys(),
        )

    def test_static_hardware_coverage_fail_closes_missing_group(self) -> None:
        represented = tuple(
            group for group in exporter.SDF_GROUPS if group != "sensors"
        )

        with self.assertRaisesRegex(ValueError, "sensors"):
            exporter.validate_static_hardware_coverage(
                represented_groups=represented,
                documented_gate_only=exporter.DOCUMENTED_GATE_ONLY,
                covered_by_other_in_loop=exporter.COVERED_BY_OTHER_IN_LOOP,
                static_hardware_keys=exporter.load_static_hardware_keys(),
            )

    def test_manifest_records_proxy_boundary_and_deterministic_seed(self) -> None:
        error_budget = exporter.sdf_error_budget(
            spacing_m=0.004,
            sweep_sample_error_m=0.0,
            sign_error_m=0.0,
            mesh_error_m=0.0,
            oracle_mapping_error_m=0.0,
        )
        groups = [
            {
                "label": label,
                "field_key": exporter.field_key(label),
                "origin_m": [0.0, 0.0, 0.0],
                "spacing_m": 0.004,
                "shape": [2, 2, 2],
                "sign_method": exporter.SIGN_METHOD,
                "effective_margin_m": exporter.effective_margin(
                    0.008, error_budget
                ),
                "mesh_quality": {
                    "watertight": True,
                    "winding_consistent": True,
                    "triangle_count": 12,
                    "bounds_m": [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]],
                },
            }
            for label in exporter.SDF_GROUPS
        ]

        manifest = exporter.build_manifest(
            data_file=Path("hardware_sdf.npz"),
            data_sha256="0" * 64,
            glb_path=Path("/cad/hbt_assembly.glb"),
            glb_sha256="1" * 64,
            groups=groups,
            static_hardware_keys=exporter.load_static_hardware_keys(),
            spacing_m=0.004,
            narrow_band_m=0.035,
            safety_margin_m=0.008,
            error_budget_m=error_budget,
            exporter_commit="abc123",
        )

        self.assertEqual(manifest["kind"], "hardware_sdf")
        self.assertEqual(manifest["data_file"], "hardware_sdf.npz")
        self.assertEqual(manifest["sampling_seed"], exporter.SEED)
        self.assertEqual(
            sorted(manifest["documented_gate_only"]),
            ["frame", "sample"],
        )
        self.assertEqual(
            sorted(manifest["covered_by_other_in_loop"]),
            ["vessel"],
        )
        self.assertEqual(manifest["safety_margin_m"], 0.008)
        self.assertEqual(manifest["error_budget_m"], error_budget)
        self.assertAlmostEqual(
            manifest["effective_margin_m"],
            0.008 + error_budget["e_total_m"],
        )
        self.assertTrue(
            all(
                group["sign_method"] == exporter.SIGN_METHOD
                for group in manifest["groups"]
            )
        )
        self.assertEqual(len(manifest["groups"]), len(exporter.SDF_GROUPS))
        self.assertEqual(
            manifest["provenance"]["generator"],
            "tools/export_hardware_sdf.py",
        )

    def test_manifest_rejects_narrow_band_smaller_than_effective_margin(self) -> None:
        error_budget = exporter.sdf_error_budget(
            spacing_m=0.004,
            sweep_sample_error_m=0.0,
            sign_error_m=0.0,
            mesh_error_m=0.0,
            oracle_mapping_error_m=0.0,
        )
        groups = [
            {
                "label": label,
                "field_key": exporter.field_key(label),
                "origin_m": [0.0, 0.0, 0.0],
                "spacing_m": 0.004,
                "shape": [2, 2, 2],
                "sign_method": exporter.SIGN_METHOD,
                "effective_margin_m": exporter.effective_margin(
                    0.008, error_budget
                ),
            }
            for label in exporter.SDF_GROUPS
        ]

        with self.assertRaisesRegex(ValueError, "narrow_band_m"):
            exporter.build_manifest(
                data_file=Path("hardware_sdf.npz"),
                data_sha256="0" * 64,
                glb_path=Path("/cad/hbt_assembly.glb"),
                glb_sha256="1" * 64,
                groups=groups,
                static_hardware_keys=exporter.load_static_hardware_keys(),
                spacing_m=0.004,
                narrow_band_m=0.004,
                safety_margin_m=0.008,
                error_budget_m=error_budget,
                exporter_commit="abc123",
            )

    def test_signed_export_fails_closed_for_non_watertight_mesh(self) -> None:
        class Mesh:
            is_watertight = False

            @property
            def bounds(self):
                return [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]]

        with self.assertRaisesRegex(ValueError, "non-watertight"):
            exporter.signed_distance_grid(
                Mesh(),
                spacing_m=0.1,
                narrow_band_m=0.1,
                max_cells=1_000,
                query_batch_size=10,
                group_label="test-group",
            )

    def test_signed_distance_grid_marks_inside_negative(self) -> None:
        class Nearest:
            def on_surface(self, points):
                radii = np.linalg.norm(points, axis=1)
                distances = np.abs(radii - 1.0)
                return points, distances, np.zeros(points.shape[0], dtype=int)

        class SphereMesh:
            is_watertight = True
            bounds = np.asarray([[-1.0, -1.0, -1.0], [1.0, 1.0, 1.0]])
            nearest = Nearest()

            def contains(self, points):
                return np.linalg.norm(points, axis=1) < 1.0

        grid, origin = exporter.signed_distance_grid(
            SphereMesh(),
            spacing_m=1.0,
            narrow_band_m=0.0,
            max_cells=27,
            query_batch_size=4,
            group_label="sphere",
        )

        self.assertEqual(origin.tolist(), [-1.0, -1.0, -1.0])
        self.assertLess(grid[1, 1, 1], 0.0)
        self.assertGreater(grid[0, 0, 0], 0.0)

    def test_nonfinite_error_budget_inputs_fail_closed(self) -> None:
        with self.assertRaisesRegex(ValueError, "finite"):
            exporter.sdf_error_budget(
                spacing_m=float("nan"),
                sweep_sample_error_m=0.0,
                sign_error_m=0.0,
                mesh_error_m=0.0,
                oracle_mapping_error_m=0.0,
            )

        with self.assertRaisesRegex(ValueError, "finite"):
            exporter.sdf_error_budget(
                spacing_m=0.004,
                sweep_sample_error_m=0.0,
                sign_error_m=float("inf"),
                mesh_error_m=0.0,
                oracle_mapping_error_m=0.0,
            )

        with self.assertRaisesRegex(ValueError, "safety_margin_m"):
            exporter.effective_margin(float("nan"), {"e_total_m": 0.0})

    def test_nonfinite_grid_spacing_fails_closed(self) -> None:
        class Mesh:
            is_watertight = True
            bounds = np.asarray([[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]])

        with self.assertRaisesRegex(ValueError, "spacing_m"):
            exporter.signed_distance_grid(
                Mesh(),
                spacing_m=float("nan"),
                narrow_band_m=0.1,
                max_cells=1_000,
                query_batch_size=10,
                group_label="test-group",
            )

    def test_nonfinite_signed_distances_fail_closed(self) -> None:
        class Nearest:
            def on_surface(self, points):
                distances = np.full(points.shape[0], np.inf)
                return points, distances, np.zeros(points.shape[0], dtype=int)

        class Mesh:
            is_watertight = True
            bounds = np.asarray([[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]])
            nearest = Nearest()

            def contains(self, points):
                return np.zeros(points.shape[0], dtype=bool)

        with self.assertRaisesRegex(ValueError, "finite"):
            exporter.signed_distance_grid(
                Mesh(),
                spacing_m=1.0,
                narrow_band_m=0.0,
                max_cells=8,
                query_batch_size=10,
                group_label="test-group",
            )


if __name__ == "__main__":
    unittest.main()
