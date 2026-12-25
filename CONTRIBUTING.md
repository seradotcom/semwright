# Contributing to Semwright

Semwright is development software. Contributions are welcome through focused pull requests;
no contribution implies release approval. Read [architecture](docs/architecture.md),
[development](docs/development.md), [security](SECURITY.md) and [support](SUPPORT.md).

## Propose and reproduce

Use the public [issue tracker](https://github.com/seradotcom/semwright/issues) for non-sensitive
questions/defects. Include exact source and platform/application versions, expected and actual
results, and a small synthetic fixture. Use the enabled private vulnerability-reporting
channel for security findings. Do not paste credentials, private documents or live profiles.

## Keep changes reviewable

Use your own branch or clean checkout and preserve other contributors' work. Separate functional fixes
from documentary/evidence-only changes. Do not edit historical FAIL into PASS: append the
fix SHA, new run/job and disposition. Generated command schemas/documentation must remain
consistent with their generating contracts. Never loosen an assertion or required security
boundary just to obtain a green job.

Open pull requests as drafts and mark them ready when the work is finished: drafts run a short
set of checks and ready pull requests run the full set. See
[pull request checks](docs/ci-pull-requests.md). Describe user-visible changes in a new file under
[`changelog.d/`](changelog.d/README.md), not in `CHANGELOG.md`.

Use the affected-area CI lanes during iteration. Heavy Rust/native-runtime work belongs in
compatible disposable CI, not on a constrained shared device. The full final gates remain
separate. Record source SHA, suite SHA where different, test selection/counts, runtime and
artifact digests. Skips, filtered tests, fixtures and native application runs are not
interchangeable. See [verification](VERIFY.md) and [release blockers](RELEASE_BLOCKERS.md).

## Repository documentation

Tracked documentation should be useful to users, contributors, maintainers or reviewers. Keep
temporary planning notes, scratch files and short-lived operational notes outside the repository
(or under an ignored local-only directory). When an investigation produces lasting value, rewrite
it as an ADR, design note, test plan or evidence record before committing it. Preserve technical
provenance such as source SHAs, run IDs and failure receipts, and omit transient working notes that
do not help future contributors.

Keep documentation, source comments, fixture names, pull requests and commit messages
self-contained and product-neutral. Describe Semwright contracts, observable behavior and
reproducible evidence, rather than internal assistant conversations, task assignments,
handoff messages or unrelated projects' issue trackers. When a downstream integration
exposes a defect, prefer a synthetic fixture with generic names. References to AI
agents as supported clients and to third-party applications as integrations remain
appropriate when they explain Semwright functionality.

## Security-sensitive changes

Describe the authority/configuration impact and rollback/compatibility implications. A new
capability or Skill does not confer permissions; preserve owner grants, approval, stale-ref
checks, output validation and fail-closed unsupported-platform behavior. Security-affecting
changes need a reviewer other than their author. Automated review or CI alone does not constitute
an external audit.

## Licenses and history

Keep existing copyright, license and third-party notices. The core is MIT OR Apache-2.0;
`integrations/kicad-driver` is GPL-3.0-or-later with separate notices. Do not silently change
license scope or vendor a new dependency without its provenance. Preserve useful ADRs,
receipts, hashes and failure history. Merging, closing other contributors' PRs and publishing
releases remain maintainer decisions, not side effects of documentation cleanup.
