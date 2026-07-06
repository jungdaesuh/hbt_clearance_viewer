# /// script
# requires-python = ">=3.10"
# dependencies = ["trimesh>=4", "numpy"]
# ///
"""Join the raw GLB + source inventories via the SSOT correspondence map and compute
decisive dimensional comparisons.

Most rows are pure arithmetic over the measured facts in
out/{glb_inventory,step_inventory}.json. The render-only ``umbilic`` row is compared
against the approved as-built STL source because that node is no longer STEP-sourced.

Correspondence SSOT:
  - crates/core/src/hardware_targets.rs  (node name -> group)
  - tools/build_hbt_assembly.py          (machine GLB: all STEP nodes incl. the
                                          spool/limiter parts, mm->m, approved STL umbilic)
  - crates/app/assets/frame_contract.json (banana STEP -> GLB, raw_step_mm_to_viewer_m=0.001)

  uv run tools/verify_step_display/compare.py
"""

from __future__ import annotations

import json
from pathlib import Path

import numpy as np
import trimesh

OUT = Path(__file__).resolve().parent / "out"
REPO = Path(__file__).resolve().parents[2]
MM_TO_M = 1.0e-3

# STEP file -> (GLB label, single GLB node) for the one-node machine/sample parts.
# These are merged single-mesh nodes; we compare the file-overall bbox to the node bbox.
SINGLE_NODE_MAP: dict[str, tuple[str, str]] = {
    "step_chamber_large_ports.stp": ("assets/hbt_assembly.glb", "vessel_large_ports"),
    "step_chamber_small_ports.stp": ("assets/hbt_assembly.glb", "vessel_small_ports"),
    "step_shells_inserted.stp": ("assets/hbt_assembly.glb", "shells"),
    "step_PA_sensor_shields_rough.stp": ("assets/hbt_assembly.glb", "sensors_PA"),
    "step_TA_frames_and_sensors.stp": ("assets/hbt_assembly.glb", "sensors_TA"),
    "step_HFS_SOL_mounts_low_detail.stp": ("assets/hbt_assembly.glb", "mounts_HFS_sol"),
    "step_LFS_sol_thinner.stp": ("assets/hbt_assembly.glb", "mounts_LFS_sol"),
    "step_remc_end_flange_mounts.stp": ("assets/hbt_assembly.glb", "remc_end_flange"),
    "step_remc_hfs_mid_chamber_mounts.stp": ("assets/hbt_assembly.glb", "remc_mid_chamber"),
    "step_remc_hfs_shaft_collars.stp": ("assets/hbt_assembly.glb", "remc_shaft_collars"),
    "step_one_HFS_angled_attachment.stp": ("assets/hbt_assembly.glb", "sample_HFS_angled"),
    "step_one_HFS_flat_attachment.stp": ("assets/hbt_assembly.glb", "sample_HFS_flat"),
    "step_one_LFS_angled_attachment.stp": ("assets/hbt_assembly.glb", "sample_LFS_angled"),
    "step_spools_limiter_sections.stp": ("assets/hbt_assembly.glb", "limiter_sections"),
    "step_spools_generic_even_at_quartz.stp": ("assets/hbt_assembly.glb", "quartz_spools_generic"),
    "step_thick_quartz_spools.stp": ("assets/hbt_assembly.glb", "quartz_spools_thick"),
}

# Source mesh -> (source path, GLB label, single GLB node) for approved non-STEP
# source meshes.
MESH_NODE_MAP: dict[str, tuple[Path, str, str]] = {
    "assets/source_models/umbilic_sweep.stl": (
        REPO / "assets/source_models/umbilic_sweep.stl",
        "assets/hbt_assembly.glb",
        "umbilic",
    ),
}

# STEP file -> GLB label for the 10-solid banana sets (per-solid nearest-centroid match).
BANANA_MAP: dict[str, str] = {
    "step_bananas_flat_2026-05-25.stp": "assets/bananas_from_step.glb",
    "step_bananas_generated_row02_confON_m12n12.stp": "assets/bananas_generated.glb",
}

# Displayed nodes that have NO STEP source in the exported-VW folder (HTML/trimesh
# MANIFEST context geometry) — reported as coverage notes, not failures.
NO_STEP_SOURCE_NODES = [
    "frame_piece_bend", "frame_piece_body1", "frame_piece_body2", "frame_piece_body3",
    "frame_piece_body4", "frame_piece_body5", "frame_piece_body6", "frame_piece_end",
    "banana_frame_channel", "banana_collars",
]

PASS_PCT = 2.0   # per-axis span error (%) treated as a clean pass (tessellation jitter)
WARN_PCT = 5.0   # above this is a real flag


def pct_err(step_m: float, glb_m: float) -> float:
    return 100.0 * abs(step_m - glb_m) / step_m if step_m else float("inf")


def verdict(errs: list[float]) -> str:
    m = max(errs)
    return "PASS" if m <= PASS_PCT else ("WARN" if m <= WARN_PCT else "FAIL")


def main() -> None:
    glb = json.load(open(OUT / "glb_inventory.json"))
    step = json.load(open(OUT / "step_inventory.json"))
    rows = []

    # --- one-node machine/sample/spool parts: file-overall bbox vs node bbox
    for stp, (label, node) in SINGLE_NODE_MAP.items():
        s = step[stp]
        n = glb[label]["nodes"][node]
        step_m = [v * MM_TO_M for v in s["overall_extents_mm"]]
        glb_m = n["extents_m"]
        errs = [pct_err(a, b) for a, b in zip(step_m, glb_m)]
        rows.append({
            "step_file": stp, "glb": label, "node": node,
            "solids": s["solid_count"],
            "step_span_m": [round(v, 4) for v in step_m],
            "glb_span_m": [round(v, 4) for v in glb_m],
            "axis_err_pct": [round(e, 2) for e in errs],
            "max_err_pct": round(max(errs), 2),
            "glb_triangles": n["triangles"],
            "step_faces": sum(x["faces"] for x in s["solids"]),
            "verdict": verdict(errs),
        })

    # --- approved non-STEP source meshes: source mesh bbox vs node bbox
    for source, (path, label, node) in MESH_NODE_MAP.items():
        source_mesh = trimesh.load(path, force="mesh")
        n = glb[label]["nodes"][node]
        source_m = [float(v) * MM_TO_M for v in source_mesh.extents]
        glb_m = n["extents_m"]
        errs = [pct_err(a, b) for a, b in zip(source_m, glb_m)]
        rows.append({
            "step_file": source,
            "source_kind": "mesh",
            "glb": label,
            "node": node,
            "solids": None,
            "step_span_m": [round(v, 4) for v in source_m],
            "glb_span_m": [round(v, 4) for v in glb_m],
            "axis_err_pct": [round(e, 2) for e in errs],
            "max_err_pct": round(max(errs), 2),
            "glb_triangles": n["triangles"],
            "step_faces": None,
            "verdict": verdict(errs),
        })

    # --- banana sets: match each STEP solid to its nearest GLB-coil centroid (/1000)
    for stp, label in BANANA_MAP.items():
        s = step[stp]
        coils = glb[label]["nodes"]
        coil_items = list(coils.items())
        used = set()
        worst = 0.0
        z_errs = []
        for sol in s["solids"]:
            c_step = (np.array(sol["bbox_min_mm"]) + np.array(sol["bbox_max_mm"])) * 0.5 * MM_TO_M
            ext_step = np.array(sol["extents_mm"]) * MM_TO_M
            # nearest unused coil by centroid
            best, bestd = None, 1e9
            for name, d in coil_items:
                if name in used:
                    continue
                c_glb = np.array(d["centroid_m"])
                dist = float(np.linalg.norm(c_step - c_glb))
                if dist < bestd:
                    best, bestd = name, dist
            used.add(best)
            ext_glb = np.array(coils[best]["extents_m"])
            errs = [pct_err(float(a), float(b)) for a, b in zip(ext_step, ext_glb)]
            worst = max(worst, max(errs))
            z_errs.append(errs[2])
            rows.append({
                "step_file": stp, "glb": label, "node": best,
                "solid_index": sol["index"],
                "centroid_dist_m": round(bestd, 4),
                "step_span_m": [round(float(v), 4) for v in ext_step],
                "glb_span_m": [round(float(v), 4) for v in ext_glb],
                "axis_err_pct": [round(e, 2) for e in errs],
                "max_err_pct": round(max(errs), 2),
                "glb_triangles": coils[best]["triangles"],
                "verdict": verdict(errs),
            })
        print(f"{stp}: 10 solids matched, worst per-axis span err {worst:.2f}%, "
              f"Z-span err max {max(z_errs):.2f}%")

    result = {
        "criteria": {
            "mm_to_m": MM_TO_M, "pass_pct": PASS_PCT, "warn_pct": WARN_PCT,
            "note": "span error vs source bbox/1000; >warn_pct is a real flag",
        },
        "no_step_source_displayed_nodes": NO_STEP_SOURCE_NODES,
        "rows": rows,
    }
    (OUT / "comparison.json").write_text(json.dumps(result, indent=2) + "\n")

    # human table
    print(f"\n{'STEP/source file':46s} {'node':22s} {'maxerr%':>8s}  verdict")
    print("-" * 90)
    for r in rows:
        if "solid_index" in r and r["solid_index"] not in (0,):  # collapse banana rows
            continue
        tag = r["step_file"][:46]
        print(f"{tag:46s} {r['node']:22s} {r['max_err_pct']:8.2f}  {r['verdict']}")
    counts: dict[str, int] = {}
    for r in rows:
        counts[r["verdict"]] = counts.get(r["verdict"], 0) + 1
    print(f"\nverdict counts (all {len(rows)} comparisons incl. per-banana): {counts}")
    print(f"wrote {OUT/'comparison.json'}")


if __name__ == "__main__":
    main()
