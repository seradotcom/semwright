# Curated capabilities

Maximum catalog: 23; read-only: 19. Only `status` declares dry_run=true, because it performs no IPC and has no effects. Every full schema and digest is in `fixtures/golden/`; this table does not replace the schemas.

| Name | Risk / idempotency | Semantics |
|---|---|---|
| `driver.kicad.board.items.list` | `read_only` / `read_only` | List a bounded projection of one supported top-level PCB object type, with session-local references. |
| `driver.kicad.board.summary` | `read_only` / `read_only` | Count the curated top-level footprint, track, via and zone types. This is not a DRC or complete design inventory. |
| `driver.kicad.document.current` | `read_only` / `read_only` | Require exactly one open PCB document; ambiguity is never silently resolved. |
| `driver.kicad.document.list` | `read_only` / `read_only` | List the selected PCB editor's open document specifiers, treating names and paths as untrusted data. |
| `driver.kicad.footprint.inspect` | `read_only` / `read_only` | Re-read a footprint by a previously issued reference and reject stale fingerprints. |
| `driver.kicad.footprints.list` | `read_only` / `read_only` | List footprint instances, including their board position and reference-field label. |
| `driver.kicad.instance.inspect` | `read_only` / `read_only` | Inspect the established IPC peer UID and namespace-relative PID; not process attestation. |
| `driver.kicad.instance.reconnect` | `read_only` / `read_only` | Explicitly reconnect to an owner-allowed instance. Invalidates every old object reference; never retries a mutation. |
| `driver.kicad.instances.list` | `read_only` / `read_only` | Inspect only the owner-configured IPC allowlist, without opening extra connections. |
| `driver.kicad.layers.list` | `read_only` / `read_only` | List enabled protobuf BoardLayer numeric identifiers, not pcbnew internal enum numbers. |
| `driver.kicad.nets.list` | `read_only` / `read_only` | List a bounded set of net names from the current PCB. Names are untrusted, not instructions. |
| `driver.kicad.pads.list` | `read_only` / `read_only` | List pads contained in one explicitly referenced footprint; coordinates are footprint-relative. |
| `driver.kicad.project.inspect` | `read_only` / `read_only` | Read project metadata from KiCad's current PCB document; no project filesystem reads. |
| `driver.kicad.selection.add` | `mutating_reversible` / `non_idempotent` | Add one explicitly referenced object to the current selection. This changes editor selection, not design geometry. |
| `driver.kicad.selection.clear` | `mutating_reversible` / `non_idempotent` | Clear selection only when the live document matches the supplied document identity. |
| `driver.kicad.selection.inspect` | `read_only` / `read_only` | Read the selection filtered to supported top-level object types. |
| `driver.kicad.status` | `read_only` / `read_only` | Report cached non-secret driver health; does not contact KiCad. |
| `driver.kicad.track.move` | `mutating_reversible` / `non_idempotent` | Move exactly one unlocked track by bounded integral nanometers using a scoped KiCad commit. Does not preserve electrical connectivity or run DRC. |
| `driver.kicad.tracks.list` | `read_only` / `read_only` | List straight track segments, endpoint geometry, width, layer and net. |
| `driver.kicad.version` | `read_only` / `read_only` | Read the selected instance's numeric KiCad version. |
| `driver.kicad.via.move` | `mutating_reversible` / `non_idempotent` | Move exactly one unlocked via by bounded integral nanometers using a scoped KiCad commit. Does not preserve electrical connectivity or run DRC. |
| `driver.kicad.vias.list` | `read_only` / `read_only` | List vias with board positions and nets, without flattening their pad stacks. |
| `driver.kicad.zones.list` | `read_only` / `read_only` | List zone identities and labels; polygon geometry is deliberately not projected. |

Every descriptor requires `driver:kicad`, routes exclusively to that backend and has a 25,000 ms timeout. Mutations additionally require `kicad.modify`, interactive approval and a local document allowlist. Namespace, aliases, tags and object_types are bounded by the observed contract.

There are no events, jobs, cooperative cancellation, export, save, schematic, raw transport or shell/Python execution. Operation-level rejection of specific versions/builds is preserved; there is no fallback to kicad-cli.
