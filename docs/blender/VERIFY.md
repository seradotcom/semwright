# Blender semantic completeness verification

Authoritative Blender verification runs in GitHub Actions, including runtime downloads, Rust compilation, fuzzing, rendering and retained evidence. Source-level checks remain independently reproducible.

Frozen implementation baseline for this semantic-completeness mission:

`e543a6bed1497840efdb06ce0f9b96748e9529a1`

## Dedicated Blender acceptance

The **Blender semantic driver** workflow must:

1. for each certified runtime (Blender 5.3.1 and 4.5.17 LTS), download it from blender.org and verify the pinned SHA-256;
2. configure the scoped Driver Host Bubblewrap/AppArmor path without disabling the host userns restriction;
3. generate `RNA_COVERAGE.json` from that exact Blender runtime;
4. enforce zero unmapped persistent IDs, zero missing relation targets and the authoring/UI boundary gates;
5. run bounded semantic security/adversarial-ref tests;
6. compile the Rust driver and production sandbox;
7. validate the framed Driver Protocol handshake/catalog with Blender available only as an owner-pinned sealed executable plus a read-only portable-runtime mount;
8. execute the real DriverProvider against sandboxed Blender;
9. exercise stale refs, typed mutation, deep relations and the major authoring overlays;
10. execute the real `blender.export.glb` contract, verify the GLB header/SHA-256, dependency closure and no-overwrite behavior, and repeat that export through the broker path;
11. render a real PNG, reload it through scoped asset semantics and save a real `.blend`;
12. upload coverage, GLB-contract and live broker/DriverProvider logs as retained evidence.

The live acceptance covers the layered Action/F-Curve APIs both certified runtimes share, and selects the layered Grease Pencil root by version (`grease_pencils_v3` on 4.5, `grease_pencils` on 5.x).

## Final PR acceptance

Before merge, the actual PR head must also complete the repository-wide required checks once: Quality/MSRV/source contracts, dependency/coverage/fuzz, platform suites, supply-chain/packaging and Native Integration. Iteration uses the dedicated Blender workflow to avoid wasting shared GitHub Actions capacity.

The full RNA matrix stays in the workflow artifact. A small checked-in coverage summary may record the final Blender version, coverage counts and SHA-256 of that artifact after the final green run.
