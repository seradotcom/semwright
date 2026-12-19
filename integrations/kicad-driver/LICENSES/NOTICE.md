# Licenses and provenance

The external package is distributed conservatively as **GPL-3.0-or-later**. See GPL-3.0-or-later.txt. This choice avoids presenting code that derives from or projects GPL KiCad definitions as if it were unambiguously free of obligations for Semwright's MIT/Apache core.

Official `.proto` definitions with GPL-3.0-or-later headers were consulted. The implementation writes its own wire subset and projections; **no complete official .proto files or bindings generated from them are included**. The dynamic Google Protobuf fixture is self-contained and self-authored. Attribution and revisions are in SOURCES.md.

| Material | Provenance / treatment |
|---|---|
| KiCad envelope.proto | Official revision 286b0611feca00727bf70bfa184ec2c28a745dc3; GPL3+ header; consulted, not vendored |
| Base commands | Revision e9e4e7a3ff6c2413a1731b0cb61cfdc2b864a917; consulted |
| Board types | Revision 5a3b2cc8fd4323d46bc3cea86530ec4b78e154f1 and source mirror 10.0.6; consulted |
| Editor/board commands | KiCad 10.0.6 source as reproduced by Fossies, identified as a mirror, without a local authenticated checkout |
| Driver SDK | Semwright Git dependency, snapshot declared MIT OR Apache-2.0; its implementation was not copied |
| Compatibility protocol v1 | Minimal in-house adapter based on observed contracts; not a fork of the SDK |
| Go runtime/stdlib in binaries | BSD-style Go license included for binary distributions; the ZIP does not include its source code or toolchain |
| Designs and fake fixtures | Self-authored for this delivery, GPL3+ except for external tool licenses |
| Python tests | jsonschema/protobuf tools are not vendored; they must keep their own licenses when redistributed |

Bindings generated from GPL material may require a derivative-work analysis; no legal certainty is claimed, nor that generating code removes obligations. Nor is it inferred that a third-party package labeling its bindings as MIT has settled that question. Keeping the driver separate is the packaging recommendation, not a legal opinion.

Before including code or distributing the linked Rust ELF, resolve dependencies, run `cargo deny`/a license inventory and review the complete distribution, including runtime/linkage and source obligations. Those audits were not run here.
