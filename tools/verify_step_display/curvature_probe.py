# /// script
# requires-python = ">=3.10"
# dependencies = ["build123d>=0.10", "trimesh>=4", "numpy", "scipy", "rtree"]
# ///
"""Curvature / tessellation-fidelity probe — the one thing a bounding-box check cannot
see (a coarsely faceted cylinder has the same bbox as a smooth one).

Two decisive methods, both producing a chord-error in mm:

  Method A (build123d-tessellated GLB nodes: limiter, quartz spools, generated coils):
    re-tessellate the SAME STEP at the pipeline-coarse tolerance and at a fine
    tolerance in the identical OCC frame; the coarse-vs-fine surface deviation bounds
    the faceting the viewer actually shows. Frame-independent (same source).

  Method B (Fusion-tessellated GLB nodes: chamber, shells, sensors, mounts, remc,
    sample, from_step bananas): take the ACTUAL displayed GLB-node mesh and measure
    each sampled vertex's distance to a fine build123d tessellation of the source STEP,
    after centroid alignment. A large residual would also expose a hidden rigid
    rotation between the STEP and GLB frames (the registration contract claims none).

  uv run tools/verify_step_display/curvature_probe.py
"""

from __future__ import annotations

import json
import tempfile
from pathlib import Path

import numpy as np
import trimesh
from build123d import export_stl, import_step

REPO = Path(__file__).resolve().parent.parent.parent
STEP_DIR = REPO.parent.parent / "CAD_files" / "STEP_files_exported_from_VW"
STEP_GEN_DIR = REPO.parent.parent / "CAD_files" / "STEP_files_generated_from_simsopt"
OUT = Path(__file__).resolve().parent / "out"
MM_TO_M = 1.0e-3

FINE_TOL_MM = 0.05            # near-exact reference surface
FINE_ANG_RAD = 0.05
COARSE_TOL_MM = 0.5          # the pipeline default tolerance (build_hbt_assembly.py --tol-mm)
COARSE_ANG_RAD = 0.3
SAMPLE_VERTS = 4000          # cap proximity cost; deterministic stride


def _step_path(name: str) -> Path:
    p = STEP_DIR / name
    return p if p.exists() else STEP_GEN_DIR / name


def tess(step: Path, tol: float, ang: float, tmp: Path, tag: str) -> trimesh.Trimesh:
    shape = import_step(str(step))
    stl = tmp / f"{step.stem}_{tag}.stl"
    export_stl(shape, str(stl), tolerance=tol, angular_tolerance=ang)
    m = trimesh.load(str(stl), force="mesh")
    m.apply_scale(MM_TO_M)
    return m


def surf_dev(query: trimesh.Trimesh, ref: trimesh.Trimesh) -> dict:
    """Max/mean distance (mm) of sampled `query` vertices to `ref` surface, after
    aligning centroids (removes pure translation; residual exposes rotation)."""
    shift = ref.bounds.mean(axis=0) - query.bounds.mean(axis=0)
    pts = query.vertices + shift
    if len(pts) > SAMPLE_VERTS:
        pts = pts[:: max(1, len(pts) // SAMPLE_VERTS)]
    _, dist, _ = trimesh.proximity.closest_point(ref, pts)
    return {
        "centroid_shift_mm": [round(float(v) / MM_TO_M, 2) for v in shift],
        "max_dev_mm": round(float(dist.max()) / MM_TO_M, 3),
        "mean_dev_mm": round(float(dist.mean()) / MM_TO_M, 3),
        "p99_dev_mm": round(float(np.percentile(dist, 99)) / MM_TO_M, 3),
        "n_query_pts": int(len(pts)),
    }


def method_a(step_name: str) -> dict:
    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        coarse = tess(_step_path(step_name), COARSE_TOL_MM, COARSE_ANG_RAD, tmp, "coarse")
        fine = tess(_step_path(step_name), FINE_TOL_MM, FINE_ANG_RAD, tmp, "fine")
        dev = surf_dev(coarse, fine)
        return {
            "method": "A: coarse-vs-fine build123d (pipeline-faithful)",
            "coarse_tris": int(len(coarse.faces)), "fine_tris": int(len(fine.faces)),
            "coarse_vol_m3": round(float(coarse.volume), 6) if coarse.is_watertight else None,
            "fine_vol_m3": round(float(fine.volume), 6) if fine.is_watertight else None,
            **dev,
        }


def tess_nearest_solid(step: Path, target_center_m, tmp: Path) -> trimesh.Trimesh:
    """Fine-tessellate only the single STEP solid whose bbox center is nearest the
    displayed node center (so a one-coil GLB node is compared against its one source
    saddle, not all 10 — which OOMs at fine tolerance)."""
    shape = import_step(str(step))
    target = np.asarray(target_center_m) / MM_TO_M
    best, bestd = None, 1e18
    for solid in shape.solids():
        bb = solid.bounding_box()
        c = np.array([(bb.min.X + bb.max.X) / 2, (bb.min.Y + bb.max.Y) / 2,
                      (bb.min.Z + bb.max.Z) / 2])
        d = float(np.linalg.norm(c - target))
        if d < bestd:
            best, bestd = solid, d
    stl = tmp / f"{step.stem}_solid.stl"
    export_stl(best, str(stl), tolerance=FINE_TOL_MM, angular_tolerance=FINE_ANG_RAD)
    m = trimesh.load(str(stl), force="mesh")
    m.apply_scale(MM_TO_M)
    return m


def method_b(step_name: str, glb_label: str, node: str, nearest_solid: bool = False) -> dict:
    glb = REPO / "crates/app" / glb_label
    scene = trimesh.load(glb, force="scene")
    transform, geom = scene.graph[node]
    disp = scene.geometry[geom].copy()
    disp.apply_transform(transform)
    with tempfile.TemporaryDirectory() as td:
        if nearest_solid:
            fine = tess_nearest_solid(_step_path(step_name), disp.bounds.mean(axis=0), Path(td))
        else:
            fine = tess(_step_path(step_name), FINE_TOL_MM, FINE_ANG_RAD, Path(td), "fine")
        dev = surf_dev(disp, fine)
        return {
            "method": "B: displayed GLB mesh vs fine build123d surface"
                      + (" (single matched solid)" if nearest_solid else ""),
            "displayed_tris": int(len(disp.faces)), "fine_tris": int(len(fine.faces)),
            **dev,
        }


# (label, kind, step, glb_label, node) — a representative curved/thin/outlier set.
PROBES = [
    ("limiter_sections", "A", "step_spools_limiter_sections.stp", None, None),
    ("quartz_spools_generic", "A", "step_spools_generic_even_at_quartz.stp", None, None),
    ("quartz_spools_thick", "A", "step_thick_quartz_spools.stp", None, None),
    ("generated_bananas", "A", "step_bananas_generated_row02_confON_m12n12.stp", None, None),
    ("vessel_large_ports", "B", "step_chamber_large_ports.stp", "assets/hbt_assembly.glb", "vessel_large_ports"),
    ("shells", "B", "step_shells_inserted.stp", "assets/hbt_assembly.glb", "shells"),
    ("sensors_TA_thin", "B", "step_TA_frames_and_sensors.stp", "assets/hbt_assembly.glb", "sensors_TA"),
    ("remc_mid_chamber_outlier", "B", "step_remc_hfs_mid_chamber_mounts.stp", "assets/hbt_assembly.glb", "remc_mid_chamber"),
    ("banana_from_step", "Bsolid", "step_bananas_flat_2026-05-25.stp", "assets/bananas_from_step.glb", "banana_coil_1"),
]


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    results = {}
    for label, kind, step, glb_label, node in PROBES:
        if kind == "A":
            r = method_a(step)
        elif kind == "Bsolid":
            r = method_b(step, glb_label, node, nearest_solid=True)
        else:
            r = method_b(step, glb_label, node)
        results[label] = r
        print(f"{label:28s} {r['method'][:8]} max_dev={r['max_dev_mm']:7.3f}mm "
              f"mean={r['mean_dev_mm']:6.3f}mm shift={r.get('centroid_shift_mm')}")
    (OUT / "curvature.json").write_text(json.dumps(results, indent=2) + "\n")
    print(f"\nwrote {OUT/'curvature.json'}")


if __name__ == "__main__":
    main()
