# Compatibility and exclusions

| Dimension | Status |
|---|---|
| Linux amd64 | Go reference, C ABI library and C+Go ELF built and executed |
| Rust SDK client Linux | Code present; build pending |
| ARM64 Linux | Not executed; build.rs allows a native Linux build, does not certify ARM |
| macOS / Windows | Not implemented in this pack; ipc_linux.go uses Linux SO_PEERCRED/syscalls |
| KiCad 9 / 10 | Projection of common commands implemented; fake validation, not live |
| Annotated versions, 9.99/10.99, 11 or unknown | Diagnostics only; no implicit schematic/export |
| NNG/libnng | SP/REQ-REP subset implemented directly; interoperability with libnng pending |
| Driver SDK snapshot v1 | Real source client + wire reference; real host pending |
| Driver interfaces | health=true; dynamic/cancellation/events=false |
| Large projects | Responses >1 MiB or >4,096 objects are rejected; no streaming or complete inventory is promised |

Pagination belongs to the local projection: GetItems may produce the whole response for the requested type. Server-side pagination is not claimed. Per-version capabilities are a conservative selection from the baseline; a specific build may return Unsupported/Unavailable for an operation, and that rejection is preserved. There is no complete negotiation of every command in this baseline.

The version is read numerically and `full_version` must be exactly a stable `major.minor.patch`, with major 9/10 and minor <90. Annotated distribution builds are left in diagnostics instead of guessing compatibility. This can reject compatible builds: it is a deliberate, visible and tested limitation.

The fingerprint uses the bytes of the object and the document. It is not equivalent to a KiCad revision. Multiple document selection returns AmbiguousTarget; nothing is chosen by order. The `editor` field of status declares the driver's PCB scope; it does not prove that a document is open. That observation comes from document.current/list.
