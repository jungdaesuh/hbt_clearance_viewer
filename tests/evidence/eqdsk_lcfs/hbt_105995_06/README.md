# HBT 105995-06 EQDSK LCFS historical evidence

These bytes were captured on 2026-06-24 and migrated from
`target/eqdsk_lcfs/` without transformation. They are visual historical
evidence, not a portable regression fixture or promotion evidence.

`hbt_105995_06_lcfs.viewer.json` records the source display name
`HBT_105995_06 (1).eqdsk` and SHA-256
`24ed59bfc4763e51be659ed3faa84d70c3cf1383ccb25f985e3a827486a32202`.
That exact raw source is currently available outside this repository at
`/home/jungdaesuh/Downloads/HBT_105995_06 (1).eqdsk`; it is not in the active
CAD tree. A 2026-08-03 in-memory replay with the current converter differed by
one ULP at `$.flux_surfaces[0].positions[2178][0]`, and the original serializer
runtime is unknown. Exact byte reproduction therefore remains unproven and this
evidence remains non-promotion. The captured session retains its original
absolute `target/` path deliberately; sessions are user-cache records, not
portable inputs.

See `manifest.json` for the immutable file hashes and provenance limits.
