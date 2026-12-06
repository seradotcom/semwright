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

`artifact.handoff` checks `expected_sha256` against the source. Its normal
overwrite does not condition publication on the destination's prior revision;
`overwrite: false` only provides no-replace when supported. Repeated handoffs
may write again, and repeating a registration may create another logical ID.
The current operations do not provide durable retry deduplication or a
destination compare-and-swap against independent concurrent writers.
