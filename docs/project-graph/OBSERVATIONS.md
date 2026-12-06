# Project Graph file observations

`project.asset.register` records a logical identity and attempts a bounded file
observation. A successful command does not necessarily contain a revision.
`project.asset.reconcile` and `project.asset.rebind` also report the attempted
observation in `result.observation`:

- `status: observed` means the bytes were read and a revision was recorded at
  that observation. It does not approve the bytes or reserve the file against
  subsequent changes.
- `status: not_observed` includes a `reason`, the requested `limit_bytes` and a
  `next_action`. The asset remains registered; `latest_revision` may be null or
  may refer to an older observation. Do not interpret it as the failed attempt.

`read_limit_exceeded` identifies a bounded-read failure. The default and
maximum for these commands are 4,194,304 bytes; a caller may choose a smaller
`max_bytes`. A bound file can be reconciled when it fits the budget. If no file
instance was ever bound, a later successful read alone does not establish
identity: an explicit `rebind` is required when observation is possible. Do not
alter an asset merely to fit the budget without authorization. Other resource
exhaustion is reported separately and is not necessarily a file-size failure.

An instance mismatch produces `continuity_unproven`, not a new revision. Only
use `rebind` after the owner has decided the replacement belongs to the same
logical asset. Identical bytes do not prove instance continuity. Denial,
unavailability and an unsupported observer do not prove that the file is absent.

`project.asset.inspect` reads graph state, not the current file or its metadata.
`content_observation.status` is `not_revalidated` and its
`last_observed_revision` is historical. The endpoint does not report `current`
freshness based solely on an old file read; reconcile is needed for a new
observation. The graph's recorded existence, verification and divergence are
also historical evidence, not an assertion about today's file or approval.
An observation can identify bytes without proving a workflow or application
accepted them; `verification: UNKNOWN` is not an approval.
When a new observation creates a different revision, a previous receipt's
`PASS` or `FAIL` does not transfer to that revision, even for identical bytes.
The original verdict remains available in its historical receipt.

`project.revisions` returns pages in revision-ID order. Its `after` cursor is a
revision ID, not a timestamp; it is not chronological. Retrieve the necessary
pages and explicitly compare `observed_unix_ms` if observation order matters.

## Registration retries

`project.asset.register` accepts an optional `idempotency_key` of 1–128 ASCII
letters, digits, underscores or hyphens. Generate a distinct key per intended
registration and reuse it for retries, including after a lost response or a
broker restart. A key is scoped to the authenticated principal and project;
it is not a grant and normal policy and visibility checks still apply.
Use a fresh transport request ID for each retry: the daemon rejects reuse of an
ID in the same session before the keyed registration reaches Project Graph.

For the first keyed registration, `registration.status` is `created`. A matching
retry returns `already_applied` without reading the file or creating an asset.
`registration.original_observation` describes the first committed attempt only;
the retry's `observation.reason` is `idempotent_replay`, not a new observation.
The returned graph snapshot does not confirm current file contents. Reusing a
key with different normalized arguments is a conflict. A collected or no-longer-
visible asset is not recreated, and access to its historical result is denied.
Calls without a key remain non-idempotent.

For an existing version-1 store, the first keyed registration requires explicit
`allow_store_upgrade: true`; old readers cannot open the upgraded store. The
key record and registration are committed together. Keys are retained for the
life of the journal, including after garbage collection, up to 20,000 per
project. When full, new keys are rejected instead of evicting old keys.
The store's write transaction includes the bounded file read. Its byte limit is
not a wall-clock bound: a blocked filesystem can delay other project writers.
If the journal is lost or restored from an older backup, it may not contain
later keys: reconcile outstanding operations before retrying; this contract
does not provide exactly-once behavior across rollback or independent copies.

`artifact.handoff` checks `expected_sha256` against the source. Its normal
overwrite does not condition publication on the destination's prior revision;
`overwrite: false` only provides no-replace when supported. Repeated handoffs
may write again. A registration retry without a key may create another logical
ID. Handoff does not provide durable retry deduplication or destination
compare-and-swap against independent concurrent writers.
