"""Contract tests for the hardware SDF exporter."""

from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from collections.abc import Mapping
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


class TriangleMesh:
    is_watertight = True
    is_winding_consistent = True
    vertices = np.asarray(
        [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        ],
        dtype=np.float64,
    )
    faces = np.asarray([[0, 1, 2]], dtype=np.int64)
    bounds = np.asarray([[0.0, 0.0, 0.0], [1.0, 1.0, 0.0]], dtype=np.float64)
    edges_unique_length = np.asarray([1.0, 1.0, 2.0 ** 0.5], dtype=np.float64)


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

    def test_resolve_group_nodes_expands_split_solid_nodes(self) -> None:
        meshes = {
            "remc_end_flange__solid_001": Mesh(watertight=True),
            "remc_end_flange__solid_000": Mesh(watertight=True),
            "remc_mid_chamber": Mesh(watertight=True),
        }

        self.assertEqual(
            exporter.resolve_group_nodes(
                meshes,
                ("remc_end_flange", "remc_mid_chamber"),
            ),
            (
                "remc_end_flange__solid_000",
                "remc_end_flange__solid_001",
                "remc_mid_chamber",
            ),
        )

    def test_resolve_group_nodes_rejects_aggregate_and_split_duplicate(self) -> None:
        meshes = {
            "remc_end_flange": Mesh(watertight=True),
            "remc_end_flange__solid_000": Mesh(watertight=True),
        }

        with self.assertRaisesRegex(ValueError, "double-count"):
            exporter.resolve_group_nodes(meshes, ("remc_end_flange",))

    def test_group_mesh_uses_component_union_for_watertight_split_nodes(self) -> None:
        meshes = {
            "remc_end_flange__solid_000": Mesh(watertight=True),
            "remc_end_flange__solid_001": Mesh(watertight=True),
        }
        fake_trimesh = SimpleNamespace(
            util=SimpleNamespace(concatenate=lambda _meshes: object())
        )

        with patch.dict(sys.modules, {"trimesh": fake_trimesh}):
            mesh = exporter.group_mesh(meshes, ("remc_end_flange",))

        self.assertIsInstance(mesh, exporter.ComponentUnionMesh)
        self.assertEqual(mesh.component_count, 2)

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
        self.assertEqual(manifest["sign_convention"], exporter.SDF_SIGN_CONVENTION)
        self.assertEqual(manifest["margin_convention"], exporter.SDF_MARGIN_CONVENTION)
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

    def test_manifest_records_per_group_dense_bbox_storage_contract(self) -> None:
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
            storage_kind=exporter.PER_GROUP_DENSE_BBOX_STORAGE_KIND,
            per_group_spacing_policy_m={
                "sensors": 0.004,
                "solenoid": 0.05,
            },
        )

        self.assertEqual(
            manifest["storage_kind"],
            exporter.PER_GROUP_DENSE_BBOX_STORAGE_KIND,
        )
        self.assertEqual(manifest["spacing_mode"], "per_group")
        self.assertEqual(
            manifest["per_group_spacing_policy"],
            {"sensors": 0.004, "solenoid": 0.05},
        )

    def test_manifest_records_sparse_narrow_band_storage_contract(self) -> None:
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
                "storage_layout": exporter.SPARSE_NARROW_BAND_SHELL_LAYOUT,
                "sparse_indices_key": f"{exporter.field_key(label)}_sparse_indices",
                "sparse_values_key": f"{exporter.field_key(label)}_sparse_values",
                "stored_cell_count": 2,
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
            storage_layout=exporter.SPARSE_NARROW_BAND_SHELL_LAYOUT,
            per_group_spacing_policy_m={"sensors": 0.004},
        )

        self.assertEqual(
            manifest["storage_kind"],
            exporter.SPARSE_NARROW_BAND_SHELL_STORAGE_KIND,
        )
        self.assertEqual(
            manifest["storage_layout"],
            exporter.SPARSE_NARROW_BAND_SHELL_LAYOUT,
        )
        self.assertEqual(manifest["spacing_mode"], "per_group")

    def test_manifest_records_sparse_shell_storage_contract(self) -> None:
        error_budget = exporter.sdf_error_budget(
            spacing_m=0.004,
            sweep_sample_error_m=0.0,
            sign_error_m=0.0,
            mesh_error_m=0.0,
            oracle_mapping_error_m=0.0,
        )
        groups = [
            {
                "label": "sensors",
                "field_key": "sensors",
                "origin_m": [0.0, 0.0, 0.0],
                "spacing_m": 0.004,
                "shape": [2, 2, 2],
                "storage_layout": exporter.SPARSE_NARROW_BAND_SHELL_LAYOUT,
                "sparse_indices_key": "sensors_sparse_indices",
                "sparse_values_key": "sensors_sparse_values",
                "stored_cell_count": 3,
                "dense_cell_count": 8,
                "sign_method": exporter.SIGN_METHOD,
                "effective_margin_m": exporter.effective_margin(
                    0.008, error_budget
                ),
                "mesh_quality": {"watertight": True, "winding_consistent": True},
            }
        ]

        manifest = exporter.build_manifest(
            data_file=Path("hardware_sdf.npz"),
            data_sha256="0" * 64,
            glb_path=Path("/cad/hbt_assembly.glb"),
            glb_sha256="1" * 64,
            groups=groups,
            static_hardware_keys=["sensors"],
            spacing_m=0.004,
            narrow_band_m=0.035,
            safety_margin_m=0.008,
            error_budget_m=error_budget,
            exporter_commit="abc123",
            storage_kind=exporter.SPARSE_NARROW_BAND_SHELL_STORAGE_KIND,
            storage_layout=exporter.SPARSE_NARROW_BAND_SHELL_LAYOUT,
            per_group_spacing_policy_m={"sensors": 0.004},
        )

        self.assertEqual(
            manifest["storage_kind"],
            exporter.SPARSE_NARROW_BAND_SHELL_STORAGE_KIND,
        )
        self.assertEqual(
            manifest["storage_layout"],
            exporter.SPARSE_NARROW_BAND_SHELL_LAYOUT,
        )
        self.assertEqual(
            manifest["groups"][0]["sparse_indices_key"],
            "sensors_sparse_indices",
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

    def test_sparse_signed_distance_shell_stores_index_value_payload(self) -> None:
        def signed_plane_values(_mesh, points, _batch_size):
            return points[:, 2]

        with patch.object(exporter, "_signed_surface_values", signed_plane_values):
            shell = exporter.sparse_signed_distance_shell(
                TriangleMesh(),
                spacing_m=0.5,
                narrow_band_m=0.1,
                max_cells=20,
                query_batch_size=4,
                group_label="triangle",
            )

        self.assertEqual(shell.shape, (4, 4, 2))
        self.assertEqual(shell.dense_cell_count, 32)
        self.assertLess(shell.indices.shape[0], shell.dense_cell_count)
        self.assertEqual(shell.indices.dtype, np.int32)
        self.assertEqual(shell.values.dtype, np.float32)
        self.assertEqual(shell.indices.shape[1], 3)
        self.assertTrue(np.all(np.abs(shell.values) <= 0.1 + 1.0e-12))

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
            mesh_error_mm=0.0,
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
            mesh_error_mm=0.0,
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
            mesh_error_mm=0.0,
            diagnostics_json=Path("out") / "hardware_sdf_diagnostics.json",
            out_manifest=Path("out") / "hardware_sdf.json",
            out_data=Path("out") / "hardware_sdf.npz",
            repair_nonwatertight=False,
        )
        represented_meshes = {
            "sensors": (("sensors_PA",), Mesh(watertight=True)),
            "solenoid": (("mounts_HFS_sol",), Mesh(watertight=True)),
        }
        captured: list[Mapping[str, float]] = []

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
                "prepare_represented_meshes_for_export",
                return_value=(represented_meshes, {}),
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

    def test_sparse_export_writes_sparse_npz_members_and_manifest_contract(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            glb = root / "hbt_assembly.glb"
            glb.write_bytes(b"synthetic glb")
            out_manifest = root / "hardware_sdf.json"
            out_data = root / "hardware_sdf.npz"
            args = SimpleNamespace(
                glb=glb,
                narrow_band_mm=100.0,
                safety_margin_mm=1.0,
                sweep_sample_error_mm=0.0,
                sign_error_mm=0.0,
                mesh_error_mm=0.0,
                oracle_mapping_error_mm=0.0,
                max_cells_per_group=3_000,
                query_batch_size=64,
                sparse_narrow_band_shell=True,
            )

            def signed_plane_values(_mesh, points, _batch_size):
                return 2.0 * points[:, 2]

            with (
                patch.object(exporter, "_signed_surface_values", signed_plane_values),
                patch.object(exporter, "source_commit", return_value="abc123"),
            ):
                exporter.export_hardware_sdf_at_spacing(
                    args=args,
                    represented_meshes={
                        "sensors": (("sensors_PA",), TriangleMesh()),
                    },
                    static_hardware_keys=["sensors"],
                    spacing_mm=50.0,
                    out_manifest=out_manifest,
                    out_data=out_data,
                    per_group_spacing_mm={"sensors": 50.0},
                )

            manifest = json.loads(out_manifest.read_text())
            with np.load(out_data) as payload:
                payload_keys = set(payload.files)
                indices = payload["sensors_sparse_indices"]
                values = payload["sensors_sparse_values"]

            self.assertEqual(
                manifest["storage_kind"],
                exporter.SPARSE_NARROW_BAND_SHELL_STORAGE_KIND,
            )
            self.assertEqual(
                manifest["storage_layout"],
                exporter.SPARSE_NARROW_BAND_SHELL_LAYOUT,
            )
            self.assertEqual(manifest["spacing_mode"], "per_group")
            self.assertEqual(payload_keys, {"sensors_sparse_indices", "sensors_sparse_values"})
            group = manifest["groups"][0]
            self.assertEqual(
                group["storage_layout"],
                exporter.SPARSE_NARROW_BAND_SHELL_LAYOUT,
            )
            self.assertEqual(group["sparse_indices_key"], "sensors_sparse_indices")
            self.assertEqual(group["sparse_values_key"], "sensors_sparse_values")
            self.assertEqual(group["stored_cell_count"], int(indices.shape[0]))
            self.assertEqual(group["sparse_default_value_m"], group["effective_margin_m"])
            self.assertLess(group["stored_cell_count"], group["dense_cell_count"])
            self.assertEqual(indices.dtype, np.int32)
            self.assertEqual(values.dtype, np.float32)

    def test_repair_mode_threads_repair_metadata_to_diagnostics_and_manifest(
        self,
    ) -> None:
        args = SimpleNamespace(
            glb=Path("hbt_assembly.glb"),
            static_hardware_keys=Path("static_hardware_keys.json"),
            spacing_mm=4.0,
            sweep_spacing_mm=None,
            mesh_error_mm=10.0,
            diagnostics_json=Path("out") / "hardware_sdf_diagnostics.json",
            out_manifest=Path("out") / "hardware_sdf.json",
            out_data=Path("out") / "hardware_sdf.npz",
            repair_nonwatertight=True,
        )
        original_meshes = {"shells": (("shells",), Mesh(watertight=False))}
        repaired_meshes = {"shells": (("shells",), Mesh(watertight=True))}
        repairs = {
            "shells": {
                "method": exporter.REPAIR_METHOD,
                "mesh_error_budget_m": 0.01,
            },
        }
        diagnostics_kwargs: dict[str, object] = {}
        export_repairs: list[Mapping[str, Mapping[str, object]] | None] = []

        def capture_diagnostics(**kwargs):
            diagnostics_kwargs.update(kwargs)
            return {}

        def capture_export(**kwargs) -> None:
            export_repairs.append(kwargs["mesh_repairs"])

        fake_trimesh = SimpleNamespace(load=lambda _path, force: object())
        with (
            patch.dict(sys.modules, {"trimesh": fake_trimesh}),
            patch.object(exporter, "world_meshes", return_value={}),
            patch.object(
                exporter,
                "represented_group_meshes",
                return_value=original_meshes,
            ),
            patch.object(
                exporter,
                "prepare_represented_meshes_for_export",
                return_value=(repaired_meshes, repairs),
            ) as prepare,
            patch.object(
                exporter,
                "load_static_hardware_keys",
                return_value=["shells"],
            ),
            patch.object(exporter, "hardware_sdf_diagnostics", capture_diagnostics),
            patch.object(exporter, "write_hardware_sdf_diagnostics"),
            patch.object(exporter, "validate_static_hardware_coverage"),
            patch.object(exporter, "validate_represented_meshes_exportable"),
            patch.object(exporter, "export_hardware_sdf_at_spacing", capture_export),
        ):
            exporter.export_hardware_sdf(args)

        prepare.assert_called_once_with(
            original_meshes,
            repair_nonwatertight=True,
            mesh_error_budget_m=0.01,
        )
        self.assertEqual(diagnostics_kwargs["mesh_repairs"], repairs)
        self.assertEqual(export_repairs, [repairs])

    @unittest.skipUnless(
        importlib.util.find_spec("trimesh") is not None
        and importlib.util.find_spec("rtree") is not None,
        "trimesh and rtree are required for geometric repair validation",
    )
    def test_repair_nonwatertight_mesh_fills_hole_with_budgeted_provenance(
        self,
    ) -> None:
        import trimesh

        mesh = trimesh.creation.box(extents=(1.0, 1.0, 1.0))
        mesh.update_faces(np.arange(len(mesh.faces)) != 0)
        mesh.remove_unreferenced_vertices()
        self.assertFalse(mesh.is_watertight)

        repaired, metadata = exporter.repair_nonwatertight_mesh_for_sdf(
            label="open-box",
            mesh=mesh,
            mesh_error_budget_m=2.0,
        )

        self.assertTrue(repaired.is_watertight)
        self.assertIsNotNone(metadata)
        self.assertEqual(metadata["method"], exporter.REPAIR_METHOD)
        self.assertGreaterEqual(metadata["max_centroid_surface_drift_m"], 0.0)
        self.assertLessEqual(metadata["max_centroid_surface_drift_m"], 2.0)

    @unittest.skipUnless(
        importlib.util.find_spec("trimesh") is not None
        and importlib.util.find_spec("rtree") is not None,
        "trimesh and rtree are required for geometric repair validation",
    )
    def test_repair_nonwatertight_mesh_rejects_over_budget_hole_fill(self) -> None:
        import trimesh

        mesh = trimesh.creation.box(extents=(1.0, 1.0, 1.0))
        mesh.update_faces(np.arange(len(mesh.faces)) != 0)
        mesh.remove_unreferenced_vertices()

        with self.assertRaisesRegex(ValueError, "above --mesh-error-mm budget"):
            exporter.repair_nonwatertight_mesh_for_sdf(
                label="open-box",
                mesh=mesh,
                mesh_error_budget_m=0.0,
            )

    @unittest.skipUnless(
        (
            importlib.util.find_spec("trimesh") is not None
            and importlib.util.find_spec("rtree") is not None
            and importlib.util.find_spec("igl") is not None
        ),
        "trimesh, rtree, and igl are required for component-union validation",
    )
    def test_component_union_preparation_preserves_independent_watertight_parts(
        self,
    ) -> None:
        import trimesh

        left = trimesh.creation.box(extents=(0.5, 0.5, 0.5))
        left.apply_translation((-1.0, 0.0, 0.0))
        right = trimesh.creation.box(extents=(0.5, 0.5, 0.5))
        right.apply_translation((1.0, 0.0, 0.0))
        redundant_triangle = trimesh.Trimesh(
            vertices=left.vertices[left.faces[0]].copy(),
            faces=np.asarray([[0, 1, 2]], dtype=np.int64),
            process=False,
        )
        mesh = trimesh.util.concatenate([left, right, redundant_triangle])
        self.assertFalse(mesh.is_watertight)

        prepared, metadata = exporter.prepare_nonwatertight_mesh_for_sdf(
            label="two-boxes",
            mesh=mesh,
            mesh_error_budget_m=1.0e-6,
        )

        self.assertIsInstance(prepared, exporter.ComponentUnionMesh)
        self.assertEqual(
            exporter.sign_method_for_mesh(prepared),
            exporter.COMPONENT_UNION_SIGN_METHOD,
        )
        self.assertEqual(metadata["method"], exporter.COMPONENT_UNION_METHOD)
        self.assertEqual(metadata["export_component_count"], 2)
        self.assertEqual(metadata["discarded_single_triangle_components"], 1)
        values = exporter._signed_surface_values(
            prepared,
            np.asarray(
                [
                    [-1.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0],
                ],
                dtype=np.float64,
            ),
            batch_size=2,
        )
        self.assertLess(values[0], 0.0)
        self.assertLess(values[1], 0.0)
        self.assertGreater(values[2], 0.0)

    @unittest.skipUnless(
        importlib.util.find_spec("trimesh") is not None
        and importlib.util.find_spec("igl") is not None,
        "trimesh and igl are required for real-mesh signed-distance validation",
    )
    def test_signed_distance_grid_uses_real_mesh_backend(self) -> None:
        import trimesh

        mesh = trimesh.creation.box(extents=(2.0, 2.0, 2.0))

        grid, origin = exporter.signed_distance_grid(
            mesh,
            spacing_m=1.0,
            narrow_band_m=1.0,
            max_cells=125,
            query_batch_size=8,
            group_label="box",
        )

        self.assertEqual(origin.tolist(), [-2.0, -2.0, -2.0])
        self.assertLess(grid[2, 2, 2], 0.0)
        self.assertGreater(grid[0, 0, 0], 0.0)

    @unittest.skipUnless(
        importlib.util.find_spec("trimesh") is not None
        and importlib.util.find_spec("igl") is not None,
        "trimesh and igl are required for sparse signed-distance validation",
    )
    def test_sparse_signed_distance_shell_stores_subset_of_grid(self) -> None:
        import trimesh

        mesh = trimesh.creation.box(extents=(2.0, 2.0, 2.0))

        shell = exporter.sparse_signed_distance_shell(
            mesh,
            spacing_m=1.0,
            narrow_band_m=1.0,
            max_cells=125,
            query_batch_size=8,
            group_label="box",
        )

        self.assertEqual(shell.origin.tolist(), [-2.0, -2.0, -2.0])
        self.assertEqual(shell.shape, (5, 5, 5))
        self.assertGreater(shell.indices.shape[0], 0)
        self.assertLess(shell.indices.shape[0], shell.dense_cell_count)
        self.assertEqual(shell.indices.shape[1], 3)
        self.assertEqual(shell.values.shape, (shell.indices.shape[0],))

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
