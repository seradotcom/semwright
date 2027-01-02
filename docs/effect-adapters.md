# Writing an effect adapter

A [governed profile](mcp-federation.md#governed-code-tools) runs an application's code tool on a
shadow copy of a document and keeps the real file untouched until the owner decides. Without an
adapter, the owner can only adopt the whole changed file. With one, the change is shown and
applied as named, typed operations, such as `reference:Item.value:set` or
`blender:Object.modifiers:add[SUBSURF]`, and only what the adapter cannot type is left to adopt
whole.

This guide walks through an adapter from start to finish using the in-memory reference adapter in
[`crates/effect-governance/src/reference.rs`](../crates/effect-governance/src/reference.rs). That
adapter is a fixture: its document is a small toy model, not a real application, but it uses
every construct the engine handles. Read it alongside each step.

## What you write and what you reuse

The plan engine in `semwright-effect-governance` is written once and shared by every
application. You contribute an `EffectAdapter`, which needs to do six things:

| Method | Responsibility |
| --- | --- |
| `schema()` | Describe the object model of the exact application build. |
| `open_scratch(document)` | Open a document as the working copy without writing to storage. |
| `state(detail)` | Read the open document as a state tree with Merkle digests. |
| `apply(op, source)` | Apply one typed or bulk operation to the open document. |
| `adopt(op, source)` | Copy unenumerated content from `source` into the open document. |
| `save_and_reopen()` | Save in place and read the document back from storage. |

`summarize(node)` is optional. It returns bounded facts that are shown as evidence for changes
the engine could not type.

The engine does the rest:

- `plan` compares two states and replays the difference on a scratch copy, and names what is left
  over.
- `apply` and `apply_ops` check the base, verify the result before saving, and confirm it after
  reopening.
- `run_conformance` proves the schema against the real application.

The crate has no I/O and no execution authority. It cannot express an operator call or a script.

## Step 1: describe the schema

`reference_schema()` is a complete `ApiSchema`:

- `app` names the exact build (`id`, `version`, an optional `build`). A schema applies to one build
  only, because members appear, disappear and change meaning between releases.
- `roots` are the document-level collections, the places where `CreateNode` and `RemoveNode` act.
  In the reference these are `items` and `archive`. In Blender they would be `bpy.data.meshes` and
  the others like it.
- `types` declare properties, collections of members, and owned nested structures.

Every property gets one class. The class decides what the engine may do with it:

| Class | Engine behavior |
| --- | --- |
| `managed` | Set with `SetValue`. Requires a `value` spec: kind, range, enum items, array shape. |
| `relation` | Set with `SetRelation` to another node of the `target` type, or cleared. |
| `bulk` | Mass data (`channel`: dtype and components), written with `WriteBulk` and compared by digest. |
| `derived`, `runtime` | Ignored when comparing states. |
| `sensitive` | Paths, executable text, expressions and external libraries. These can only be adopted. |
| `unclassified` | Anything you have not reviewed. Differences here are opaque. |

Collections declare their element type, whether members are `keyed` or `positional`, their
constructors, and whether members are `removable` or `movable`. A constructor takes typed values
or references only. Leave out any function that accepts a path or free text: it would widen
authority, so a member it would create stays opaque.

Start strict. A property you mark `unclassified` costs a less specific approval. A property you
mark `managed` without checking it gives the agent a typed operation that may not do what its name
says. `ApiSchema::validate` enforces the structural bounds; the classification itself is yours to
get right.

## Step 2: read the state

`document_state` in the reference builds a `StateTree`: one `StateNode` per document-level node,
with its children nested inside it. Each node carries:

- `address` (`root`, `key`, and a `path` of `field`, `member` or `index` segments) and `kind`.
- `digests` covering its values, relations, bulk channels and children, so the engine can descend
  only where two states differ.
- `values`, `relations` and `bulk` detail. Detail is required for the nodes named in `state(detail)`
  and optional for the rest.
- `complete: false`, with a `truncation` reason, when you stopped reading the node. A budget, an
  unsupported data type or a link to another file are all valid reasons. An incomplete node is
  never reported as unchanged.

Digests have to be deterministic and must not depend on the file path or the session. If they
were, two readings of the same content would differ, and every plan would turn into opaque
adoptions.

## Step 3: apply and adopt

`apply` validates the operation against the schema (`op.validate`), then applies it to a copy of
the open document and swaps the copy in only if it succeeds, so a rejected operation changes
nothing. Bulk payloads are read from `source`, the target document, and are checked against the
digest in the operation. They never pass through the engine or the broker.

`adopt` handles `AdoptSubtree`, which copies one document node from `source`, and
`AdoptDocument`, which replaces everything. Both check the adopted content against the digest in
the operation before they write it.

The engine relies on three kinds of error:

- `ContractError::Unknown`: the outcome is uncertain. The engine stops, and never retries or
  carries on.
- `ContractError::Stale`: the operation no longer fits the open document.
- Any other error: the operation was rejected with a known outcome, and nothing changed.

Report `Unknown` whenever you cannot tell, for example when the application stopped responding in
the middle of a write.

`save_and_reopen` has to read the document back from storage. It must not return the state it
holds in memory. That reading is how a plan proves its change persisted.

## Step 4: prove the schema

`run_conformance(adapter, document)` takes a disposable document. For each managed property it
sets a distinct value, saves, reopens and observes the result. For each constructor it adds a
member, saves, reopens and observes it, then removes it again where removal is declared. The
result is an `api-coverage/v1` report, which lists every entry as `verified`, `unverified`,
`failed` or `not_applicable`.

- Commit the report as a golden file. `ApiCoverage::surface_changes(&golden)` lists every typed
  member that was added, removed or reclassified. Treat a non-empty result as a review: a wider
  typed surface is wider authority.
- A `failed` entry means the application does not do what the schema claims. Fix the schema or
  the adapter before you ship it. `ReferenceAdapter::with_unpersisted` plants that defect, and
  the crate's coverage tests show the kit catching it.

## Step 5: expose the two driver commands

A governed profile names your driver namespace as its `adapter`. The broker then calls two commands
under it, and the `governed` module of the crate implements both on top of your adapter:

| Command | Called by | Implementation |
| --- | --- | --- |
| `<namespace>.effect.plan {base, target}` | `governed.propose` | `plan`, then `governed::plan_report` |
| `<namespace>.effect.apply {path, typed, expected_base, expected_state}` | `governed.apply` | `governed::apply_typed` |

The commands' inputs and outputs are `GovernedPlanInput`, `GovernedPlanReport`,
`GovernedApplyInput` and `GovernedApplyReport`, and each derives a JSON Schema. In outline:

```rust
let plan = semwright_effect_governance::plan(&adapter, &input.base, &input.target).await?;
let report = governed::plan_report(&plan, &input.base, &input.target, not_observed())?;
// ... later, for effect.apply:
let applied = governed::apply_typed(&adapter, &apply_input).await?;
```

`crates/effect-governance/tests/governed.rs` runs this whole path against the reference adapter.
The report crosses the broker as JSON, comes back as apply arguments, and changes the real
document. If the real document changed in the meantime, it is left untouched.

When you declare the commands in your driver manifest:

- `effect.plan` is `mutating` and idempotent. It replaces the session's open document but never
  writes a file. `effect.apply` is `destructive` and not idempotent. It overwrites the document
  after verification.
- Constrain `base`, `target` and `path` to clean workspace-relative paths with the document's
  suffix. Constrain `expected_base` and `expected_state` to lowercase 64-character hex, and bound
  `typed` at 1024 entries (`MAX_GOVERNED_ENTRIES`).
- Give both commands a timeout that fits your largest supported document, and tag them
  `effect:plan` and `effect:apply` (`EFFECT_CAPABILITY_TAGS`).
- `not_observed` lists what your adapter never reads, such as image pixels, undo history or
  linked files. The broker shows it with every proposal, so a fully typed plan is never taken to
  mean that nothing else changed.

## Step 6: configure and grant

```toml
[[governed]]
name = "reference"
tool = "<imported capability that runs code against a document path>"
code_argument = "code"
path_argument = "path"
root = "work"
shadow_directory = "semwright-shadow"
frozen_directory = "semwright-frozen"
upstream_shadow_directory = "/workspace/shadow"
document_suffix = ".doc"
adapter = "driver.reference"
```

Create both directories under the root before the first proposal. The policy must grant
`governed`, the imported tool, `artifact.handoff` on `work`, and both of your effect commands.
The broker places a governed change in the application whose name follows `driver.` in the
adapter. Where a session holds only part of a document of that application, the owner is asked
before a change reaches outside it. If the broker does not know that application, the owner is
asked about any part the session holds.

## What the owner sees, and the limits

- `governed.propose` returns the typed operations and the opaque entries. Each opaque entry has
  an `id` (the node address, or `{"whole_document": true}`), a `kind`, the operation, and the
  evidence from `summarize`.
- `governed.apply` replays only the typed tier. It sends no target document, so bulk writes are
  reported as opaque entries, and `replay_state` is the typed state of the plan. `typed_only`
  applies the typed operations and drops the rest. `governed.adopt` copies the whole frozen
  shadow file, opaque content included.
- The approval question for a Blender apply lists the changes by datablock. For any other
  adapter it shows the arguments as they are: the operation list and the two states.
- `rounds` is 0 in reports built from a sealed plan, because the plan does not record it.
- `apply_typed` leaves `changed_on_save` empty. A driver that can say what changed when a
  reopened file does not persist as planned can fill it in.
- The Blender driver predates the shared engine and keeps its own replay. Its commands have the
  same shape, so a profile treats both kinds of adapter alike.

## Checklist before shipping

- Schema validates, and every property you mark `managed` is backed by conformance.
- State digests are stable across reopen, path and session, and incomplete readings are marked.
- An operation that is rejected leaves the document unchanged. An uncertain outcome is reported
  as `Unknown`.
- `save_and_reopen` reads the document from storage.
- The golden `api-coverage/v1` report is committed, and `surface_changes` is empty or has been
  reviewed.
- Both commands are bounded, classified and granted as described above. Tests cover the
  end-to-end path, a base that changed, and a refused apply.
- For the driver itself, the [Driver SDK guide](drivers.md) covers the manifest, the sandbox,
  validation and conformance.
