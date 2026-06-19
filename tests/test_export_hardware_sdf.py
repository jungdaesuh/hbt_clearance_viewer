"""Contract tests for the hardware SDF exporter."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import numpy as np

VIEWER_ROOT = Path(__file__).resolve().parents[1]
TOOLS_ROOT = VIEWER_ROOT / "tools"
if str(TOOLS_ROOT) not in sys.path:
    sys.path.insert(0, str(TOOLS_ROOT))

import export_hardware_sdf as exporter  # noqa: E402


class Mesh:
    def __init__(self, *, watertight: bool) -> None:
        self.is_watertight = watertight
        self.is_winding_consistent = watertight
        self.faces = np.zeros((2, 3), dtype=int)
        self.vertices = np.zeros((4, 3), dtype=float)
        self.bounds = np.asarray([[0.0, 0.0, 0.0], [1.0, 2.0, 3.0]])
        self.edges_unique_length = np.asarray([0.25, 0.5, 1.0])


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

    def test_diagnostics_record_every_static_hardware_role(self) -> None:
        represented_meshes = {
            label: (nodes, Mesh(watertight=label != "shells"))
            for label, nodes in exporter.SDF_GROUPS.items()
        }

        diagnostics = exporter.hardware_sdf_diagnostics(
            represented_meshes=represented_meshes,
            static_hardware_keys=exporter.load_static_hardware_keys(),
        )
        groups = {group["label"]: group for group in diagnostics["groups"]}

        self.assertEqual(
            groups["shells"]["role"],
            exporter.REPRESENTED_SDF_ROLE,
        )
        self.assertFalse(groups["shells"]["exportable"])
        self.assertEqual(
            groups["shells"]["field_kind"],
            exporter.SIGN_AMBIGUOUS_FIELD_KIND,
        )
        self.assertEqual(
            groups["sensors"]["field_kind"],
            exporter.SIGNED_FIELD_KIND,
        )
        self.assertEqual(
            groups["sensors"]["mesh_quality"]["smallest_edge_length_m"],
            0.25,
        )
        self.assertEqual(
            groups["vessel"]["role"],
            exporter.COVERED_BY_OTHER_IN_LOOP_ROLE,
        )
        self.assertEqual(
            groups["frame"]["role"],
            exporter.DOCUMENTED_GATE_ONLY_ROLE,
        )
        self.assertEqual(
            groups["sample"]["role"],
            exporter.DOCUMENTED_GATE_ONLY_ROLE,
        )
        self.assertEqual(
            diagnostics["summary"]["non_watertight_represented_groups"],
            ["shells"],
        )

    def test_represented_mesh_validation_reports_all_non_watertight_groups(self) -> None:
        represented_meshes = {
            "shells": (("shells",), Mesh(watertight=False)),
            "sensors": (("sensors_PA",), Mesh(watertight=False)),
            "solenoid": (("mounts_HFS_sol",), Mesh(watertight=True)),
        }

        with self.assertRaisesRegex(ValueError, "shells.*sensors"):
            exporter.validate_represented_meshes_exportable(represented_meshes)

    def test_diagnostics_include_extra_represented_group_quality(self) -> None:
        represented_meshes = {
            label: (nodes, Mesh(watertight=True))
            for label, nodes in exporter.SDF_GROUPS.items()
        }
        represented_meshes["future-group"] = (
            ("future_node",),
            Mesh(watertight=False),
        )

        diagnostics = exporter.hardware_sdf_diagnostics(
            represented_meshes=represented_meshes,
            static_hardware_keys=exporter.load_static_hardware_keys(),
        )
        groups = {group["label"]: group for group in diagnostics["groups"]}

        self.assertEqual(
            diagnostics["summary"]["extra_represented_groups"],
            ["future-group"],
        )
        self.assertIn(
            "future-group",
            diagnostics["summary"]["non_watertight_represented_groups"],
        )
        self.assertEqual(
            groups["future-group"]["role"],
            exporter.EXTRA_REPRESENTED_SDF_ROLE,
        )
        self.assertEqual(
            groups["future-group"]["field_kind"],
            exporter.SIGN_AMBIGUOUS_FIELD_KIND,
        )

    def test_diagnostics_json_writer_creates_parent_directory(self) -> None:
        represented_meshes = {
            label: (nodes, Mesh(watertight=True))
            for label, nodes in exporter.SDF_GROUPS.items()
        }
        diagnostics = exporter.hardware_sdf_diagnostics(
            represented_meshes=represented_meshes,
            static_hardware_keys=exporter.load_static_hardware_keys(),
        )

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "nested" / "hardware_sdf_diagnostics.json"
            exporter.write_hardware_sdf_diagnostics(path, diagnostics)
            self.assertEqual(
                path.read_text().count("hardware_sdf_mesh_diagnostics"),
                1,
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

    def test_manifest_records_per_group_spacing_storage_contract(self) -> None:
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
                "mesh_quality": {"watertight": True, "winding_consistent": True},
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
            storage_kind=exporter.SPARSE_NARROW_BAND_SHELL_STORAGE_KIND,
            per_group_spacing_policy_m={
                "sensors": 0.004,
                "solenoid": 0.05,
            },
        )

        self.assertEqual(
            manifest["storage_kind"],
            exporter.SPARSE_NARROW_BAND_SHELL_STORAGE_KIND,
        )
        self.assertEqual(manifest["spacing_mode"], "per_group")
        self.assertEqual(
            manifest["per_group_spacing_policy"],
            {"sensors": 0.004, "solenoid": 0.05},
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

    def test_sweep_spacing_dispatch_uses_suffixed_manifest_data_paths(self) -> None:
        args = SimpleNamespace(
            glb=Path("hbt_assembly.glb"),
            static_hardware_keys=Path("static_hardware_keys.json"),
            spacing_mm=4.0,
            sweep_spacing_mm=[4.0, 2.5],
            diagnostics_json=Path("out") / "hardware_sdf_diagnostics.json",
            out_manifest=Path("out") / "hardware_sdf.json",
            out_data=Path("out") / "hardware_sdf.npz",
        )
        represented_meshes = {
            "sensors": (("sensors_PA",), Mesh(watertight=True)),
        }
        captured: list[tuple[float, Path, Path]] = []

        def capture_export(**kwargs) -> None:
            captured.append(
                (
                    kwargs["spacing_mm"],
                    kwargs["out_manifest"],
                    kwargs["out_data"],
                )
            )

        fake_trimesh = SimpleNamespace(load=lambda _path, force: object())
        with (
            patch.dict(sys.modules, {"trimesh": fake_trimesh}),
            patch.object(exporter, "world_meshes", return_value={}),
            patch.object(
                exporter,
                "represented_group_meshes",
                return_value=represented_meshes,
            ),
            patch.object(
                exporter,
                "load_static_hardware_keys",
                return_value=["sensors"],
            ),
            patch.object(exporter, "hardware_sdf_diagnostics", return_value={}),
            patch.object(exporter, "write_hardware_sdf_diagnostics") as write_diag,
            patch.object(exporter, "validate_static_hardware_coverage") as validate,
            patch.object(exporter, "validate_represented_meshes_exportable"),
            patch.object(exporter, "export_hardware_sdf_at_spacing", capture_export),
        ):
            exporter.export_hardware_sdf(args)

        self.assertEqual(
            captured,
            [
                (
                    4.0,
                    Path("out") / "hardware_sdf_4mm.json",
                    Path("out") / "hardware_sdf_4mm.npz",
                ),
                (
                    2.5,
                    Path("out") / "hardware_sdf_2p5mm.json",
                    Path("out") / "hardware_sdf_2p5mm.npz",
                ),
            ],
        )
        write_diag.assert_called_once_with(args.diagnostics_json, {})
        validate.assert_called_once()

    def test_sweep_spacing_preflight_rejects_late_invalid_spacing_before_export(
        self,
    ) -> None:
        args = SimpleNamespace(
            glb=Path("hbt_assembly.glb"),
            static_hardware_keys=Path("static_hardware_keys.json"),
            spacing_mm=4.0,
            sweep_spacing_mm=[4.0, float("nan")],
            diagnostics_json=Path("out") / "hardware_sdf_diagnostics.json",
            out_manifest=Path("out") / "hardware_sdf.json",
            out_data=Path("out") / "hardware_sdf.npz",
        )

        with (
            self.assertRaisesRegex(ValueError, "spacing_mm"),
            patch.object(exporter, "export_hardware_sdf_at_spacing") as export_one,
        ):
            exporter.export_hardware_sdf(args)

        export_one.assert_not_called()

    def test_per_group_spacing_preflight_rejects_sweep_mode(self) -> None:
        args = SimpleNamespace(
            spacing_mm=4.0,
            sweep_spacing_mm=[4.0, 50.0],
            per_group_spacing=["sensors=4.0"],
        )

        with self.assertRaisesRegex(ValueError, "--per-group-spacing"):
            exporter.requested_spacing_mm(args)

    def test_per_group_spacing_dispatch_threads_export_policy(self) -> None:
        args = SimpleNamespace(
            glb=Path("hbt_assembly.glb"),
            static_hardware_keys=Path("static_hardware_keys.json"),
            spacing_mm=4.0,
            sweep_spacing_mm=None,
            per_group_spacing=["sensors=4.0", "solenoid=50.0"],
            diagnostics_json=Path("out") / "hardware_sdf_diagnostics.json",
            out_manifest=Path("out") / "hardware_sdf.json",
            out_data=Path("out") / "hardware_sdf.npz",
        )
        represented_meshes = {
            "sensors": (("sensors_PA",), Mesh(watertight=True)),
            "solenoid": (("mounts_HFS_sol",), Mesh(watertight=True)),
        }
        captured: list[dict[str, float]] = []

        def capture_export(**kwargs) -> None:
            captured.append(dict(kwargs["per_group_spacing_mm"]))

        fake_trimesh = SimpleNamespace(load=lambda _path, force: object())
        with (
            patch.dict(sys.modules, {"trimesh": fake_trimesh}),
            patch.object(exporter, "world_meshes", return_value={}),
            patch.object(
                exporter,
                "represented_group_meshes",
                return_value=represented_meshes,
            ),
            patch.object(
                exporter,
                "load_static_hardware_keys",
                return_value=["sensors", "solenoid"],
            ),
            patch.object(exporter, "hardware_sdf_diagnostics", return_value={}),
            patch.object(exporter, "write_hardware_sdf_diagnostics"),
            patch.object(exporter, "validate_static_hardware_coverage"),
            patch.object(exporter, "validate_represented_meshes_exportable"),
            patch.object(exporter, "export_hardware_sdf_at_spacing", capture_export),
        ):
            exporter.export_hardware_sdf(args)

        self.assertEqual(captured, [{"sensors": 4.0, "solenoid": 50.0}])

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
