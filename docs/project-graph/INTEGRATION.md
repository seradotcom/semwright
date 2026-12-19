# Integration — Project Graph C

## Frozen inputs and ownership
Main baseline: `b736d41b61c4a4146c9e75c16796e251b025e69f`.
Consumed Composition C0: `26602e4b25929be869d69ef28fef4dd9713180d7`, isolated cherry-pick `63ba119ec7c2577163941b4eae605bb48399a624`.
Composition C1 inspected at `7ed5b848e4d2e7af235d6166e6f93e0cf0bac90d`; not consumed as an integrated AV dependency. Effect Conformance reviewed P0, but no Effect Conformance native adapter is imported. No native Godot/Blender/Composition/Audio receipt acceptance is claimed by this historical checkpoint.

Project Graph owns its crate, tests, workflow, scripts, documentation and continuity package. Rebuild uses the shared Composition PlanVault; Project Graph does not create a scheduler, general execution engine or private copy of the common model. Workspace package/lock changes and the additive platform observation change are separate commits. Native application integrations remain independent consumers/providers.

## Delivered component API
`semwright-project-graph` provides logical identities/revisions/receipt contracts, ProjectGraph, ProjectAccess, independent Knowledge dimensions, scoped QueryCursors/impact/provenance, declared portable manifests, ScopedObserver bookkeeping, a durable external-operation intent ledger and typed rebuild preparation. `project.asset.provenance` exposes only the active visible producer, visible exact inputs, bounded known/possible direct derivatives and typed reasons; `truncated` counts only visible returned derivative coverage while `unknown_frontier` records hidden/incomplete evidence. Optional feature `store` enables the private SQLite GraphStore. The trusted host, not a deserializable client argument, constructs ProjectAccess and registered receipt/revision adapters.

The source defines `RebuildCatalog` and the P1 rebuild handoff separately. Registry now has a host-only `register_preparation_relation(production, preparation)` boundary: providers cannot publish it through aliases/tags/object types, both endpoints must belong to the same provider/version, and descriptor digests are pinned. Core exposes an immutable `RebuildCatalogSnapshot`; the current runtime binding includes the active provider identity, generation and connection. Provider refresh removes the relation and requires explicit host re-registration, so a stale reservation cannot silently follow a new generation. `execute_rebuild_preparation` revalidates the binding then calls the ordinary Broker path; schema, policy, audit, cancellation and provider-generation checks remain authoritative. There is still no `project.rebuild.execute` route, scheduler or serialized-command replay.

For native read-only/import/readback evidence, use the separate host-only revision admission boundary. `RevisionCandidate` carries explicit schema version, LogicalAssetId, fingerprint/equivalence, binding generation, ObservationRef and Coverage but deliberately omits ProjectId, Owner and AssetRevision. A trusted `RevisionAdapter` is registered for the exact ResourceKey + EvidenceSource + method/version; admission binds authenticated Owner, ProjectId, current asset/generation and allocates the AssetRevision. `accept_revision` records an observation only and never creates a production activity. Raw `RevisionRecord` promotion and a public `project.revision.admit` route do not exist. The built-in scoped-file reconcile path uses the same adapter.

## Broker runtime route
The candidate registers bounded `project.*` built-ins through the existing core execution path. They receive the normal schema validation, policy check, audit, execution gate, cancellation/timeout handling and output validation before Project Graph code runs. Read routes require the named `filesystem.read:root` grant. Mutating private graph-state routes additionally require explicit `project.manage`; a filesystem read grant alone cannot create, rebind, tombstone or import project state.

With an owner-configured native resource association, callers of
`project.asset.provenance` may provide `root` and `native` (`provider`, `resource`,
`stable_id`) in place of `root`, `project` and `asset`. Core resolves the
canonical project and the retained locator within that owner's grants. The
native response includes the revisions used and last observed for visible
producer inputs from the same Graph snapshot. A native locator registered as
`motionwright-saved-master` version 1 can also report `subject_sha256` when
the scoped result exposes an admitted producer and the asset has an observed
byte fingerprint. Registration and observation admission remain Host operations.

The Broker's existing audit chain can bind the arguments and result of a
successful live MLT mux to its original provider invocation using two canonical
JSON SHA-256 digests. Only the digests are retained, alongside the existing
invocation provenance. A missing or rotated audit record supplies no proof.
The commitment carries no authorization, project association or Graph revision.

The daemon configures the private graph service under its protected state directory using `platform-services::current_user_principal()`. That principal is derived from the OS user only (`uid` on Unix, user SID on Windows), excludes Broker/logon session identity and is never accepted from request JSON. Session IDs remain ephemeral and bind cursors/request evidence, not durable ownership. The project root boundary fingerprints the resolved root path so symlink retargeting invalidates access.

There is intentionally no `project.receipt.admit` or `project.rebuild.execute` capability. Receipt admission remains a registered trusted-host API. Typed rebuild proposal/reservation remains C/A library functionality; the trusted capability-to-preparation mapping and Broker handoff are now host APIs rather than client capabilities. Native owners/integrators register only relationships they own, then use A's vault/controller lifecycle around the Broker preparation call.

The additive `ScopedRoot::observe_file` API and Linux implementation are separately committed product primitives. Unsupported hosts retain the default Unsupported implementation. Linux tests use disposable files and prove only bounded instance observation; they are not Broker or Blender/Godot/AV E2E.

### Asset route contract (identity, revision, limits, preconditions)
- **Identity vs revision.** `asset_…` is the stable logical identity and survives `rebind`. `rev_…` is a content revision minted for each admitted observation, so it changes even when bytes repeat; compare `contract.content_digest` for content equality. `register`, `reconcile` and `rebind` return a `contract` block with `identity`, `binding_generation`, `revision`, `revision_basis`, `content_digest`, `observation`, `observation_limit_bytes` and `next_action`.
- **Observed vs estimated.** `revision_basis = observed` means this request read exact bytes and admitted them. `estimated` means the revision shown is the last accepted one and was not confirmed now (for example `observation = instance_replaced`, `offline`, `denied`); `none` means nothing has been observed.
- **Replacement needs an explicit rebind.** Editors such as Godot save by writing a sibling and renaming it over the original, which creates a new file instance. Reconcile never adopts the new instance implicitly; it reports `observation = instance_replaced` and `next_action = project.asset.rebind`.
- **Explicit limit.** The scoped-file observation ceiling is inclusive: `max_bytes` defaults to and may not exceed 4,194,304 bytes (4 MiB). A larger file fails with `ResourceExhausted` and the transaction records nothing.
- **No duplicate identities.** `project.asset.register` rejects a path that already has a live (non-tombstoned) identity with `Conflict` and names it; tombstone first to register the path as a new identity.
- **If-Match.** `reconcile`, `rename`, `rebind` and `tombstone` accept `expected_revision` (`null` = nothing observed yet). A mismatch fails with `Conflict` before any state changes, so a late retry cannot apply on top of state it never saw.

## Host sequence
The daemon selects protected owner/project storage outside application grants and derives the durable owner from the authenticated OS user. Each request still carries its fresh Broker session and current policy/grant fingerprint. Opening a project verifies the private owner/project header plus the exact resolved configured root boundary. Query visibility is intersected before names/counts are produced. Native resources still require stable Godot/Blender resolver/projection contracts; paths or matching names are not native identity.

For a future non-read-only external rebuild operation, the host must transactionally persist PREPARED, then APPLYING before dispatch, call the existing Broker/provider path, and finally persist the admitted receipt plus terminal intent state together. An interrupted APPLYING record is reconciled as UNKNOWN, never retried implicitly. That native dispatch route is not exposed by the current `project.*` command set.

Consumption order is main + the agreed Composition contract, then Project Graph P0/P1, then reviewed native/effect/audio adapters. If C0 is already in the integration base, do not cherry-pick another copy. Reconcile Cargo/workspace history normally; do not copy common sources or use local checkout paths from Cargo.

Downstream Project Graph C13 is now externally certified without changing Project Graph source: Blender final `e753248ed33b345554b0e7c3c8d521e666751d6f` run 36680849875/artifact 11082381172 produced GLB `d3a4ba15f14ad6d3fba680c2d1db6d6d7584fb5254d2df8fd1c070870e9b0fd2`; Godot final `7eaf8de059bb871d525dd5a72b617a9bc6f1d0f6` run 36829474317 passed native authoring, persistence, export, hostile, cross-app and source-package gates. Cross-app artifact 11146548136 contains the matching admitted Project Graph apply receipt and preserves UNKNOWN coverage rather than promoting incomplete evidence. Project Graph C14 remains separate: Audio is certified, but AV must consume it and publish one combined AV/audio SHA before Project Graph may admit that path.

## Persistence and migration
Store schema 1 uses a versioned header, append-only hash-chained journal and materialized asset index. The optional instance-binding event is additive; old records without instance evidence remain unbound. Older readers cannot be assumed to accept new event variants. Unknown schemas fail closed. Explicit index repair only rebuilds from a verified canonical journal. Backups are bounded private snapshots restored into a new directory, not portable sharing manifests. See CONSISTENCY.md for budgets and non-claims.

## Commands and evidence
Run the committed diagnostic selector in GitHub Actions only: `python3 scripts/project-graph/run-suite.py auto`. It verifies the exact checkout SHA. `store` exercises model/store/Skill tests, strict lint, schemas and rustdoc. `full` additionally runs Broker `project.*` policy/owner/session integration tests, the durable OS-principal regression, daemon compile wiring and four bounded fuzz targets. `lockfile` and `fuzz-lock` only resolve dependencies and explicitly do not count as tests. A new fix requires a new commit/run. P0 evidence remains run 36502360629 / job 109195916146 at SHA 6ee52b428310370d3ad438a13964086a63f48367; later evidence is recorded per exact SHA.

The continuity Skill binds real discovery plus registered `project.*` descriptors. Its examples are schema checks and execute zero project operations; the separate Broker integration tests exercise actual project routes with synthetic private roots. Native Godot/Blender/Composition/Audio continuity and rebuild execution remain separate gates. No PROJECT_GRAPH_READY, native cross-app acceptance, independent R16 closure or merge to main is implied by this component documentation.
