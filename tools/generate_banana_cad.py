#!/usr/bin/env python3
"""Generate the *as-designed* banana-coil CAD solids directly from the simsopt SSOT.

Reads the 10 banana coils from a simsopt run (``surf_opt_boozer_surface.json`` or
``biot_savart_opt.json``), sweeps the Type KK outer channel along each optimized
centerline, and writes:

- a **STEP** file (10 named B-rep solids, millimetres) the hw team can import, and
- a **GLB** overlay (nodes ``generated_coil_1..10``, metres) the viewer loads as a
  layer that is coincident-with-simsopt *by construction* -- turning the CAD<->sim
  overlay from a drift report into a validation view.

The conductor frame is the winding-surface-anchored frame from the viewer's
``crates/core/src/geom.rs`` (ported here and parity-checked against the same golden),
so the generated solid sits on the coils exactly as the viewer's as-built envelope
does. Cross-section per the hardware contract: 46.1772 mm binormal (tangential)
x 16.256 mm normal (radial).

Units: build123d is millimetre-native, so geometry is built in mm and the STEP is
written in mm (matching the hand-CAD); the GLB is scaled back to metres for the
viewer frame. Centerline math stays in metres until the build123d call.

Requires the simsopt env (with ``CurveCWSFourierCPP``) plus ``build123d`` + ``trimesh``.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

import numpy as np
import trimesh
from build123d import Compound, Plane, RectangleRounded, Spline, Unit, Vector, export_step, sweep

from banana_coils_io import banana_coils, load_biotsavart, winding_surface_R0_a

# Hardware-contract cross-section (banana_opt/hardware_contracts.py): the Type KK
# outer channel is 46.1772 mm along the binormal (the frame's `tangential` axis)
# and 16.256 mm along the normal/radial axis. mm, build123d-native.
PACK_WIDTH_BINORMAL_MM = 46.1772
PACK_DEPTH_RADIAL_MM = 16.256
M_TO_MM = 1000.0


def _nrm(v: np.ndarray) -> np.ndarray:
    """Row-wise normalize, mirroring geom.rs `nrm`: divide by max(len, 1e-12)."""
    length = np.linalg.norm(v, axis=-1, keepdims=True)
    return v / np.where(length > 1e-12, length, 1e-12)


def frames(points: np.ndarray, r0: float):
    """Winding-surface-anchored per-point frame, exact port of geom.rs `frames`.

    `points` is a closed centerline (N,3) in metres; `r0` the winding major radius
    (m). Returns `(tangent, radial, tangential)` arrays of unit vectors (N,3):
    tangent = central difference of neighbours; radial = outward from the on-axis
    ring point R0*(cos phi, sin phi, 0), re-orthogonalised against the tangent;
    tangential = tangent x radial.
    """
    p = np.asarray(points, dtype=float)
    tangent = _nrm(np.roll(p, -1, axis=0) - np.roll(p, 1, axis=0))
    phi = np.arctan2(p[:, 1], p[:, 0])
    axis = np.stack([r0 * np.cos(phi), r0 * np.sin(phi), np.zeros(len(p))], axis=1)
    radial0 = _nrm(p - axis)
    tangential = _nrm(np.cross(tangent, radial0))
    radial = _nrm(np.cross(tangential, tangent))
    return tangent, radial, tangential


def frame_parity_max_error(golden_dir: Path) -> float:
    """Max abs component error of the ported `frames` vs the JS golden the Rust port
    pins (`coils.json['10']` + `frames_coil10.json`, winding R0 from `params.json`)."""
    coils = json.loads((golden_dir / "coils.json").read_text())
    golden = json.loads((golden_dir / "frames_coil10.json").read_text())
    r0 = json.loads((golden_dir / "params.json").read_text())["winding_R0"]
    tangent, radial, tangential = frames(np.array(coils["10"]), r0)
    err = 0.0
    for i, g in enumerate(golden):
        err = max(
            err,
            np.max(np.abs(tangent[i] - g["T"])),
            np.max(np.abs(tangential[i] - g["tang"])),
            np.max(np.abs(radial[i] - g["rad"])),
        )
    return float(err)


def build_coil_solid(points_m: np.ndarray, r0: float, fillet_mm: float):
    """A rounded Type KK outer channel swept along one closed coil centerline.

    Directions come from the metres-space frame (unit vectors, scale-invariant); the
    geometry is built in mm. The section's orientation is anchored to the radial
    direction via a binormal guide spline (an auxiliary spine offset along radial),
    reproducing geom.rs's radial-anchored frame so the wide face lands on the
    binormal axis and the depth lands on the radial axis.
    """
    tangent, radial, _tangential = frames(points_m, r0)
    p_mm = np.asarray(points_m) * M_TO_MM

    path = Spline(*[Vector(*q) for q in p_mm], periodic=True)
    # Auxiliary spine offset along +radial: MakePipeShell keeps the section's local
    # x-axis pointed from spine to guide, locking the cross-section roll to radial.
    guide = Spline(*[Vector(*q) for q in (p_mm + 50.0 * radial)], periodic=True)

    start = Plane(origin=Vector(*p_mm[0]), x_dir=Vector(*radial[0]), z_dir=Vector(*tangent[0]))
    section = start * RectangleRounded(PACK_DEPTH_RADIAL_MM, PACK_WIDTH_BINORMAL_MM, fillet_mm)
    return sweep(section, path=path, binormal=guide)


def rounded_rect_ring(half_u: float, half_v: float, r: float, per_corner: int) -> np.ndarray:
    """Closed CCW boundary of a rounded rectangle, half-extents ``(half_u, half_v)`` and
    corner radius ``r``, as ``(4*per_corner, 2)`` ``(u, v)`` points. ``u`` maps to the
    binormal (tangential) axis, ``v`` to the radial axis -- the same assignment the STEP
    uses (46.1772 mm binormal x 16.256 mm radial)."""
    cu, cv = half_u - r, half_v - r
    corners = [(cu, cv, 0.0), (-cu, cv, 0.5), (-cu, -cv, 1.0), (cu, -cv, 1.5)]  # CCW
    pts = []
    for ox, oy, a0 in corners:
        for a in np.linspace(a0 * np.pi, (a0 + 0.5) * np.pi, per_corner, endpoint=False):
            pts.append((ox + r * np.cos(a), oy + r * np.sin(a)))
    return np.array(pts)


def display_mesh_m(points_m, r0: float, fillet_m: float, per_corner: int):
    """Faceted rounded Type KK outer-channel display mesh (metres) for the GLB.

    The dense B-rep tessellates to ~200k tris/coil -- far too heavy for a committed
    viewer asset -- and the bar is too high-aspect to decimate without collapsing. So
    the display mesh is built directly: the same rounded section as the STEP swept
    along the centerline with the geom.rs frame (``u`` -> tangential, ``v`` -> radial),
    giving a light, watertight torus-topology proxy used for both the GLB and the
    deviation/orientation checks.
    """
    _tangent, radial, tangential = frames(points_m, r0)
    ring = rounded_rect_ring(
        PACK_WIDTH_BINORMAL_MM / 2000.0, PACK_DEPTH_RADIAL_MM / 2000.0, fillet_m, per_corner
    )
    p = np.asarray(points_m)
    n, m = len(p), len(ring)
    pos = np.concatenate(
        [p[i] + np.outer(ring[:, 0], tangential[i]) + np.outer(ring[:, 1], radial[i])
         for i in range(n)]
    )
    faces = []
    for i in range(n):
        i2 = (i + 1) % n
        for j in range(m):
            j2 = (j + 1) % m
            a, b, c, d = i * m + j, i * m + j2, i2 * m + j2, i2 * m + j
            faces.append([a, b, c])
            faces.append([a, c, d])
    mesh = trimesh.Trimesh(vertices=pos, faces=np.array(faces, dtype=np.int64), process=True)
    mesh.fix_normals()
    return mesh


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--from-json", type=Path, required=True,
                        help="simsopt surf_opt_boozer_surface.json or biot_savart_opt.json")
    parser.add_argument("--step", type=Path, required=True, help="output STEP path (mm)")
    parser.add_argument("--glb", type=Path, required=True, help="output GLB path (m, viewer)")
    parser.add_argument("--fillet", type=float, default=3.0, help="corner fillet radius (mm)")
    parser.add_argument("--corner-pts", type=int, default=5,
                        help="points per fillet arc in the display GLB mesh (density knob)")
    parser.add_argument("--run-id", default=None, help="provenance id (default: from path)")
    args = parser.parse_args()

    golden_dir = Path(__file__).resolve().parent.parent / "crates/core/tests/golden"
    ferr = frame_parity_max_error(golden_dir)
    print(f"frame parity vs golden: max|err| = {ferr:.2e}")
    if ferr > 1e-6:
        raise SystemExit(f"frame port diverges from golden ({ferr:.2e} > 1e-6) -- aborting")

    bs = load_biotsavart(args.from_json)
    coils = banana_coils(bs)
    r0, a = winding_surface_R0_a(coils[0])
    run_id = args.run_id or f"{args.from_json.parent.parent.parent.name}/{args.from_json.parent.name}"
    print(f"loaded {len(coils)} banana coils | winding R0={r0:.4f} a={a:.4f} | run_id={run_id}")

    solids, meshes, centerlines = [], [], []
    for i, coil in enumerate(coils, start=1):
        pts_m = np.asarray(coil.curve.gamma())
        solid = build_coil_solid(pts_m, r0, args.fillet)
        solid.label = f"banana_coil_{i}"
        solids.append(solid)
        meshes.append(display_mesh_m(pts_m, r0, args.fillet / M_TO_MM, args.corner_pts))
        centerlines.append(pts_m)

    # --- STEP (hw deliverable, mm) ---
    args.step.parent.mkdir(parents=True, exist_ok=True)
    assembly = Compound(label=f"bananas_generated:{run_id}", children=solids)
    export_step(assembly, str(args.step), unit=Unit.MM)
    vols = sorted(s.volume / 1000.0 for s in solids)  # mm^3 -> cm^3
    print(f"wrote {args.step}  ({len(solids)} named solids, mm; all_valid="
          f"{all(s.is_valid for s in solids)}, volume {vols[0]:.0f}-{vols[-1]:.0f} cm3)")

    # --- GLB (viewer overlay, m, nodes generated_coil_N) ---
    scene = trimesh.Scene()
    for i, mesh in enumerate(meshes, start=1):
        scene.add_geometry(mesh, node_name=f"generated_coil_{i}", geom_name=f"generated_coil_{i}")
    args.glb.parent.mkdir(parents=True, exist_ok=True)
    scene.export(str(args.glb))
    print(f"wrote {args.glb}  (nodes generated_coil_1..{len(meshes)}, m)")

    # --- validation: coincident-by-construction + correct orientation ---
    print("\nper-coil validation:")
    print(f"{'coil':>4} {'watertight':>10} {'vol_cm3':>9} {'dev_mm':>7} {'rad½_mm':>8} {'bn½_mm':>7}")
    dev_all = []
    for i, (mesh, pts_m) in enumerate(zip(meshes, centerlines), start=1):
        vol_cm3 = mesh.volume * 1e6  # m^3 -> cm^3
        dev_mm = trimesh.proximity.closest_point(mesh, pts_m)[1] * M_TO_MM  # centerline->surface
        dev_all.append(dev_mm)
        # orientation probe at the first point: radial half-extent ~10 mm, binormal ~14.5 mm
        tangent, radial, tangential = frames(pts_m, r0)
        rad_half = _surface_half_extent(mesh, pts_m[0], radial[0])
        bn_half = _surface_half_extent(mesh, pts_m[0], tangential[0])
        print(f"{i:>4} {str(mesh.is_watertight):>10} {vol_cm3:>9.1f} "
              f"{dev_mm.mean():>7.1f} {rad_half*M_TO_MM:>8.1f} {bn_half*M_TO_MM:>7.1f}")
    dev = np.concatenate(dev_all)
    print(f"\ncenterline->surface deviation: mean={dev.mean():.1f} mm  max={dev.max():.1f} mm "
          f"(expect ~{PACK_DEPTH_RADIAL_MM/2:.0f} mm half-thickness, NOT ~93 mm)")


def _surface_half_extent(mesh, point_m, direction) -> float:
    """Distance from `point_m` along +/-`direction` to the mesh surface (m), via ray
    casting -- used to confirm the cross-section's radial vs binormal extent."""
    d = np.asarray(direction, float)
    hits = mesh.ray.intersects_location(
        ray_origins=np.array([point_m, point_m]),
        ray_directions=np.array([d, -d]),
    )[0]
    if len(hits) == 0:
        return float("nan")
    return float(np.max(np.linalg.norm(hits - np.asarray(point_m), axis=1)))


if __name__ == "__main__":
    main()
