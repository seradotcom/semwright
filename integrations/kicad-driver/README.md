# Semwright — KiCad driver reference pack

**Status: the Rust client, the Go/C ABI core and their tests are part of the workspace and
build against the current SDK. Interoperability with a real KiCad is still pending.**

This integration keeps its boundary and its GPL-3.0-or-later license inside
`integrations/kicad-driver`; it is not part of the MIT/Apache core code.

## What it actually contains

`driver/` implements the trait and `serve` from the workspace's `semwright-driver-sdk`.
`kicad-ipc/` links the Go core at build time through a C ABI. `native/internal/core`
implements semantic operations, catalogs, security, references and commits;
`native/internal/wire` implements the bounded subset of protobuf and SP IPC/REQ-REP.
The production driver does not run Python, shell or helpers at runtime.

The Python fake belongs only to the interoperability tests and is not shipped as part
of the executable. Passing against that fake does not demonstrate compatibility with a real KiCad or libnng.

## Verifiable result

| Component | Result of this delivery |
|---|---|
| Native core and ELF reference | Built and executed |
| Go unit tests | 35 passed; plus 6 fuzz functions with their seeds |
| Python | 45 passed: 33 integration/fake/C ABI and 12 contracts/goldens/negatives |
| Go race detector / go vet / gofmt | Passed in the provenance package; CI reruns the native tests |
| Go fuzzing | 6 targets, 209,967 observed executions, no crashes found |
| Black-box coverage | 79.5% of instrumented Go statements; excludes Rust and the C ABI entry point |
| Rust client / Cargo / Clippy | Integrated and executed with the workspace lock |
| Real Semwright Host / real sandbox | Covered in CI against the independent fake IPC |
| Real KiCad / real libnng | PENDING; they were not installed |

The functional layer offers **23 capabilities** when it connects to a supported stable version and the owner enables mutations; **19** in read-only mode. A connected unknown version gets 5 diagnostic operations; with no connection, 3. The catalog stays frozen for the lifetime of the process.

## Reproduce without touching Semwright

Native test requirements: Linux, Go 1.23+, a C compiler, Python with `jsonschema` and `protobuf`. The versions used were Go 1.23.2, GCC 14.2.0 and Python 3.13.5. There are no external Go module dependencies.

```bash
python3 -m pip install -r tests/requirements.txt
LOG_DIR=/tmp/kicad-native-logs scripts/verify-native.sh
SECONDS_PER_TARGET=3 scripts/fuzz-smoke.sh
```

Every connection in those tests targets fixtures created inside private temporary directories. They do not look for existing KiCad projects. `scripts/verify-native.sh` removes its temporary executables.

To build and test the integration:

```bash
cargo test --locked -p kicad-ipc -p semwright-kicad-driver
cargo clippy --locked -p kicad-ipc -p semwright-kicad-driver --all-targets -- -D warnings
cargo build --locked --release -p semwright-kicad-driver
```

The integration uses the workspace's resolved `Cargo.lock`. It neither keeps nor accepts the
provisional lock seed from the original package.

## Essential reading

[SECURITY.md](SECURITY.md) lists limits and residual risks;
[COMPATIBILITY.md](COMPATIBILITY.md) documents the versions studied and
[CAPABILITIES.md](CAPABILITIES.md) describes the curated surface. Testing against a real KiCad
remains a pending gate and is not replaced by the fake server.

Footprint move/rotation, deletion, arbitrary execution, save, export and schematic IPC are not exposed. Bounded track/via movement and selection do exist. Moving tracks or vias can break electrical connectivity: no DRC is run and an electrically valid design is not guaranteed.

## Distribution and license

This subtree stays **GPL-3.0-or-later** and is not relicensed under MIT/Apache. See
[LICENSES/NOTICE.md](LICENSES/NOTICE.md). No binaries, sockets, caches or
credentials are included; the driver is built from source and pinned by SHA-256 in the owner manifest.
