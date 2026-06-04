"""Shared loader for banana-coil geometry from a simsopt run.

Single source of truth for *which* coils in a single-stage banana run are the
banana coils, plus the winding surface and TF current read off them. Used by both
``export_sample_coils.py`` (the viewer CSV exporter) and ``generate_banana_cad.py``
(the CAD/STEP generator) so the two never disagree on coil selection.

The banana coils are wound on a constrained winding surface (``CurveCWSFourierCPP``);
every other coil in the run is a plain ``CurveXYZFourier`` toroidal-field coil.
Selecting by the symmetry-unwrapped base-curve class is robust to coil ordering and
to how many field-period copies ``coils_via_symmetries`` produced.

Requires a simsopt build that registers ``CurveCWSFourierCPP`` (the simsopt-surrogate
environment that produced the run); a plain upstream simsopt cannot deserialize it.
"""

from __future__ import annotations

from simsopt._core import load

BANANA_CURVE_CLASS = "CurveCWSFourierCPP"
TF_CURVE_CLASS = "CurveXYZFourier"


def base_curve(curve):
    """The geometric curve underneath any RotatedCurve symmetry wrappers."""
    while hasattr(curve, "curve"):
        curve = curve.curve
    return curve


def load_biotsavart(path):
    """Load a simsopt JSON and return its ``BiotSavart``.

    Accepts either a serialized ``BiotSavart`` (``biot_savart_opt.json``) or a
    ``BoozerSurface`` (``surf_opt_boozer_surface.json``), whose ``.biotsavart`` is
    the same coil graph. Any other root object fails loudly.
    """
    obj = load(str(path))
    bs = obj.biotsavart if hasattr(obj, "biotsavart") else obj
    if not hasattr(bs, "coils"):
        raise ValueError(
            f"{path}: loaded {type(obj).__name__}, expected a BiotSavart or an "
            "object exposing .biotsavart (e.g. BoozerSurface)"
        )
    return bs


def banana_coils(bs):
    """The banana coils of a loaded BiotSavart, in ``bs.coils`` order.

    Raises ``ValueError`` if none are present -- the callers are only meaningful for
    a banana single-stage run, so an unrelated coil file fails loudly rather than
    silently producing an empty result.
    """
    coils = [c for c in bs.coils if type(base_curve(c.curve)).__name__ == BANANA_CURVE_CLASS]
    if not coils:
        found = sorted({type(base_curve(c.curve)).__name__ for c in bs.coils})
        raise ValueError(
            f"no {BANANA_CURVE_CLASS} coils in BiotSavart; not a banana run (found: {found})"
        )
    return coils


def tf_current_kA(bs):
    """The toroidal-field coil current in kA, or ``None`` if the run has no TF coils.

    Raises ``ValueError`` if the TF coils disagree on current -- a single TF bundle is
    pinned to one value in the banana pipeline, so divergence means the selection is
    wrong, not that an average is wanted.
    """
    tf = [c for c in bs.coils if type(base_curve(c.curve)).__name__ == TF_CURVE_CLASS]
    if not tf:
        return None
    currents = {round(c.current.get_value() / 1000.0, 6) for c in tf}
    if len(currents) != 1:
        raise ValueError(f"TF coils have non-uniform current (kA): {sorted(currents)}")
    return currents.pop()


def winding_surface_R0_a(coil):
    """``(R0, a)`` in metres of the circular winding torus a banana coil sits on,
    read from the coil's own constrained-winding surface (SurfaceRZFourier,
    mpol=1/ntor=0): ``R0 = rc(0,0)``, ``a = rc(1,0)``."""
    surf = base_curve(coil.curve).surf
    return float(surf.get_rc(0, 0)), float(surf.get_rc(1, 0))
