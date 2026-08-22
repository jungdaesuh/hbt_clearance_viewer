# /// script
# requires-python = ">=3.10"
# dependencies = ["build123d>=0.10", "trimesh>=4", "numpy", "scipy", "shapely", "networkx", "rtree"]
# ///
"""Measure the banana-coil shape out of a customer sweep STEP into a render table.

The viewer sweeps a *shape*, not just a size. Before this tool that shape was a
sharp-cornered rectangle whose only tie to reality was two measured numbers
(``STEP_52MM_WIDTH_MM`` / ``STEP_52MM_DEPTH_MM``). This tool measures the whole
section -- the stepped U-channel outline, its fillets, and the station-dependent
outboard boss a constant section cannot carry -- plus the accessory solids
(inlet, joint clamps) and the ``half1``/``half2`` parting joints, and writes
them as ``step_shape_profile.json`` for ``hbt_clearance_core::step_shape``.

Measured, not asserted. Every number in the output is cut from the STEP; the
receipt block records the source hashes, the station count, the tessellation
tolerance, and the per-station fidelity of the decimated profile against the
full-resolution section so a reader can see what was given up.

Calibrated, too. Pointed at a sweep of a *known* section this tool must recover
it, and ``--calibrate`` measures whether it does. Against ``banana_coil_1`` of
``id_r00p906_..._909_910.step`` -- a closed loft of the known Type KK
46.1772 x 16.256 mm section through 250 perpendicular stations on this same
centerline -- it reads::

    uv run tools/extract_step_shape.py \
        --step  down_filtered/id_r00p906_.../id_r00p906_..._909_910.step \
        --centerline down_filtered/id_r00p906_.../coil1.csv \
        --conductor banana_coil_1 --no-accessories \
        --stations 128 --profile-verts 128 --tol-mm 0.02 --ang-rad 0.05 \
        --calibrate 46.1772x16.256

    width  46.1897 mm  error +0.0125 mm (std 0.0123)
    depth  16.3033 mm  error +0.0473 mm (std 0.0409)

That residual does not shrink with finer tessellation (it is unchanged from
tol 0.1 to 0.004 mm), so it is not facet error. The most likely remainder is the
calibration loft's own between-station interpolation: its provenance bounds
deviation *at* its 250 stations, not between them, and this tool cuts in
between. The two are not separable without a better reference, so treat
+0.013 mm width / +0.047 mm depth as an upper bound on this tool's error rather
than as a correction to apply -- and note it is outward, which is the
conservative direction for a clearance envelope.

The station table is indexed by normalized arc length ``s/L`` along the
*generating* centerline, anchored at that centerline's own index 0 and
increasing with index. That is the convention the viewer replays it under, so a
different design's coil gets the boss at the same fraction of its own path.

Usage:
  uv run tools/extract_step_shape.py \
      --step <customer_sweep.step> \
      --centerline <coil1.csv> \
      [--stations 512] [--profile-verts 48] [--tol-mm 0.02] [--out <path>]
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import re
from collections import Counter
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import trimesh
from scipy.spatial import cKDTree
from shapely.geometry import Point, Polygon
from shapely.geometry.polygon import orient
from shapely.ops import unary_union

REPO = Path(__file__).resolve().parent.parent
DEFAULT_OUT = REPO / "crates/core/assets/step_shape_profile.json"
SCHEMA = "banana_step_shape_profile.v1"

# The solids that make up the conductor in the customer sweep. Overridable with
# --conductor so the same instrument can be pointed at a calibration file.
DEFAULT_CONDUCTOR = ("half1", "half2")

# An accessory smaller than this is construction residue, not hardware. The
# customer sweep's `smoothed_channel` is a 0.03 mm3 sliver.
MIN_ACCESSORY_MM3 = 1.0

# Half-thickness of the slab of conductor kept around a station's cut plane, mm.
# Only faces the plane can actually cut are needed, so this is deliberately thin;
# it also keeps the section cheap on a 264k-triangle conductor.
SLAB_MM = 6.0

# Radius of the same crop, mm. Generous enough to hold the whole 52.6 mm section
# plus its boss, and not relied on to exclude anything: at the coil crown two
# stretches of centerline pass within 50.22 mm of each other, so *no* radius can
# separate the limbs. `IN_BAND_*` does that instead.
CROP_RADIUS_MM = 45.0

# Tessellation splits a section into near-touching fragments where the cut plane
# grazes a face -- most visibly the U's leg-foot tips, which detach across a
# ~1.5 mm gap and drop the measured width from 52.58 to 46.23 mm. Closing by
# this radius reconnects them. It cannot bridge the channel mouth: that opening
# is ~36 mm across, an order of magnitude wider.
CLOSE_MM = 2.5

# The cut plane is infinite and, at the crown, a second limb of the same coil
# crosses it. This station's own section is the piece that owns the centerline:
# the centerline sits in the channel mouth, measured at 3.2-3.4 mm from the
# nearest wall, whereas the other limb's section is ~50 mm away. 8 mm separates
# those two populations by a wide margin.
OWNS_CENTERLINE_MM = 8.0

# Only mesh components this close to the station origin are sectioned. The two
# limbs that meet at the crown are separate connected components of the cropped
# slab: this station's own channel wall sits 3.2-3.4 mm from the centerline and
# the other limb's surface at ~24 mm, so 10 mm separates them with a 2.4x margin
# on the near side and 7x on the far side. Doing this on *surface connectivity*
# rather than 2D proximity is what makes it exact -- the other limb's oblique
# slice can come arbitrarily close in the cut plane without ever being connected
# to this section.
COMPONENT_REACH_MM = 10.0

# A leftover fragment lying entirely inside this band is part of *this* section
# and failing to merge it would measure the section short (the detached-foot
# case), so the station is rejected. A fragment outside the band is the other
# limb and is correctly ignored. The band is the measured section's own extent
# with slack, including the boss's +11.6 mm radial reach.
IN_BAND_U_MM = 32.0
IN_BAND_V_MM = 15.0

# Two adjacent stations must resample to rings in *correspondence*. This guard
# exists for one specific failure: a ring that traverses the outline backwards
# cannot be matched by any phase shift, and interpolating a forward against a
# backward ring collapses the section (measured at 4.5 mm mean displacement, and
# 0.8 mm of lost depth). Genuine station-to-station shape and registration
# variation on this part runs ~0.6-0.8 mm, so the threshold is set well above
# that and well below the reversal scale: it catches broken correspondence
# without rejecting real variation.
MAX_ALIGNMENT_RESIDUAL_MM = 3.0

# How closely the fitted winding-axis basis must reproduce the CSV's supplied
# frames. The two are the same construction, so agreement is at f64 round-off
# (measured: 1.7e-15); anything above this means the CSV carries a different
# frame convention and the rings cannot be replayed by the viewer at all.
FRAME_BASIS_TOLERANCE = 1.0e-9

# A first, generous sanity band. Anything outside this is not a section at all.
WIDTH_BAND_MM = (30.0, 70.0)
DEPTH_BAND_MM = (10.0, 25.0)

# The real discriminator, applied against the measured median rather than a
# hardcoded size.
#
# This part is a constant-*width* channel: its tangential extent is the same at
# every station, including under the boss. Measured, the width sits flat at
# 52.5 mm across ~80% of the path and departs only where the cut is unreliable --
# at the two turns, where the perpendicular plane slices the curved channel
# obliquely, and immediately around the inlet where the channel is interrupted.
# So a width that disagrees with the median is the signature of a bad cut.
#
# Depth is the opposite: it is where the boss lives (13.1 mm run-of-path rising
# to 19.35 mm at s/L 0.71), so it is left free to vary and is never used to
# reject. Rejecting on depth would throw away the one feature a constant section
# cannot carry, which is the whole reason for a station table.
WIDTH_AGREEMENT_MM = 0.8


@dataclass(frozen=True)
class Centerline:
    """The generating centerline in mm, with its per-station sweep frame.

    `tangential`/`radial` follow the CSV column convention the STEP export
    provenance pins: ``norm -> radial, binorm -> tangential``, verified there
    against the viewer's own `geom.rs` frames to 1.6e-15.
    """

    points: np.ndarray      # (n, 3) mm
    tangent: np.ndarray     # (n, 3)
    radial: np.ndarray      # (n, 3)   <- CSV normx/y/z
    tangential: np.ndarray  # (n, 3)   <- CSV binormx/y/z
    s: np.ndarray           # (n,) mm, cumulative from index 0
    length: float           # mm, closed

    @property
    def frac(self) -> np.ndarray:
        return self.s / self.length


def viewer_frames(points: np.ndarray, r0: float) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """The viewer's own sweep basis, an exact port of `geom.rs::frames`.

    The measured rings are expressed in the CSV's supplied basis, but the viewer
    sweeps them in *this* one. They agree only at the winding radius the CSV was
    generated at, so the tool has to know that radius to record it -- see
    `fit_frame_r0`.
    """
    n = len(points)
    nxt = np.roll(points, -1, axis=0)
    prv = np.roll(points, 1, axis=0)
    unit = lambda v: v / np.maximum(np.linalg.norm(v, axis=1, keepdims=True), 1e-12)
    tangent = unit(nxt - prv)
    phi = np.arctan2(points[:, 1], points[:, 0])
    axis = np.column_stack([r0 * np.cos(phi), r0 * np.sin(phi), np.zeros(n)])
    radial0 = unit(points - axis)
    tangential = unit(np.cross(tangent, radial0))
    radial = unit(np.cross(tangential, tangent))
    return tangent, radial, tangential


def fit_frame_r0(cl: Centerline) -> tuple[float, float]:
    """The winding radius at which the viewer's basis reproduces the CSV's, and
    the residual there.

    Measured, not taken on faith. The section rings only mean what they say in
    the basis they were cut in; replayed in a basis computed at a different
    winding radius they are silently *rotated* about the centerline. At the
    viewer's own 0.903 m default against this 0.906 m centerline that rotation
    displaces the section's outer vertex by 0.51 mm -- larger than the table's
    own ring fidelity. Recording the radius is what lets the viewer notice.

    Golden-section search on a unimodal residual over a generous bracket.
    """
    points = cl.points / 1000.0  # the basis is scale-free, but keep metres
    def residual(r0: float) -> float:
        _, radial, tangential = viewer_frames(points, r0)
        return float(
            max(
                np.abs(radial - cl.radial).max(),
                np.abs(tangential - cl.tangential).max(),
            )
        )
    lo, hi = 0.5, 1.5
    inv_phi = (np.sqrt(5.0) - 1.0) / 2.0
    a, b = hi - inv_phi * (hi - lo), lo + inv_phi * (hi - lo)
    fa, fb = residual(a), residual(b)
    for _ in range(200):
        if fa < fb:
            hi, b, fb = b, a, fa
            a = hi - inv_phi * (hi - lo)
            fa = residual(a)
        else:
            lo, a, fa = a, b, fb
            b = lo + inv_phi * (hi - lo)
            fb = residual(b)
    best = (lo + hi) / 2.0
    return best, residual(best)


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load_centerline(path: Path) -> Centerline:
    data = np.loadtxt(path, delimiter=",", skiprows=1)
    if data.shape[1] != 12:
        raise SystemExit(f"{path.name}: expected 12 columns (pos/tan/norm/binorm), got {data.shape[1]}")
    points = data[:, 0:3] * 1000.0
    seg = np.linalg.norm(np.diff(np.vstack([points, points[:1]]), axis=0), axis=1)
    return Centerline(
        points=points,
        tangent=data[:, 3:6],
        radial=data[:, 6:9],
        tangential=data[:, 9:12],
        s=np.concatenate([[0.0], np.cumsum(seg)[:-1]]),
        length=float(seg.sum()),
    )


def step_solid_names(step: Path) -> list[str]:
    """The STEP's own MANIFOLD_SOLID_BREP labels, in declaration order.

    Read from the file rather than hardcoded so the same instrument can be
    pointed at any sweep; `tessellate_solids` checks the order still lines up
    with what the CAD kernel hands back.
    """
    text = step.read_text(errors="replace").replace("\n", "")
    names = re.findall(r"MANIFOLD_SOLID_BREP\('([^']*)'", text)
    if not names:
        raise SystemExit(f"{step.name}: no MANIFOLD_SOLID_BREP entities found")
    return names


def tessellate_solids(
    step: Path,
    conductor: tuple[str, ...],
    tol_mm: float,
    ang: float,
    cache: Path,
    wanted: set[str] | None = None,
    skip: set[str] | None = None,
) -> dict[str, trimesh.Trimesh]:
    """Tessellate the STEP's solids, keyed by declared name.

    `wanted` restricts the work: tessellating a 10-coil calibration file to read
    one coil's section costs ten times what it needs to.
    """
    from build123d import export_stl, import_step

    names = step_solid_names(step)
    solids = import_step(str(step)).solids()
    if len(solids) != len(names):
        raise SystemExit(
            f"{step.name}: {len(names)} declared solids but the kernel returned "
            f"{len(solids)}; the name/solid pairing cannot be trusted"
        )
    missing = [n for n in conductor if n not in names]
    if missing:
        raise SystemExit(f"{step.name}: no solid named {missing}; file declares {names}")
    # Guard the declaration-order assumption where it matters: the conductor is
    # by far the most tessellated thing in a coil sweep, so if the pairing had
    # slipped, the named conductor solids would not be the face-count leaders.
    by_faces = sorted(range(len(solids)), key=lambda i: -len(solids[i].faces()))
    leaders = {names[i] for i in by_faces[: len(conductor)]}
    if leaders != set(conductor):
        raise SystemExit(
            f"{step.name}: solid order does not match declaration order; the "
            f"{len(conductor)} most-tessellated solids are {leaders}, expected {set(conductor)}"
        )
    out: dict[str, trimesh.Trimesh] = {}
    for solid, name in zip(solids, names):
        if wanted is not None and name not in wanted:
            continue
        if skip is not None and name in skip:
            continue
        stl = cache / f"{name}.stl"
        if not stl.exists():
            export_stl(solid, str(stl), tolerance=tol_mm, angular_tolerance=ang)
        mesh = trimesh.load(stl)
        if not mesh.is_watertight:
            # A face the kernel could not triangulate leaves a hole. Filling it
            # restores a closed solid so containment has a defined sign; whether
            # it worked is recorded per accessory rather than assumed.
            mesh.fill_holes()
        out[name] = mesh
    return out


def world_to_local(cl: Centerline, i: int) -> np.ndarray:
    """4x4 world-mm -> section-local (u = tangential, v = radial, w = tangent)."""
    m = np.eye(4)
    rot = np.vstack([cl.tangential[i], cl.radial[i], cl.tangent[i]])
    m[:3, :3] = rot
    m[:3, 3] = -rot @ cl.points[i]
    return m


def crop_slab(
    mesh: trimesh.Trimesh, origin: np.ndarray, tangent: np.ndarray
) -> trimesh.Trimesh | None:
    """The submesh of faces near the cut plane at `origin` with normal `tangent`."""
    rel = np.asarray(mesh.vertices) - origin
    near = (np.abs(rel @ tangent) <= SLAB_MM) & (
        np.linalg.norm(rel, axis=1) <= CROP_RADIUS_MM
    )
    keep = near[mesh.faces].any(axis=1)
    if not keep.any():
        return None
    slab = mesh.submesh([keep], append=True)
    # Keep only the surface this station is made of. At the crown a second limb
    # of the same coil crosses the plane; it is a separate connected component,
    # so dropping far components removes it exactly rather than by proximity.
    parts = slab.split(only_watertight=False)
    if len(parts) <= 1:
        return slab
    close = [
        part
        for part in parts
        if np.linalg.norm(np.asarray(part.vertices) - origin, axis=1).min()
        <= COMPONENT_REACH_MM
    ]
    if not close:
        return None
    return trimesh.util.concatenate(close)


def in_band(poly: Polygon) -> bool:
    """Whether `poly` lies entirely inside this section's own (u, v) extent."""
    u0, v0, u1, v1 = poly.bounds
    return (
        max(abs(u0), abs(u1)) <= IN_BAND_U_MM and max(abs(v0), abs(v1)) <= IN_BAND_V_MM
    )


def station_section(
    mesh: trimesh.Trimesh, cl: Centerline, i: int
) -> tuple[Polygon | None, str]:
    """This station's closed section polygon in (u, v) mm, with a reject reason."""
    local = crop_slab(mesh, cl.points[i], cl.tangent[i])
    if local is None:
        return None, "empty crop"
    sec = local.section(plane_origin=cl.points[i], plane_normal=cl.tangent[i])
    if sec is None:
        return None, "no section"
    try:
        planar, _ = sec.to_2D(to_2D=world_to_local(cl, i))
    except Exception as exc:  # trimesh raises several unrelated types here
        return None, f"projection failed: {type(exc).__name__}"
    polys = [p for p in planar.polygons_full if p.is_valid and not p.is_empty]
    if not polys:
        return None, "no closed loop"
    # Prefer the untouched section. Morphological closing repairs fragmentation
    # but grows the outline slightly -- calibration against a known 46.1772 x
    # 16.256 mm sweep measures that growth -- so it is applied only where the
    # section actually arrived in pieces, leaving the majority of stations exact.
    picked = pick_section(polys)
    if picked is not None:
        return picked, ""
    closed = unary_union([p.buffer(CLOSE_MM, join_style=2) for p in polys]).buffer(
        -CLOSE_MM, join_style=2
    )
    pieces = [
        p
        for p in getattr(closed, "geoms", [closed])
        if isinstance(p, Polygon) and not p.is_empty
    ]
    if not pieces:
        return None, "closing collapsed the section"
    picked = pick_section(pieces)
    if picked is None:
        nearest = min((p.distance(Point(0.0, 0.0)) for p in pieces), default=float("inf"))
        loose = sum(1 for p in pieces if in_band(p))
        if nearest > OWNS_CENTERLINE_MM:
            return None, "no piece owns the centerline"
        return None, "unmerged in-band fragment"
    return picked, ""


def pick_section(pieces: list[Polygon]) -> Polygon | None:
    """The one piece that is this station's whole section, or None.

    A section is *the* section when it owns the centerline -- which sits in the
    channel mouth 3.2-3.4 mm from the nearest wall -- and nothing else in the
    section's own band was left loose. A loose in-band fragment is the U's
    detached leg foot, and returning the remainder would measure the section
    short (52.58 mm reads as 46.23 mm), so this fails closed rather than
    reporting a partial outline.
    """
    origin = Point(0.0, 0.0)
    if not pieces:
        return None
    mine = min(pieces, key=lambda p: p.distance(origin))
    if mine.distance(origin) > OWNS_CENTERLINE_MM:
        return None
    if any(p is not mine and in_band(p) for p in pieces):
        return None
    return mine


def ring_sampler(poly: Polygon):
    """A fast arc-length resampler for `poly`'s exterior.

    The polygon is forced counter-clockwise first. Shapely does not guarantee a
    consistent exterior winding between one section and the next, and a ring that
    traverses the outline backwards cannot be brought into correspondence by any
    rotation -- interpolating between a forward and a backward ring collapses the
    section (measured: an 0.8 mm depth loss between two stations that both
    measure 13.3 mm).

    Returns a closure because finding the right phase costs dozens of resamples
    per station; going through Shapely's `interpolate` for each point turns that
    into tens of millions of calls, so the cumulative arc length is precomputed
    once and every resample is pure numpy.
    """
    coords = np.asarray(orient(poly, sign=1.0).exterior.coords, dtype=float)
    seg = np.linalg.norm(np.diff(coords, axis=0), axis=1)
    cumulative = np.concatenate([[0.0], np.cumsum(seg)])
    total = float(cumulative[-1])
    safe = np.where(seg > 0.0, seg, 1.0e-12)

    def sample(count: int, phase: float = 0.0) -> np.ndarray:
        d = (np.linspace(0.0, total, count, endpoint=False) + phase * total) % total
        i = np.clip(np.searchsorted(cumulative, d, side="right") - 1, 0, len(seg) - 1)
        f = ((d - cumulative[i]) / safe[i])[:, None]
        return coords[i] + (coords[i + 1] - coords[i]) * f

    return sample


def alignment_residual(previous: np.ndarray, ring: np.ndarray) -> float:
    """Mean per-vertex distance between two aligned rings, mm.

    The correspondence check. Two adjacent stations of a slowly-varying section
    should land almost on top of each other; a large residual means the rings are
    not describing the same outline in the same order, and interpolating them
    would sweep a section smaller than either.
    """
    return float(np.linalg.norm(ring - previous, axis=1).mean())


def outboard_face_roll(ring: np.ndarray) -> float:
    """Roll (rad) of the section's outboard flat face relative to the u-axis.

    The physical roll estimator. A principal-axis angle is biased by the
    section's asymmetric leg feet (validated: de-rolling by it *increases* the
    depth spread), whereas the outboard face is genuinely flat -- fitted rms
    0.0016 mm on run-of-path stations -- so its slope reads the frame
    disagreement directly. NaN when the face band is too sparse to fit.
    """
    v_max = ring[:, 1].max()
    band = (ring[:, 1] > v_max - 0.8) & (np.abs(ring[:, 0] - ring[:, 0].mean()) < 18.0)
    if band.sum() < 6:
        return float("nan")
    x, y = ring[band, 0], ring[band, 1]
    k = np.linalg.lstsq(np.vstack([x, np.ones(len(x))]).T, y, rcond=None)[0][0]
    return float(np.arctan(k))


def deroll(ring: np.ndarray, phi: float) -> np.ndarray:
    """`ring` rotated about its centroid so a face at slope `phi` reads flat."""
    c = ring.mean(axis=0)
    q = ring - c
    cp, sp = np.cos(phi), np.sin(phi)
    return np.column_stack([cp * q[:, 0] + sp * q[:, 1], -sp * q[:, 0] + cp * q[:, 1]]) + c


def outline_distance(a: np.ndarray, b: np.ndarray) -> float:
    """Mean distance from `b`'s vertices to `a`'s closed polyline, mm.

    The geometric neighbour metric. The per-vertex residual conflates
    parameterization slide along the outline (harmless to the swept solid) with
    true shape change; this one measures only the outline. The per-vertex
    residual stays as the reversal guard, because a reversed ring has *zero*
    outline distance and only the per-vertex figure catches it.
    """
    from shapely.geometry import LineString, Point as ShapelyPoint

    line = LineString(np.vstack([a, a[:1]]))
    return float(np.mean([line.distance(ShapelyPoint(p)) for p in b]))


def aligned_ring(poly: Polygon, count: int, previous: np.ndarray | None) -> np.ndarray:
    """Resample `poly` into `count` points corresponding to `previous`.

    Correspondence is a *continuous* choice of where to start walking the
    perimeter, not a choice among `count` discrete vertices. Rotating by whole
    vertices leaves up to half a vertex spacing of phase error -- 0.3 mm at 256
    points on this section, which showed up as a 0.69 mm mean neighbour
    displacement and rejected a third of the path. So: pick the best integer
    rotation (a cheap `np.roll` of one sampling), then refine the phase within
    one spacing either side.
    """
    sample = ring_sampler(poly)
    base = sample(count)
    if previous is None:
        return base
    coarse = min(
        range(count),
        key=lambda k: alignment_residual(previous, np.roll(base, -k, axis=0)),
    )
    lo, hi = (coarse - 1) / count, (coarse + 1) / count
    for _ in range(24):  # ternary search; residual is unimodal over one spacing
        a = lo + (hi - lo) / 3.0
        b = hi - (hi - lo) / 3.0
        if alignment_residual(previous, sample(count, a)) < alignment_residual(
            previous, sample(count, b)
        ):
            hi = b
        else:
            lo = a
    return sample(count, (lo + hi) / 2.0)


def ring_fidelity(poly: Polygon, ring: np.ndarray) -> float:
    """Max distance (mm) from the full-resolution outline to the decimated ring."""
    dense = np.array(poly.exterior.coords)
    seg_a = ring
    seg_b = np.roll(ring, -1, axis=0)
    ab = seg_b - seg_a
    denom = np.einsum("ij,ij->i", ab, ab)
    denom[denom == 0.0] = 1e-12
    worst = 0.0
    for p in dense:
        t = np.clip(np.einsum("ij,ij->i", p - seg_a, ab) / denom, 0.0, 1.0)
        proj = seg_a + t[:, None] * ab
        worst = max(worst, float(np.min(np.linalg.norm(proj - p, axis=1))))
    return worst


def nearest_station(cl: Centerline, point: np.ndarray) -> int:
    return int(np.argmin(np.linalg.norm(cl.points - point, axis=1)))


def local_mesh(mesh: trimesh.Trimesh, cl: Centerline, i: int) -> dict:
    """An accessory's triangles expressed in station `i`'s local frame, in mm."""
    m = world_to_local(cl, i)
    v = np.asarray(mesh.vertices)
    local = (m[:3, :3] @ v.T).T + m[:3, 3]
    return {
        "positions_mm": np.round(local, 4).tolist(),
        "indices": np.asarray(mesh.faces).reshape(-1).tolist(),
    }


def douglas_peucker_indices(ring: np.ndarray, tol_mm: float) -> set[int]:
    """Indices a Douglas–Peucker pass keeps on one closed ring."""
    n = len(ring)
    # anchor the closed ring at index 0 and its farthest vertex
    far = int(np.argmax(np.linalg.norm(ring - ring[0], axis=1)))
    keep = {0, far}
    stack = [(0, far), (far, n)]  # second arc wraps via index n == 0
    while stack:
        a, b = stack.pop()
        pa = ring[a % n]
        pb = ring[b % n]
        seg = pb - pa
        denom = float(seg @ seg)
        worst, worst_i = 0.0, -1
        for i in range(a + 1, b):
            q = ring[i % n]
            t_par = 0.0 if denom == 0.0 else float(np.clip((q - pa) @ seg / denom, 0.0, 1.0))
            d = float(np.linalg.norm(q - (pa + t_par * seg)))
            if d > worst:
                worst, worst_i = d, i
        if worst > tol_mm and worst_i > 0:
            keep.add(worst_i % n)
            stack.append((a, worst_i))
            stack.append((worst_i, b))
    return keep


def shared_ring_indices(
    rings: list[np.ndarray],
    polys: list[Polygon],
    tol_mm: float,
    target_mm: float,
    max_gap: int,
) -> tuple[list[int], list[float]]:
    """One index subset that simplifies EVERY station's ring, with proof.

    Per-station decimation would give each station its own vertex pattern and
    destroy the cross-station correspondence that per-vertex interpolation and
    the sweep topology depend on, so a single subset is grown to cover all of
    them: seed with Douglas–Peucker keeps from representative stations, then
    repeatedly validate every station's emitted ring against its own
    full-resolution outline and fold in DP keeps from the current worst
    offender. Sampling representatives alone is not enough — the boss ramp
    puts corners at different ring indices station by station, and the first
    version shipped a station 1.44 mm off before validation caught it.

    `max_gap` bounds the longest skipped run so interpolation between stations
    cannot slide unbounded along a straight. Returns the subset and the final
    per-station fidelity, already proven ≤ `target_mm`.
    """
    n = len(rings[0])
    deepest = int(np.argmax([np.ptp(r[:, 1]) for r in rings]))
    keep: set[int] = set()
    for k in sorted(set(range(0, len(rings), 40)) | {deepest}):
        keep |= douglas_peucker_indices(rings[k], tol_mm)

    def with_gap_fill(indices: set[int]) -> list[int]:
        ordered = sorted(indices)
        filled: list[int] = []
        for a, b in zip(ordered, ordered[1:] + [ordered[0] + n]):
            filled.append(a)
            gap = b - a
            if gap > max_gap:
                extra = int(np.ceil(gap / max_gap)) - 1
                for j in range(1, extra + 1):
                    filled.append((a + j * gap // (extra + 1)) % n)
        return sorted(set(filled))

    for _ in range(60):
        subset = with_gap_fill(keep)
        fidelity = [ring_fidelity(poly, ring[subset]) for poly, ring in zip(polys, rings)]
        worst = int(np.argmax(fidelity))
        if fidelity[worst] <= target_mm:
            return subset, fidelity
        keep |= douglas_peucker_indices(rings[worst], tol_mm)
    raise SystemExit(
        f"shared-index decimation failed to converge below {target_mm} mm "
        f"(worst station still {max(fidelity):.4f} mm at {len(subset)} verts)"
    )


def parting_joints(halves: dict[str, trimesh.Trimesh], cl: Centerline) -> list[float]:
    """The two ``s/L`` fractions where half1 and half2 butt together.

    Found from the geometry rather than declared: at a joint both halves have
    material, so the station whose crop radius contains vertices of *both* is on
    a joint. Consecutive such stations are collapsed to their midpoint.
    """
    trees = {n: cKDTree(np.asarray(m.vertices)) for n, m in halves.items()}
    covered = [
        np.array([len(hit) > 0 for hit in tree.query_ball_point(cl.points, r=30.0)])
        for tree in trees.values()
    ]
    on_both = list(np.where(np.logical_and.reduce(covered))[0])
    if not on_both:
        return []
    groups: list[list[int]] = [[on_both[0]]]
    for i in on_both[1:]:
        if i - groups[-1][-1] <= 3:
            groups[-1].append(i)
        else:
            groups.append([i])
    # A closed loop can split a group across the seam; merge first with last.
    if len(groups) > 1 and groups[0][0] == 0 and groups[-1][-1] == len(cl.points) - 1:
        groups[0] = groups[-1] + groups[0]
        groups.pop()
    return [round(float(cl.frac[g[len(g) // 2]]), 6) for g in groups]


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--step", type=Path, required=True)
    ap.add_argument("--centerline", type=Path, required=True)
    ap.add_argument(
        "--conductor",
        default=",".join(DEFAULT_CONDUCTOR),
        help="comma-separated STEP solid names forming the conductor",
    )
    ap.add_argument(
        "--no-accessories",
        action="store_true",
        help="measure only the section; ignore every non-conductor solid",
    )
    ap.add_argument(
        "--calibrate",
        metavar="WxD",
        help="known section size in mm (e.g. 46.1772x16.256): report recovery "
             "error against it and write nothing",
    )
    ap.add_argument("--stations", type=int, default=512)
    ap.add_argument("--profile-verts", type=int, default=256)
    ap.add_argument(
        "--emit-tol-mm", type=float, default=0.1,
        help="Douglas-Peucker tolerance for the shared-index ring decimation",
    )
    ap.add_argument(
        "--emit-max-fidelity-mm", type=float, default=0.32,
        help="reject the decimation if any station's emitted ring departs from "
             "its full-resolution outline by more than this",
    )
    ap.add_argument("--tol-mm", type=float, default=0.02)
    ap.add_argument("--ang-rad", type=float, default=0.05)
    # The accessories are chunky blocks whose shape carries no fine detail, so
    # they are tessellated far coarser than the section. At the section's own
    # settings a single clamp came out at 8530 triangles, which bloats both the
    # embedded table and the clearance BVH for no gain in fidelity.
    ap.add_argument("--accessory-tol-mm", type=float, default=0.15)
    ap.add_argument("--accessory-ang-rad", type=float, default=0.4)
    ap.add_argument("--out", type=Path, default=DEFAULT_OUT)
    ap.add_argument("--cache-dir", type=Path, default=None,
                    help="where to keep tessellated STLs between runs")
    args = ap.parse_args()

    cl = load_centerline(args.centerline)
    print(f"centerline {args.centerline.name}: {len(cl.points)} pts, closed length {cl.length:.3f} mm")
    frame_r0, frame_residual = fit_frame_r0(cl)
    print(f"  frame basis reproduced by geom.rs::frames at winding_r0 = "
          f"{frame_r0:.6f} m (residual {frame_residual:.2e})")
    if frame_residual > FRAME_BASIS_TOLERANCE:
        raise SystemExit(
            f"the supplied frames are not a winding-axis basis at any radius "
            f"(best residual {frame_residual:.2e} at r0={frame_r0:.6f} m). The "
            f"measured rings would be expressed in a basis the viewer cannot "
            f"reproduce, so they would be silently rotated on replay."
        )

    conductor_names = tuple(n.strip() for n in args.conductor.split(",") if n.strip())
    # Tessellating a 27 MB STEP at 0.05 rad takes tens of minutes, and nothing
    # downstream of it depends on the kernel. Cache the STLs under a key that
    # includes everything that changes them, so iterating on the *measurement*
    # does not re-pay for the *geometry*.
    key = hashlib.sha256(
        f"{sha256(args.step)}|{args.tol_mm}|{args.ang_rad}|"
        f"{args.accessory_tol_mm}|{args.accessory_ang_rad}".encode()
    ).hexdigest()[:16]
    cache_root = args.cache_dir or Path(tempfile.gettempdir()) / "hbt_step_shape_cache"
    tmp = cache_root / key
    tmp.mkdir(parents=True, exist_ok=True)
    print(f"tessellation cache: {tmp}")
    solids = tessellate_solids(
        args.step, conductor_names, args.tol_mm, args.ang_rad, tmp, set(conductor_names)
    )
    if not args.no_accessories:
        solids.update(
            tessellate_solids(
                args.step,
                conductor_names,
                args.accessory_tol_mm,
                args.accessory_ang_rad,
                tmp,
                None,
                skip=set(conductor_names),
            )
        )
    halves = {n: solids[n] for n in conductor_names}
    conductor = trimesh.util.concatenate(list(halves.values()))
    print(f"conductor: {len(conductor.faces)} tris from {conductor_names}")

    # --- section table -----------------------------------------------------
    idx = np.unique(np.linspace(0, len(cl.points), args.stations, endpoint=False).astype(int))

    # Pass 1: read every station's outline and resample it into correspondence.
    outliers: list[dict] = []
    raw: list[tuple[int, Polygon, np.ndarray]] = []
    previous: np.ndarray | None = None
    for i in idx:
        poly, why = station_section(conductor, cl, int(i))
        if poly is None:
            outliers.append({"station": int(i), "s": round(float(cl.frac[i]), 6), "reason": why})
            continue
        u, v = np.array(poly.exterior.coords).T
        w, d = float(np.ptp(u)), float(np.ptp(v))
        if not (WIDTH_BAND_MM[0] <= w <= WIDTH_BAND_MM[1] and DEPTH_BAND_MM[0] <= d <= DEPTH_BAND_MM[1]):
            outliers.append({
                "station": int(i), "s": round(float(cl.frac[i]), 6),
                "reason": "not a section", "width_mm": round(w, 4), "depth_mm": round(d, 4),
            })
            continue
        ring = aligned_ring(poly, args.profile_verts, previous)
        previous = ring
        raw.append((int(i), poly, ring))
    if not raw:
        raise SystemExit("no readable stations; refusing to write an empty profile")

    # Pass 2: reject the cuts the width says are unreliable, then keep the rest.
    #
    # History of the placement question, because it reversed twice on data:
    # an early version subtracted the FULL per-station centroid departure (u and
    # v) as a "registration" correction, which shifted the section radially
    # exactly where the boss is and smeared the feature -- rejected. Then the
    # track was kept-and-reported wholesale, which replayed the delivery path's
    # tangential smoothing lurch onto every design and collapsed tight
    # coil-coil gaps to zero -- refuted by the source campaign's exact-BRep
    # audit. The settled rule (the de-wander block below): the u component is
    # placement error by construction (constant width) and is removed at
    # emission; the v component carries the boss as shape and is only reported.
    centroids = np.array([r.mean(axis=0) for _, _, r in raw])
    median_width = float(np.median([np.ptp(r[:, 0]) for _, _, r in raw]))

    kept: list[tuple[int, Polygon, np.ndarray]] = []
    residuals = []
    previous = None
    for i, poly, ring in raw:
        width = float(np.ptp(ring[:, 0]))
        if abs(width - median_width) > WIDTH_AGREEMENT_MM:
            outliers.append({
                "station": i, "s": round(float(cl.frac[i]), 6),
                "reason": "width disagrees with the run-of-path width; unreliable cut",
                "width_mm": round(width, 4),
            })
            continue
        residual = 0.0
        if previous is not None:
            residual = alignment_residual(previous, ring)
        # Advance the reference even when this station is rejected. Comparing the
        # next station against an ever-staler ring makes each rejection more
        # likely than the last, and one bad station used to cascade into a 754 mm
        # hole in the table.
        previous = ring
        if residual > MAX_ALIGNMENT_RESIDUAL_MM:
            outliers.append({
                "station": i, "s": round(float(cl.frac[i]), 6),
                "reason": "ring does not correspond to its neighbour",
                "displacement_mm": round(residual, 4),
            })
            continue
        residuals.append(residual)
        kept.append((i, poly, ring))
    if not kept:
        raise SystemExit("no readable stations; refusing to write an empty profile")

    # -- tangential placement de-wander --------------------------------------
    # The delivered sweep follows a smoothed path that departs laterally from
    # the design centerline by up to ~11 mm at the turns, and the measured rings
    # inherit that as a u-centroid excursion. In u this can only be placement
    # error, never hardware: the section's width is constant by construction
    # (the very fact the width gate rejects on), so a laterally displaced ring
    # is the delivery's smoothing lurch, not shape. Left in, a replayed coil
    # plants whole sections sideways at its turns and collapses tight coil-coil
    # gaps to zero — refuted by the source campaign's own exact-BRep audit
    # (cc_min 2.103 mm on the real sweep). Each ring is therefore shifted in u
    # to the clean-station median seat. v is deliberately untouched: the boss
    # lives there, and an asymmetric outline moves its centroid as *shape*.
    kept_rings = [ring for _, _, ring in kept]
    u_centroids = np.array([r[:, 0].mean() for r in kept_rings])
    u_w = np.array([np.ptp(r[:, 0]) for r in kept_rings])
    u_d = np.array([np.ptp(r[:, 1]) for r in kept_rings])
    u_clean = (np.abs(u_w - np.median(u_w)) < 0.15) & (np.abs(u_d - np.median(u_d)) < 0.25)
    if not u_clean.any():
        raise SystemExit(
            "no clean stations to define the u placement seat; refusing to "
            "write a table whose lateral registration would be a guess"
        )
    u_seat = float(np.median(u_centroids[u_clean]))
    # Applied at EMISSION, not here: decimation validates each ring against its
    # own full-resolution polygon, and shifting the ring without the polygon
    # would make that fidelity measure the shift itself (fail-closed caught
    # exactly that: a 9.19 mm shift read as 9.22 mm "infidelity"). Translation
    # commutes with index-subset selection, so shifting the emitted subset is
    # identical geometry.
    u_shift = u_seat - u_centroids
    print(f"  u placement: seat {u_seat:+.4f} mm, removing per-station wander "
          f"[{u_shift.min():+.3f}, {u_shift.max():+.3f}] mm at emission "
          f"(v untouched; the boss lives there)")

    # -- shared-index decimation --------------------------------------------
    # The measured rings are perimeter-uniform at `--profile-verts`, which is
    # measurement density, not render density: the outline is mostly straight
    # faces, so most vertices carry no shape. Sweeping every coil at full
    # density cost 32x the parametric triangle count (an 18 s clearance job and
    # ~9 MB of GPU per coil on a 40-coil scene). One curvature-adaptive index
    # subset — shared by all stations so correspondence survives — keeps the
    # corners and drops the straights, and the emitted fidelity is validated
    # against every station's own full-resolution outline, not assumed.
    subset, emit_fidelity = shared_ring_indices(
        [r for _, _, r in kept],
        [poly for _, poly, _ in kept],
        args.emit_tol_mm,
        args.emit_max_fidelity_mm,
        max_gap=24,
    )
    print(f"  emitted ring: {len(subset)}/{args.profile_verts} verts "
          f"(shared indices), fidelity max {max(emit_fidelity):.4f} mm "
          f"mean {float(np.mean(emit_fidelity)):.4f} mm vs full-res outlines")

    stations, fidelity = [], emit_fidelity
    for (i, _, ring), shift in zip(kept, u_shift):
        emitted = ring[subset] + np.array([shift, 0.0])
        stations.append({
            "s": round(float(cl.frac[i]), 6),
            "width_mm": round(float(np.ptp(emitted[:, 0])), 4),
            "depth_mm": round(float(np.ptp(emitted[:, 1])), 4),
            "uv_mm": np.round(emitted, 4).tolist(),
        })
    if not stations:
        raise SystemExit("no readable stations; refusing to write an empty profile")
    widths = np.array([s["width_mm"] for s in stations])
    depths = np.array([s["depth_mm"] for s in stations])

    # -- registration roll + right-section extents -------------------------
    # The delivered sweep's frame rolls a fraction of a degree relative to the
    # design winding frame along the path. A rolled section's ptp extents are
    # inflated (depth by ~34 mm of lever per radian here), which is exactly what
    # made the raw medians look like a disagreement with the source receipt.
    # The roll is REPORTED and the shipped rings keep it (unlike the tangential
    # placement wander, which is removed at emission -- roll is orientation, and
    # zeroing it would assert a seating the drawings do not give us), but the
    # right-section extents below are measured with it removed, because those
    # are the numbers comparable against a receipt measured in the sweep's own
    # frame.
    # Registration metrics are computed on the FULL-resolution rings, not the
    # emitted ones: the outboard-face slope fit needs the dense band of face
    # vertices that decimation deliberately drops (a straight face keeps only
    # its endpoints), and these numbers describe the measurement rather than
    # the render contract.
    rings = [ring for _, _, ring in kept]
    full_w = np.array([np.ptp(r[:, 0]) for r in rings])
    full_d = np.array([np.ptp(r[:, 1]) for r in rings])
    rolls = np.array([outboard_face_roll(r) for r in rings])
    clean = (
        np.isfinite(rolls)
        & (np.abs(full_w - np.median(full_w)) < 0.15)
        & (np.abs(full_d - np.median(full_d)) < 0.25)
    )
    derolled = [deroll(r, phi) for r, phi in zip(rings, np.nan_to_num(rolls))]
    rs_w = np.array([np.ptp(r[:, 0]) for r in derolled])[clean]
    rs_d = np.array([np.ptp(r[:, 1]) for r in derolled])[clean]
    roll_deg = np.degrees(rolls[np.isfinite(rolls)])

    # -- geometric neighbour continuity -------------------------------------
    # Only truly adjacent pairs (no rejection gap between them): a pair
    # bridging a rejected feature zone legitimately differs.
    station_arc = np.array([s["s"] for s in stations]) * cl.length
    outline_deltas = [
        outline_distance(a, b)
        for a, b, gap in zip(rings, rings[1:], np.diff(station_arc))
        if gap < 6.0
    ]
    print(f"stations: {len(stations)} readable, {len(outliers)} rejected")
    for reason, count in sorted(
        Counter(o["reason"] for o in outliers).items(), key=lambda kv: -kv[1]
    ):
        print(f"    {count:4d}  {reason}")
    print(f"  width  mean {widths.mean():.4f} std {widths.std():.4f} mm")
    print(f"  depth  mean {depths.mean():.4f} std {depths.std():.4f} mm")
    print(f"  ring fidelity max {max(fidelity):.4f} mm at {len(subset)} emitted verts")
    print(f"  neighbour alignment max {max(residuals):.4f} mm mean {np.mean(residuals):.4f} mm")
    print(f"  width gate centre {median_width:.4f} mm (+/-{WIDTH_AGREEMENT_MM} accepted)")
    print(f"  right section (de-rolled, {clean.sum()} clean stations): "
          f"{np.median(rs_w):.4f} x {np.median(rs_d):.4f} mm "
          f"(std {rs_w.std():.4f} / {rs_d.std():.4f})")
    print(f"  face roll: median {np.median(roll_deg):+.4f} deg, "
          f"range [{roll_deg.min():+.3f}, {roll_deg.max():+.3f}] (reported, kept in rings)")
    print(f"  neighbour outline continuity: mean {np.mean(outline_deltas):.4f} mm "
          f"max {np.max(outline_deltas):.4f} mm")
    print(f"  centroid track (raw) u [{centroids[:, 0].min():+.2f}, {centroids[:, 0].max():+.2f}] "
          f"v [{centroids[:, 1].min():+.2f}, {centroids[:, 1].max():+.2f}] mm "
          f"(u placement removed at emission; v reported, not corrected)")

    # --- accessories -------------------------------------------------------
    accessories = []
    for name, mesh in ({} if args.no_accessories else solids).items():
        if name in conductor_names:
            continue
        if mesh.volume <= MIN_ACCESSORY_MM3:
            print(f"  skipping {name}: degenerate ({mesh.volume:.4f} mm3)")
            continue
        i = nearest_station(cl, mesh.centroid)
        acc = {"name": name, "s": round(float(cl.frac[i]), 6), "volume_mm3": round(float(mesh.volume), 3),
               "watertight": bool(mesh.is_watertight)}
        acc.update(local_mesh(mesh, cl, i))
        accessories.append(acc)
        print(f"  accessory {name:16s} s/L={acc['s']:.4f} vol={acc['volume_mm3']:9.1f} "
              f"tris={len(mesh.faces):5d} watertight={acc['watertight']}")

    joints = [] if args.no_accessories else parting_joints(halves, cl)
    if joints:
        print(f"  parting joints at s/L = {joints}")

    # --- calibration -------------------------------------------------------
    # The instrument has to be shown correct before its readings mean anything.
    # Pointed at a sweep of a *known* section, it must recover that section; the
    # residual is this tool's systematic error and is reported, never corrected
    # away. Only the run-of-path population is scored: a station over a real
    # feature is not supposed to read the nominal size.
    if args.calibrate:
        try:
            known_w, known_d = (float(x) for x in args.calibrate.lower().split("x"))
        except ValueError:
            raise SystemExit(f"--calibrate wants WxD in mm, got {args.calibrate!r}")
        run_of_path = (np.abs(widths - np.median(widths)) <= 0.2) & (
            np.abs(depths - np.median(depths)) <= 0.2
        )
        n = int(run_of_path.sum())
        if n == 0:
            raise SystemExit("calibration found no run-of-path stations")
        w_err = float(widths[run_of_path].mean()) - known_w
        d_err = float(depths[run_of_path].mean()) - known_d
        print(f"\ncalibration against {known_w} x {known_d} mm "
              f"({n}/{len(stations)} run-of-path stations):")
        print(f"  width  {widths[run_of_path].mean():.4f} mm  error {w_err:+.4f} mm "
              f"(std {widths[run_of_path].std():.4f})")
        print(f"  depth  {depths[run_of_path].mean():.4f} mm  error {d_err:+.4f} mm "
              f"(std {depths[run_of_path].std():.4f})")
        print("  (nothing written; --calibrate is a measurement of this tool)")
        return

    doc = {
        "schema": SCHEMA,
        "generated_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "generator": f"tools/{Path(__file__).name}",
        "source": {
            "step": args.step.name,
            "step_sha256": sha256(args.step),
            "centerline_csv": args.centerline.name,
            "centerline_csv_sha256": sha256(args.centerline),
            "centerline_points": int(len(cl.points)),
            "centerline_length_mm": round(cl.length, 4),
        },
        "anchor": {
            "convention": "s = 0 at the generating centerline's index 0; s increases with index",
            # The winding radius at which `geom.rs::frames` reproduces the basis
            # these rings are expressed in. Replaying at a materially different
            # radius rotates every section about the centerline.
            "frame_winding_r0_m": round(frame_r0, 6),
            "frame_basis_residual": float(f"{frame_residual:.3e}"),
            "landmark_max_z_s": round(float(cl.frac[int(np.argmax(cl.points[:, 2]))]), 6),
            "landmark_min_z_s": round(float(cl.frac[int(np.argmin(cl.points[:, 2]))]), 6),
        },
        "section": {
            "axes": "u = tangential (CSV binorm), v = radial (CSV norm), mm",
            "vertex_count": len(subset),
            "parameterization": "even perimeter arc length, cyclically aligned to the previous station",
            "stations": stations,
        },
        "features": {
            "parting_line": {
                "s": joints,
                "enabled_by_default": True,
                "note": "manufacturing split between half1 and half2, not a conductor feature",
            }
        },
        "accessories": accessories,
        "measurement": {
            "tessellation_tolerance_mm": args.tol_mm,
            "tessellation_angular_tolerance_rad": args.ang_rad,
            "accessory_tessellation_tolerance_mm": args.accessory_tol_mm,
            "accessory_tessellation_angular_tolerance_rad": args.accessory_ang_rad,
            "slab_mm": SLAB_MM,
            "crop_radius_mm": CROP_RADIUS_MM,
            "owns_centerline_mm": OWNS_CENTERLINE_MM,
            "in_band_u_mm": IN_BAND_U_MM,
            "in_band_v_mm": IN_BAND_V_MM,
            "fragment_close_mm": CLOSE_MM,
            "stations_requested": args.stations,
            "stations_readable": len(stations),
            "stations_rejected": outliers,
            "width_mm": {"mean": round(float(widths.mean()), 4), "std": round(float(widths.std()), 4),
                         "min": round(float(widths.min()), 4), "max": round(float(widths.max()), 4)},
            "depth_mm": {"mean": round(float(depths.mean()), 4), "std": round(float(depths.std()), 4),
                         "min": round(float(depths.min()), 4), "max": round(float(depths.max()), 4)},
            "ring_fidelity_mm": {"max": round(float(max(fidelity)), 4),
                                 "mean": round(float(np.mean(fidelity)), 4)},
            "decimation": {
                "measured_verts": args.profile_verts,
                "emitted_verts": len(subset),
                "shared_indices": True,
                "dp_tol_mm": args.emit_tol_mm,
                "note": "fidelity above is the EMITTED ring against each "
                        "station's full-resolution outline",
            },
            "neighbour_alignment_mm": {"max": round(float(max(residuals)), 4),
                                       "mean": round(float(np.mean(residuals)), 4)},
            # Centre of the width-agreement gate: the median over every cut in
            # the sanity band, INCLUDING oblique turn cuts. A gate reference,
            # not the section's width -- that is `run_of_path_right_section_mm`.
            "width_gate_center_mm": round(median_width, 4),
            "width_agreement_mm": WIDTH_AGREEMENT_MM,
            # The section as the hardware receipt would measure it: clean
            # stations (both extents near median), each de-rolled by its own
            # outboard-face slope. On this source these reproduce the
            # ENVELOPE_TRUTH values plus this tool's calibration bias to
            # microns; the shipped rings themselves keep the roll.
            "run_of_path_right_section_mm": {
                "width": round(float(np.median(rs_w)), 4),
                "width_std": round(float(rs_w.std()), 4),
                "depth": round(float(np.median(rs_d)), 4),
                "depth_std": round(float(rs_d.std()), 4),
                "clean_stations": int(clean.sum()),
            },
            "face_roll_deg": {
                "median": round(float(np.median(roll_deg)), 4),
                "abs_mean": round(float(np.abs(roll_deg).mean()), 4),
                "min": round(float(roll_deg.min()), 4),
                "max": round(float(roll_deg.max()), 4),
                "track": [round(float(x), 3) for x in np.degrees(np.nan_to_num(rolls))],
            },
            "neighbour_outline_mm": {
                "mean": round(float(np.mean(outline_deltas)), 4),
                "max": round(float(np.max(outline_deltas)), 4),
                "note": "outline-to-outline distance between truly adjacent kept "
                        "stations; the per-vertex neighbour_alignment_mm figure "
                        "above it is parameterization slide plus this, kept only "
                        "as the ring-reversal guard",
            },
            # u placement wander is REMOVED (see u_placement_mm); the v track is
            # reported, not corrected — the boss moves the v centroid as shape.
            "u_placement_mm": {
                "seat": round(u_seat, 4),
                "removed_min": round(float(u_shift.min()), 4),
                "removed_max": round(float(u_shift.max()), 4),
                "note": "seat is measured on the full-resolution rings; the "
                        "emitted (decimated) rings' own centroids sit slightly "
                        "off it because decimation redistributes perimeter "
                        "weight, not because any placement was reintroduced",
            },
            "centroid_track_mm": {
                "median": [round(float(x), 4) for x in np.median(centroids, axis=0)],
                "u_range": [round(float(centroids[:, 0].min()), 4),
                            round(float(centroids[:, 0].max()), 4)],
                "v_range": [round(float(centroids[:, 1].min()), 4),
                            round(float(centroids[:, 1].max()), 4)],
            },
        },
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    # Compact: this file is `include_str!`-embedded in the viewer binary, and
    # pretty-printing a 116k-number table costs megabytes of whitespace.
    args.out.write_text(json.dumps(doc, separators=(",", ":")))
    print(f"wrote {args.out} ({args.out.stat().st_size / 1e6:.2f} MB)")


if __name__ == "__main__":
    sys.exit(main())
