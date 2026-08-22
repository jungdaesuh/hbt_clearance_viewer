"""Contract tests for the hardware point-cloud exporter."""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import sys
import unittest
from pathlib import Path

VIEWER_ROOT = Path(__file__).resolve().parents[1]
TOOLS_ROOT = VIEWER_ROOT / "tools"
if str(TOOLS_ROOT) not in sys.path:
    sys.path.insert(0, str(TOOLS_ROOT))

import export_hardware_keepout as exporter  # noqa: E402


def canonical_groups() -> list[dict[str, object]]:
    return [
        {"label": label, "nodes": nodes, "point_count": 0, "points": []}
        for label, nodes in exporter.GROUPS.items()
    ]


class HardwareKeepoutExporterContractTests(unittest.TestCase):
    def test_default_margin_matches_imported_hardware_contract(self) -> None:
        args = exporter.build_arg_parser().parse_args([])

        self.assertEqual(args.safety_margin_mm, exporter.DEFAULT_SAFETY_MARGIN_MM)
        self.assertEqual(args.safety_margin_mm, 5.0)

    def test_explicit_half_millimetre_margin_sets_exact_threshold(self) -> None:
        args = exporter.build_arg_parser().parse_args(
            ["--safety-margin-mm", "0.5"]
        )

        self.assertEqual(args.safety_margin_mm, 0.5)
        self.assertAlmostEqual(
            exporter.recommended_min_distance_m(args.safety_margin_mm),
            0.024977496480645238,
            places=15,
        )

    def test_margin_rejects_nonpositive_and_nonfinite_values(self) -> None:
        for value in ("0", "-0.5", "nan", "inf", "-inf"):
            with self.subTest(value=value):
                with self.assertRaises(argparse.ArgumentTypeError):
                    exporter.positive_finite_millimetres(value)

    def test_payload_is_deterministic_for_identical_inputs(self) -> None:
        kwargs = {
            "spacing_m": 0.006,
            "safety_margin_mm": 0.5,
            "groups_out": canonical_groups(),
            "glb_sha256": "a" * 64,
            "cross_validated_against": "tools/reference.viewer.json",
            "generated_at_utc": "2026-07-29T00:00:00+00:00",
            "trimesh_version": "4.0",
        }

        first = exporter.build_keepout_payload(**kwargs)
        second = exporter.build_keepout_payload(**kwargs)

        self.assertEqual(first, second)
        derivation = first["min_distance_derivation"]
        self.assertEqual(
            set(derivation),
            {
                "type_kk_centerline_support_kind",
                "type_kk_centerline_support_m",
                "safety_margin_mm",
                "safety_margin_m",
                "formula",
            },
        )
        self.assertEqual(derivation["safety_margin_m"], 0.0005)
        self.assertTrue(
            math.isclose(
                first["recommended_min_distance_m"],
                derivation["type_kk_centerline_support_m"]
                + derivation["safety_margin_m"],
                rel_tol=0.0,
                abs_tol=1e-15,
            )
        )
        self.assertEqual(
            first["provenance"]["hardware_contract"]["sha256"],
            exporter.hardware_contract_provenance()["sha256"],
        )

    def test_group_completeness_rejects_missing_or_reordered_groups(self) -> None:
        groups = canonical_groups()
        with self.assertRaisesRegex(ValueError, "canonical order"):
            exporter.validate_group_completeness(groups[:-1])
        with self.assertRaisesRegex(ValueError, "canonical order"):
            exporter.validate_group_completeness(list(reversed(groups)))

    def test_committed_keepout_header_matches_exporter_contract(self) -> None:
        keepout_path = VIEWER_ROOT / "tools" / "hardware_keepout.json"
        keepout = json.loads(keepout_path.read_text())
        expected_margin_mm = exporter.DEFAULT_SAFETY_MARGIN_MM
        self.assertAlmostEqual(
            keepout["recommended_min_distance_m"],
            exporter.recommended_min_distance_m(expected_margin_mm),
            places=15,
        )
        self.assertEqual(
            set(keepout["min_distance_derivation"]),
            {
                "type_kk_centerline_support_kind",
                "type_kk_centerline_support_m",
                "safety_margin_mm",
                "safety_margin_m",
                "formula",
            },
        )
        self.assertEqual(
            keepout["provenance"]["hardware_contract"]["sha256"],
            exporter.hardware_contract_provenance()["sha256"],
        )
        self.assertEqual(
            keepout["provenance"]["glb_sha256"],
            hashlib.sha256(exporter.GLB.read_bytes()).hexdigest(),
        )
        self.assertEqual(keepout["spacing_m"], 0.006)
        self.assertEqual(keepout["sampling_seed"], exporter.SEED)
        self.assertEqual(
            tuple(str(group["label"]) for group in keepout["groups"]),
            tuple(exporter.GROUPS),
        )


if __name__ == "__main__":
    unittest.main()
