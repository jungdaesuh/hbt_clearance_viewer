"""Contract tests for the read-only viewer disk-usage audit."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


TOOLS_ROOT = Path(__file__).resolve().parents[1] / "tools"
MODULE_PATH = TOOLS_ROOT / "audit_disk_usage.py"
if str(TOOLS_ROOT) not in sys.path:
    sys.path.insert(0, str(TOOLS_ROOT))

import audit_disk_usage


def write_file(path: Path, contents: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(contents)


def usage_for(paths: list[Path]) -> dict[str, int]:
    return {
        "files": len(paths),
        "symlinks": 0,
        "path_apparent_bytes": sum(path.stat().st_size for path in paths),
        "physical_allocated_bytes": sum(path.stat().st_blocks * 512 for path in paths),
    }


class AuditDiskUsageTests(unittest.TestCase):
    def test_report_separates_protected_build_distribution_and_total_usage(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_directory:
            root = Path(temporary_directory)
            build_paths = [
                root / "target/debug/viewer",
                root / "target/wasm32-unknown-unknown/debug/viewer.wasm",
                root / "target/.rustc_info.json",
            ]
            dist_paths = [root / "dist/macos/viewer.dmg"]
            for index, path in enumerate(build_paths + dist_paths, 1):
                write_file(path, b"x" * index)

            report = audit_disk_usage.audit_disk_usage(root)

            self.assertEqual(
                report["protected_target_exceptions"]["usage"], usage_for([])
            )
            self.assertEqual(
                report["build_output_allowlist"]["usage"], usage_for(build_paths)
            )
            self.assertEqual(
                report["distribution_outputs"]["usage"], usage_for(dist_paths)
            )
            self.assertEqual(
                report["audited_target_and_dist_total"]["usage"],
                usage_for(build_paths + dist_paths),
            )
            self.assertEqual(report["protected_target_exceptions"]["roots"], [])
            self.assertEqual(
                report["scope"], "target allowlist and distribution outputs only"
            )

    def test_unexpected_target_entry_fails_loudly(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_directory:
            root = Path(temporary_directory)
            write_file(root / "target/unapproved_evidence/Cargo.toml", b"[package]")

            with self.assertRaisesRegex(
                audit_disk_usage.AuditError,
                "unexpected source or evidence under target",
            ):
                audit_disk_usage.audit_disk_usage(root)

    def test_former_protected_target_roots_are_rejected(self) -> None:
        for name in ("eqdsk_lcfs", "manual_smoke", "umbilic_numbers_probe"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as temporary_directory:
                root = Path(temporary_directory)
                write_file(root / "target" / name / "evidence.json", b"evidence")
                with self.assertRaisesRegex(
                    audit_disk_usage.AuditError,
                    "unexpected source or evidence under target",
                ):
                    audit_disk_usage.audit_disk_usage(root)

    def test_symlink_is_counted_without_following_its_target(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_directory:
            root = Path(temporary_directory)
            outside = root / "outside.bin"
            write_file(outside, b"outside")
            target = root / "target/debug"
            target.mkdir(parents=True)
            os.symlink(outside, target / "link.bin")

            report = audit_disk_usage.audit_disk_usage(root)

            self.assertEqual(report["build_output_allowlist"]["usage"]["files"], 0)
            self.assertEqual(report["build_output_allowlist"]["usage"]["symlinks"], 1)
            self.assertEqual(
                report["build_output_allowlist"]["usage"]["path_apparent_bytes"],
                os.lstat(target / "link.bin").st_size,
            )

    def test_hardlink_allocation_is_owned_once_by_build_category(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_directory:
            root = Path(temporary_directory)
            build_path = root / "target/debug/shared.bin"
            dist_path = root / "dist/macos/shared.bin"
            write_file(build_path, b"shared allocation")
            dist_path.parent.mkdir(parents=True)
            os.link(build_path, dist_path)

            report = audit_disk_usage.audit_disk_usage(root)
            allocation = build_path.stat().st_blocks * 512
            apparent = build_path.stat().st_size

            self.assertEqual(
                report["build_output_allowlist"]["usage"]["physical_allocated_bytes"],
                allocation,
            )
            self.assertEqual(
                report["distribution_outputs"]["usage"]["physical_allocated_bytes"],
                0,
            )
            self.assertEqual(
                report["audited_target_and_dist_total"]["usage"]["path_apparent_bytes"],
                apparent * 2,
            )
            self.assertEqual(
                report["audited_target_and_dist_total"]["usage"]["physical_allocated_bytes"],
                allocation,
            )
            self.assertEqual(
                report["physical_allocation_owner_order"][1],
                "build_output_allowlist",
            )

    def test_symlinked_root_component_is_rejected_without_resolution(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_directory:
            root = Path(temporary_directory)
            real_root = root / "real_root"
            real_root.mkdir()
            symlink_root = root / "symlink_root"
            os.symlink(real_root, symlink_root)

            with self.assertRaisesRegex(
                audit_disk_usage.AuditError, "symlinked root component"
            ):
                audit_disk_usage.audit_disk_usage(symlink_root)

    def test_cli_output_is_deterministic_json(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_directory:
            root = Path(temporary_directory)
            write_file(root / "target/release/viewer", b"release")
            write_file(root / "dist/windows/viewer.zip", b"archive")

            completed = subprocess.run(
                [sys.executable, str(MODULE_PATH), str(root)],
                check=True,
                capture_output=True,
                text=True,
            )

            self.assertEqual(completed.stderr, "")
            self.assertEqual(
                completed.stdout,
                json.dumps(
                    audit_disk_usage.audit_disk_usage(root), indent=2, sort_keys=True
                )
                + "\n",
            )


if __name__ == "__main__":
    unittest.main()
