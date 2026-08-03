# 2026-06-24 manual-smoke historical evidence

These files were moved from `target/manual_smoke/` without transforming their
bytes. Their manifest SHA-256 values are authoritative. Original mtimes were
not recorded in the manifest and are not independently verifiable now. These
files document historical visual/manual checks only; they are not CI fixtures
and do not establish a physical or promotion verdict.

The two Downloads umbilic inputs recorded by `coil_pair_mixed_session.json` no
longer exist. The pair-probe records were captured through the per-user viewer
session, whose 18 source paths were not copied into `target`; the logs show the
observed result but cannot recreate that session. The nested-flux sources still
exist at the absolute paths recorded in the manifest, but remain external to
this repository.

`current_session_pair_probe_material_hit.png` and
`current_session_pair_probe_material_hit_final.png` have identical SHA-256
bytes. Both remain because their distinct logs preserve the capture chronology.

See `manifest.json` for hashes, original target paths, and source availability.
