"""Behavioral tests for the macOS packaging script using local command fakes."""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import time
import unittest
from pathlib import Path


VIEWER_ROOT = Path(__file__).resolve().parents[1]
PACKAGE_SCRIPT = VIEWER_ROOT / "tools" / "package_macos.sh"


class PackageMacosTests(unittest.TestCase):
    def test_success_replaces_final_artifacts_without_leaving_dmg_root(self) -> None:
        with package_fixture() as fixture:
            result = run_package(fixture)

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(
                (fixture.app_path / "Contents" / "MacOS" / "hbt-clearance-viewer").read_text(),
                "new-binary",
            )
            self.assertEqual(fixture.dmg_path.read_text(), "new-dmg")
            self.assert_hdiutil_verifies_staged_dmg(fixture)
            self.assertFalse((fixture.dist_root / "dmg-root").exists())
            self.assertFalse(fixture.lock_path.exists())
            self.assertEqual(list(fixture.dist_root.glob(".hbt-clearance-viewer-package.*")), [])

    def test_dmg_creation_failure_preserves_existing_final_artifacts(self) -> None:
        with package_fixture() as fixture:
            result = run_package(fixture, hdiutil_create_fails=True)

            self.assertNotEqual(result.returncode, 0)
            self.assertEqual((fixture.app_path / "old-marker").read_text(), "old-app")
            self.assertEqual(fixture.dmg_path.read_text(), "old-dmg")
            self.assertEqual((fixture.dist_root / "dmg-root" / "old-marker").read_text(), "old-staging")
            self.assertFalse(fixture.lock_path.exists())
            self.assertEqual(list(fixture.dist_root.glob(".hbt-clearance-viewer-package.*")), [])

    def test_dmg_verification_failure_preserves_existing_final_artifacts(self) -> None:
        with package_fixture() as fixture:
            result = run_package(fixture, hdiutil_verify_fails=True)

            self.assertNotEqual(result.returncode, 0)
            self.assertEqual((fixture.app_path / "old-marker").read_text(), "old-app")
            self.assertEqual(fixture.dmg_path.read_text(), "old-dmg")
            self.assert_hdiutil_verifies_staged_dmg(fixture)
            self.assertEqual((fixture.dist_root / "dmg-root" / "old-marker").read_text(), "old-staging")
            self.assertFalse(fixture.lock_path.exists())
            self.assertEqual(list(fixture.dist_root.glob(".hbt-clearance-viewer-package.*")), [])

    def test_publication_failure_restores_existing_final_artifacts(self) -> None:
        with package_fixture() as fixture:
            result = run_package(fixture, publication_fails=True)

            self.assertNotEqual(result.returncode, 0)
            self.assertEqual((fixture.app_path / "old-marker").read_text(), "old-app")
            self.assertEqual(fixture.dmg_path.read_text(), "old-dmg")
            self.assertEqual((fixture.dist_root / "dmg-root" / "old-marker").read_text(), "old-staging")
            self.assertFalse(fixture.lock_path.exists())
            self.assertEqual(list(fixture.dist_root.glob(".hbt-clearance-viewer-package.*")), [])

    def test_stale_lock_fails_loud_without_mutating_final_artifacts(self) -> None:
        with package_fixture() as fixture:
            fixture.lock_path.mkdir()

            result = run_package(fixture)

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("refusing to steal", result.stderr)
            self.assertEqual((fixture.app_path / "old-marker").read_text(), "old-app")
            self.assertEqual(fixture.dmg_path.read_text(), "old-dmg")
            self.assertEqual((fixture.dist_root / "dmg-root" / "old-marker").read_text(), "old-staging")
            self.assertTrue(fixture.lock_path.exists())
            self.assertFalse(fixture.hdiutil_log.exists())

    def test_concurrent_packager_fails_loud_while_the_lock_owner_runs(self) -> None:
        with package_fixture() as fixture:
            first = start_package(fixture, cargo_holds=True)
            wait_for_file(fixture.cargo_ready)

            second = run_package(fixture)

            self.assertNotEqual(second.returncode, 0)
            self.assertIn("refusing to steal", second.stderr)
            self.assertEqual((fixture.app_path / "old-marker").read_text(), "old-app")
            self.assertEqual(fixture.dmg_path.read_text(), "old-dmg")
            self.assertTrue(fixture.lock_path.exists())

            fixture.cargo_release.touch()
            first_stdout, first_stderr = first.communicate(timeout=5)

            self.assertEqual(first.returncode, 0, first_stdout + first_stderr)
            self.assertEqual(
                (fixture.app_path / "Contents" / "MacOS" / "hbt-clearance-viewer").read_text(),
                "new-binary",
            )
            self.assertEqual(fixture.dmg_path.read_text(), "new-dmg")
            self.assertFalse(fixture.lock_path.exists())
            self.assertFalse((fixture.dist_root / "dmg-root").exists())

    def test_term_after_old_app_moves_restores_the_prior_artifact_pair(self) -> None:
        with package_fixture() as fixture:
            result = run_package(fixture, publication_interrupts=True)

            self.assertEqual(result.returncode, 143, result.stderr)
            self.assertEqual((fixture.app_path / "old-marker").read_text(), "old-app")
            self.assertEqual(fixture.dmg_path.read_text(), "old-dmg")
            self.assertEqual((fixture.dist_root / "dmg-root" / "old-marker").read_text(), "old-staging")
            self.assertFalse(fixture.lock_path.exists())
            self.assertEqual(list(fixture.dist_root.glob(".hbt-clearance-viewer-package.*")), [])

    def test_staging_cleanup_failure_retains_lock_and_staging_after_publication(self) -> None:
        with package_fixture() as fixture:
            result = run_package(fixture, staging_cleanup_fails=True)

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("package staging cleanup failed", result.stderr)
            self.assertEqual(
                (fixture.app_path / "Contents" / "MacOS" / "hbt-clearance-viewer").read_text(),
                "new-binary",
            )
            self.assertEqual(fixture.dmg_path.read_text(), "new-dmg")
            self.assertTrue(fixture.lock_path.exists())
            self.assertNotEqual(list(fixture.dist_root.glob(".hbt-clearance-viewer-package.*")), [])

    def assert_hdiutil_verifies_staged_dmg(self, fixture: "PackageFixture") -> None:
        calls = [line.split("\t", maxsplit=1) for line in fixture.hdiutil_log.read_text().splitlines()]

        self.assertEqual([operation for operation, _ in calls], ["create", "verify"])
        created_dmg = Path(calls[0][1])
        verified_dmg = Path(calls[1][1])
        self.assertEqual(verified_dmg, created_dmg)
        self.assertEqual(verified_dmg.name, "HBT-Clearance-Viewer.dmg")
        self.assertEqual(verified_dmg.parent.parent, fixture.dist_root)
        self.assertTrue(verified_dmg.parent.name.startswith(".hbt-clearance-viewer-package."))
        self.assertNotEqual(verified_dmg, fixture.dmg_path)


class PackageFixture:
    def __init__(self, root: Path) -> None:
        self.root = root
        self.dist_root = root / "dist" / "macos"
        self.app_path = self.dist_root / "HBT Clearance Viewer.app"
        self.dmg_path = self.dist_root / "HBT-Clearance-Viewer.dmg"
        self.hdiutil_log = root / "hdiutil.log"
        self.lock_path = self.dist_root / ".hbt-clearance-viewer-package.lock"
        self.cargo_ready = root / "cargo.ready"
        self.cargo_release = root / "cargo.release"


class PackageFixtureContext:
    def __enter__(self) -> PackageFixture:
        self._temporary_directory = tempfile.TemporaryDirectory()
        root = Path(self._temporary_directory.name)
        fixture = PackageFixture(root)

        script_path = root / "tools" / "package_macos.sh"
        script_path.parent.mkdir(parents=True)
        shutil.copy2(PACKAGE_SCRIPT, script_path)
        script_path.chmod(0o755)

        (root / "crates" / "app" / "assets").mkdir(parents=True)
        (root / "crates" / "app" / "Cargo.toml").write_text(
            '[package]\nname = "hbt-clearance-app"\nversion = "0.1.0"\n'
        )
        (root / "crates" / "app" / "assets" / "asset.txt").write_text("asset")
        binary_path = root / "target" / "release" / "hbt-clearance-viewer"
        binary_path.parent.mkdir(parents=True)
        binary_path.write_text("new-binary")

        fixture.app_path.mkdir(parents=True)
        (fixture.app_path / "old-marker").write_text("old-app")
        fixture.dmg_path.parent.mkdir(parents=True, exist_ok=True)
        fixture.dmg_path.write_text("old-dmg")
        legacy_dmg_root = fixture.dist_root / "dmg-root"
        legacy_dmg_root.mkdir()
        (legacy_dmg_root / "old-marker").write_text("old-staging")
        return fixture

    def __exit__(self, exc_type: object, exc_value: object, traceback: object) -> None:
        self._temporary_directory.cleanup()


def package_fixture() -> PackageFixtureContext:
    return PackageFixtureContext()


def run_package(
    fixture: PackageFixture,
    *,
    hdiutil_create_fails: bool = False,
    hdiutil_verify_fails: bool = False,
    publication_fails: bool = False,
    publication_interrupts: bool = False,
    staging_cleanup_fails: bool = False,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", "tools/package_macos.sh"],
        cwd=fixture.root,
        env=package_environment(
            fixture,
            hdiutil_create_fails=hdiutil_create_fails,
            hdiutil_verify_fails=hdiutil_verify_fails,
            publication_fails=publication_fails,
            publication_interrupts=publication_interrupts,
            staging_cleanup_fails=staging_cleanup_fails,
        ),
        check=False,
        capture_output=True,
        text=True,
    )


def start_package(fixture: PackageFixture, *, cargo_holds: bool) -> subprocess.Popen[str]:
    return subprocess.Popen(
        ["bash", "tools/package_macos.sh"],
        cwd=fixture.root,
        env=package_environment(fixture, cargo_holds=cargo_holds),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )


def package_environment(
    fixture: PackageFixture,
    *,
    cargo_holds: bool = False,
    hdiutil_create_fails: bool = False,
    hdiutil_verify_fails: bool = False,
    publication_fails: bool = False,
    publication_interrupts: bool = False,
    staging_cleanup_fails: bool = False,
) -> dict[str, str]:
    fake_bin = fixture.root / "fake-bin"
    fake_bin.mkdir(exist_ok=True)
    write_fake_command(
        fake_bin / "cargo",
        'if [[ "${HBT_FAKE_CARGO_HOLD:-0}" == "1" ]]; then touch "$HBT_FAKE_CARGO_READY"; while [[ ! -e "$HBT_FAKE_CARGO_RELEASE" ]]; do sleep 0.01; done; fi\n',
    )
    write_fake_command(fake_bin / "codesign", "exit 0\n")
    write_fake_command(fake_bin / "ditto", 'cp -R "$1" "$2"\n')
    write_fake_command(
        fake_bin / "rm",
        'if [[ "${HBT_FAKE_RM_FAIL_STAGING:-0}" == "1" && "${!#}" == */.hbt-clearance-viewer-package.* ]]; then exit 41; fi\n/bin/rm "$@"\n',
    )
    write_fake_command(
        fake_bin / "mv",
        'if [[ "${HBT_FAKE_MV_FAIL_DMG:-0}" == "1" && "$1" == */.hbt-clearance-viewer-package.*/HBT-Clearance-Viewer.dmg ]]; then exit 23; fi\n/bin/mv "$@"\nif [[ "${HBT_FAKE_MV_INTERRUPT_AFTER_APP_BACKUP:-0}" == "1" && "$2" == */previous-app ]]; then kill -TERM "$PPID"; fi\n',
    )
    write_fake_command(
        fake_bin / "hdiutil",
        'printf "%s\\t%s\\n" "$1" "${!#}" >> "$HBT_FAKE_HDIUTIL_LOG"\nif [[ "$1" == "create" && "${HBT_FAKE_HDIUTIL_CREATE_FAIL:-0}" == "1" ]]; then exit 19; fi\nif [[ "$1" == "verify" && "${HBT_FAKE_HDIUTIL_VERIFY_FAIL:-0}" == "1" ]]; then exit 29; fi\nif [[ "$1" == "create" ]]; then printf "new-dmg" > "${!#}"; fi\n',
    )
    environment = {
        **os.environ,
        "PATH": f"{fake_bin}:{os.environ['PATH']}",
        "HBT_FAKE_HDIUTIL_CREATE_FAIL": "1" if hdiutil_create_fails else "0",
        "HBT_FAKE_HDIUTIL_VERIFY_FAIL": "1" if hdiutil_verify_fails else "0",
        "HBT_FAKE_HDIUTIL_LOG": str(fixture.hdiutil_log),
        "HBT_FAKE_MV_FAIL_DMG": "1" if publication_fails else "0",
        "HBT_FAKE_MV_INTERRUPT_AFTER_APP_BACKUP": "1" if publication_interrupts else "0",
        "HBT_FAKE_RM_FAIL_STAGING": "1" if staging_cleanup_fails else "0",
        "HBT_FAKE_CARGO_HOLD": "1" if cargo_holds else "0",
        "HBT_FAKE_CARGO_READY": str(fixture.cargo_ready),
        "HBT_FAKE_CARGO_RELEASE": str(fixture.cargo_release),
    }
    return environment


def wait_for_file(path: Path) -> None:
    deadline = time.monotonic() + 5.0
    while not path.exists():
        if time.monotonic() >= deadline:
            raise AssertionError(f"timed out waiting for {path}")
        time.sleep(0.01)


def write_fake_command(path: Path, body: str) -> None:
    path.write_text(f"#!/usr/bin/env bash\nset -euo pipefail\n{body}")
    path.chmod(0o755)


if __name__ == "__main__":
    unittest.main()
