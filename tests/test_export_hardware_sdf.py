"""Contract tests for the hardware SDF exporter."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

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
        groups = [
            {
                "label": label,
                "field_key": exporter.field_key(label),
                "origin_m": [0.0, 0.0, 0.0],
                "spacing_m": 0.004,
                "shape": [2, 2, 2],
                "sign_method": "unsigned_conservative",
                "effective_margin_m": 0.008,
                "mesh_quality": {
                    "watertight": False,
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
            effective_margin_m=0.008,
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
        self.assertEqual(len(manifest["groups"]), len(exporter.SDF_GROUPS))
        self.assertEqual(
            manifest["provenance"]["generator"],
            "tools/export_hardware_sdf.py",
        )


if __name__ == "__main__":
    unittest.main()
