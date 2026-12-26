# Pull request checks

| Pull request | What runs |
| --- | --- |
| Draft | Source contracts, static lints and, when Rust code changed, formatting, Clippy and the workspace tests on Linux |
| Ready for review | Every workflow that applies to the changed paths, on all platforms |

Open work as a draft and mark it ready when it is finished. Marking it ready starts the full set.
Each later push to a ready pull request runs the full set again, so convert it back to a draft
before a round of fixes. A new push cancels the checks of the previous one.

To run one platform while the pull request is still a draft, start its workflow on the branch:

```sh
gh workflow run windows-platform.yml --ref my-branch
```

## Before merging

Workflows skipped on a draft are not evidence. This command reports whether the full set passed
on the current head commit, and prints a merge command tied to that commit:

```sh
python3 scripts/ci/pr-ready.py 123
```

It takes the changed files and the path filters of every workflow to work out which ones must
have a run on that commit, then checks each. A draft, a failed, skipped or cancelled workflow, and
a workflow that applies but has no run are all `NOT READY`. While any is queued or in progress the
answer is `RUNNING`. Runs started by a draft carry `[draft]` in their name, so they are told apart
from workflows that do not apply to the change, which have no run at all.

A stacked pull request, whose base is another branch, is also `NOT READY`. Change its base to
`main` first and mark it ready afterwards: changing the base starts no checks, and results from
before the change do not count. If it was already ready, convert it to a draft and mark it ready
again.

After a merge, `main` runs its own checks, and a newer merge replaces a run in progress. A pull
request only needs `main` merged into it when it conflicts or depends on something that changed
there. The pause for those runs is described in [main CI pause](ci-main-pause.md).

## Adding a workflow

A workflow with a `pull_request` trigger lists the `ready_for_review` type, adds `[draft]` to the
name of draft runs, skips its jobs on drafts and cancels superseded runs. Its concurrency group
ends in `draft` or `full`, so a draft run that arrives late cannot cancel the full one.
`tests/python/test_ci_iteration_policy.py` checks this. The short documentary, governance and
secret checks also run on drafts. They do not start when the pull request is marked ready, so
after a change of base they need a new push.
