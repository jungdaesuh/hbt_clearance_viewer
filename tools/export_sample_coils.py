#!/usr/bin/env python3
"""Emit the HBT clearance viewer's coil-centerline CSV from a simsopt banana-coil
``biot_savart_opt.json``.

Output schema (one row per centerline point)::

    coil_id,point_index,x_m,y_m,z_m,current_kA

preceded by ``# key: value`` provenance/metadata lines that the viewer overlays
onto its ``Params`` via ``apply_meta`` (``crates/core/src/params.rs``). Coordinates
are in metres in the optimizer's physical (Z-up) frame; currents are in kA.

This is the SSOT emitter the CAD<->simsopt overlay plan calls for
(``docs/cad_simsopt_overlay_implementation_plan.md``, Risks/Open Questions): it
makes the viewer's "simsopt design" (grey) layer reproducible from, and traceable
to, a specific optimization run instead of an untracked hand-export.

Only coil-derived quantities are emitted (banana centerlines, per-coil current, the
TF current, and the winding surface read off the coils themselves). Machine-frame
geometry the coil file does not own (vessel, conducting shell, bracket cross-section)
is intentionally omitted: the viewer's canonical ``Params`` defaults are the single
source of truth for those, and ``apply_meta`` leaves any key the CSV omits at its
default.

Requires a simsopt build that registers ``CurveCWSFourierCPP`` (the banana
winding-surface curve) -- e.g. the simsopt-surrogate environment that produced the
run. A plain upstream simsopt cannot deserialize the banana coils.
"""

from __future__ import annotations

import argparse
import hashlib
import subprocess
from datetime import datetime, timezone
from pathlib import Path

from banana_coils_io import (
    banana_coils,
    load_biotsavart,
    tf_current_kA,
    winding_surface_R0_a,
)


def _git_short_hash(path: Path):
    """Best-effort short commit of the repo containing ``path``; ``None`` off-repo."""
    try:
        out = subprocess.run(
            ["git", "-C", str(path.parent), "rev-parse", "--short", "HEAD"],
            capture_output=True,
            text=True,
            check=True,
        )
        return out.stdout.strip()
    except (subprocess.CalledProcessError, FileNotFoundError):
        return None


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def render_csv(bs_path: Path, run_id: str, date: str) -> str:
    """The full CSV text (metadata header + rows) for the banana coils in ``bs_path``."""
    bs = load_biotsavart(bs_path)
    coils = banana_coils(bs)
    R0, a = winding_surface_R0_a(coils[0])
    tf_kA = tf_current_kA(bs)
    git_hash = _git_short_hash(bs_path)

    meta = [
        ("run_id", run_id),
        ("date", date),
        ("units", "m"),
        ("closed", "true"),
        ("source_biot_savart", str(bs_path)),
        ("source_biot_savart_sha256", _sha256(bs_path)),
        ("source_git_hash", git_hash if git_hash else "unavailable"),
        ("n_banana_coils", str(len(coils))),
        ("mounting_layout", "hbt_ep_banana_tip_v1"),
        ("winding_surface_R0_m", f"{R0:.6f}"),
        ("winding_surface_a_m", f"{a:.6f}"),
    ]
    if tf_kA is not None:
        meta.append(("tf_current_kA", f"{tf_kA:g}"))

    lines = [f"# {k}: {v}" for k, v in meta]
    lines.append(
        "# note: vessel/shell/bracket geometry is omitted on purpose; the viewer's "
        "canonical Params defaults are the SSOT for those machine-frame constants."
    )
    lines.append("coil_id,point_index,x_m,y_m,z_m,current_kA")

    for coil_id, coil in enumerate(coils, start=1):
        gamma = coil.curve.gamma()  # (N, 3) metres, world frame (RotatedCurve applied)
        current_kA = coil.current.get_value() / 1000.0
        for point_index, (x, y, z) in enumerate(gamma):
            lines.append(
                f"{coil_id},{point_index},{x:.6f},{y:.6f},{z:.6f},{current_kA:.3f}"
            )
    return "\n".join(lines) + "\n"


def _default_run_id(bs_path: Path) -> str:
    """``<run-dir>/<conf-dir>`` from the biot_savart path -- a human-traceable id."""
    conf = bs_path.parent.name
    run = bs_path.parent.parent.parent.name  # .../<run>/conf/<conf>/biot_savart_opt.json
    return f"{run}/{conf}"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--biot-savart",
        type=Path,
        required=True,
        help="path to a simsopt biot_savart_opt.json from a banana single-stage run",
    )
    parser.add_argument(
        "--out",
        type=Path,
        required=True,
        help="output CSV path (the viewer loads assets/sample_coils.csv)",
    )
    parser.add_argument(
        "--run-id",
        default=None,
        help="provenance run id (default: <run-dir>/<conf-dir> from the input path)",
    )
    parser.add_argument(
        "--date",
        default=None,
        help="export date YYYY-MM-DD (default: today, UTC)",
    )
    args = parser.parse_args()

    run_id = args.run_id or _default_run_id(args.biot_savart)
    date = args.date or datetime.now(timezone.utc).strftime("%Y-%m-%d")

    csv_text = render_csv(args.biot_savart, run_id, date)
    args.out.write_text(csv_text)
    n_rows = csv_text.count("\n") - sum(1 for line in csv_text.splitlines() if line.startswith("#")) - 1
    print(f"wrote {args.out} ({n_rows} centerline rows, run_id={run_id})")


if __name__ == "__main__":
    main()
