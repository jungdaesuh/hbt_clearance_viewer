#!/usr/bin/env python3
"""Report safe, deterministic disk-usage totals for viewer outputs."""

from __future__ import annotations

import argparse
import json
import os
import stat
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Sequence


REPOSITORY_ROOT = Path(__file__).resolve().parents[1]
PROTECTED_TARGET_ROOTS: tuple[str, ...] = ()
CARGO_OUTPUT_ROOTS = (
    "debug",
    "doc",
    "release",
    "tmp",
    "wasm32-unknown-unknown",
)
CARGO_OUTPUT_FILES = (".rustc_info.json", ".rustdoc_fingerprint.json", "CACHEDIR.TAG")


class AuditError(RuntimeError):
    """Raised when the audited layout cannot be safely classified."""


@dataclass(frozen=True)
class Usage:
    """Path-level apparent bytes and uniquely-owned physical allocated bytes."""

    files: int = 0
    symlinks: int = 0
    path_apparent_bytes: int = 0
    physical_allocated_bytes: int = 0

    def include_regular_file(
        self, file_stat: os.stat_result, physical_allocated_bytes: int
    ) -> Usage:
        return Usage(
            files=self.files + 1,
            symlinks=self.symlinks,
            path_apparent_bytes=self.path_apparent_bytes + file_stat.st_size,
            physical_allocated_bytes=(
                self.physical_allocated_bytes + physical_allocated_bytes
            ),
        )

    def include_symlink(
        self, file_stat: os.stat_result, physical_allocated_bytes: int
    ) -> Usage:
        return Usage(
            files=self.files,
            symlinks=self.symlinks + 1,
            path_apparent_bytes=self.path_apparent_bytes + file_stat.st_size,
            physical_allocated_bytes=(
                self.physical_allocated_bytes + physical_allocated_bytes
            ),
        )

    def combine(self, other: Usage) -> Usage:
        return Usage(
            files=self.files + other.files,
            symlinks=self.symlinks + other.symlinks,
            path_apparent_bytes=self.path_apparent_bytes + other.path_apparent_bytes,
            physical_allocated_bytes=(
                self.physical_allocated_bytes + other.physical_allocated_bytes
            ),
        )

    def as_json(self) -> dict[str, int]:
        return {
            "files": self.files,
            "path_apparent_bytes": self.path_apparent_bytes,
            "physical_allocated_bytes": self.physical_allocated_bytes,
            "symlinks": self.symlinks,
        }


@dataclass
class InodeLedger:
    """Own physical allocation once, in the first deterministic category scanned."""

    seen_inodes: set[tuple[int, int]] = field(default_factory=set)

    def claim_physical_allocation(self, file_stat: os.stat_result) -> int:
        inode = (file_stat.st_dev, file_stat.st_ino)
        if inode in self.seen_inodes:
            return 0
        self.seen_inodes.add(inode)
        return file_stat.st_blocks * 512


def _require_directory(path: Path) -> None:
    file_stat = path.lstat()
    if stat.S_ISLNK(file_stat.st_mode):
        raise AuditError(f"refusing to traverse symlinked directory: {path}")
    if not stat.S_ISDIR(file_stat.st_mode):
        raise AuditError(f"expected directory: {path}")


def _scan_regular_files(root: Path, inode_ledger: InodeLedger) -> Usage:
    """Count file entries below root without following symlinks."""
    _require_directory(root)
    usage = Usage()
    for directory, directory_names, file_names, directory_fd in os.fwalk(
        root, follow_symlinks=False
    ):
        directory_names.sort()
        for name in directory_names:
            file_stat = os.stat(name, dir_fd=directory_fd, follow_symlinks=False)
            if stat.S_ISLNK(file_stat.st_mode):
                usage = usage.include_symlink(
                    file_stat, inode_ledger.claim_physical_allocation(file_stat)
                )
        for name in sorted(file_names):
            file_stat = os.stat(name, dir_fd=directory_fd, follow_symlinks=False)
            path = Path(directory) / name
            if stat.S_ISLNK(file_stat.st_mode):
                usage = usage.include_symlink(
                    file_stat, inode_ledger.claim_physical_allocation(file_stat)
                )
            elif stat.S_ISREG(file_stat.st_mode):
                usage = usage.include_regular_file(
                    file_stat, inode_ledger.claim_physical_allocation(file_stat)
                )
            else:
                raise AuditError(f"unsupported filesystem entry: {path}")
    return usage


def _scan_target(root: Path, inode_ledger: InodeLedger) -> tuple[Usage, Usage]:
    target = root / "target"
    try:
        target.lstat()
    except FileNotFoundError:
        return Usage(), Usage()
    _require_directory(target)

    entries_by_name: dict[str, tuple[Path, os.stat_result]] = {}
    with os.scandir(target) as entries:
        for entry in sorted(entries, key=lambda candidate: candidate.name):
            path = Path(entry.path)
            entry_stat = path.lstat()
            if stat.S_ISLNK(entry_stat.st_mode):
                raise AuditError(f"refusing to classify symlink under target: {path}")
            if (
                entry.name not in PROTECTED_TARGET_ROOTS
                and entry.name not in CARGO_OUTPUT_ROOTS
                and entry.name not in CARGO_OUTPUT_FILES
            ):
                raise AuditError(
                    "unexpected source or evidence under target outside declared roots: "
                    f"{path}"
                )
            entries_by_name[entry.name] = (path, entry_stat)

    protected_usage = Usage()
    for name in PROTECTED_TARGET_ROOTS:
        entry = entries_by_name.get(name)
        if entry is None:
            continue
        path, entry_stat = entry
        if not stat.S_ISDIR(entry_stat.st_mode):
            raise AuditError(f"expected protected target directory: {path}")
        protected_usage = protected_usage.combine(
            _scan_regular_files(path, inode_ledger)
        )

    build_usage = Usage()
    for name in CARGO_OUTPUT_ROOTS:
        entry = entries_by_name.get(name)
        if entry is None:
            continue
        path, entry_stat = entry
        if not stat.S_ISDIR(entry_stat.st_mode):
            raise AuditError(f"expected Cargo output directory: {path}")
        build_usage = build_usage.combine(_scan_regular_files(path, inode_ledger))
    for name in CARGO_OUTPUT_FILES:
        entry = entries_by_name.get(name)
        if entry is None:
            continue
        path, entry_stat = entry
        if not stat.S_ISREG(entry_stat.st_mode):
            raise AuditError(f"expected Cargo output file: {path}")
        build_usage = build_usage.include_regular_file(
            entry_stat, inode_ledger.claim_physical_allocation(entry_stat)
        )
    return protected_usage, build_usage


def _absolute_non_symlink_root(root: Path) -> Path:
    """Normalize root and reject every symlink component without resolving one."""
    absolute_root = root.absolute()
    current = Path(absolute_root.anchor)
    for component in absolute_root.parts[1:]:
        current /= component
        if stat.S_ISLNK(current.lstat().st_mode):
            raise AuditError(f"refusing symlinked root component: {current}")
    _require_directory(absolute_root)
    return absolute_root


def audit_disk_usage(root: Path) -> dict[str, object]:
    """Return category usage for root without mutating or following symlinks.

    Root components are normalized then lstat-validated instead of resolved; any
    symlinked component is rejected. Unknown target entries also fail loudly.
    """
    root = _absolute_non_symlink_root(root)
    inode_ledger = InodeLedger()
    protected_usage, build_usage = _scan_target(root, inode_ledger)
    dist = root / "dist"
    try:
        dist.lstat()
    except FileNotFoundError:
        dist_usage = Usage()
    else:
        dist_usage = _scan_regular_files(dist, inode_ledger)
    total_usage = protected_usage.combine(build_usage).combine(dist_usage)
    return {
        "build_output_allowlist": {
            "cargo_output_files": list(CARGO_OUTPUT_FILES),
            "cargo_output_roots": list(CARGO_OUTPUT_ROOTS),
            "usage": build_usage.as_json(),
        },
        "distribution_outputs": {"usage": dist_usage.as_json()},
        "physical_allocation_owner_order": [
            "protected_target_exceptions",
            "build_output_allowlist",
            "distribution_outputs",
        ],
        "protected_target_exceptions": {
            "roots": [f"target/{name}" for name in PROTECTED_TARGET_ROOTS],
            "usage": protected_usage.as_json(),
        },
        "root": str(root),
        "schema_version": 1,
        "scope": "target allowlist and distribution outputs only",
        "audited_target_and_dist_total": {"usage": total_usage.as_json()},
    }


def parse_arguments(arguments: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "root",
        nargs="?",
        type=Path,
        default=REPOSITORY_ROOT,
        help="viewer repository root (default: %(default)s)",
    )
    return parser.parse_args(arguments)


def main(arguments: Sequence[str] | None = None) -> int:
    args = parse_arguments(arguments)
    try:
        report = audit_disk_usage(args.root)
    except (AuditError, OSError) as error:
        print(f"audit_disk_usage: {error}", file=sys.stderr)
        return 1
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
