from base64 import b64encode
from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
NOT_DRAFT = "github.event.pull_request.draft != true"
DRAFT_GROUP = "-${{ github.event.pull_request.draft && 'draft' || 'full' }}"
# Short checks that also run on drafts.
DRAFT_WORKFLOWS = {"effect-governance.yml", "installer-scripts.yml", "r16-closeout.yml",
                   "repository-secret-scan.yml"}
DRAFT_JOBS = {"scope", "source-contracts", "static-lints", "draft-check"}


def load(path):
    spec = spec_from_file_location(path.stem.replace("-", "_"), path)
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class CiIterationPolicyTests(unittest.TestCase):
    def test_global_pr_workflows_have_scope_jobs(self):
        for name in ["ci.yml", "native-integrations.yml", "security.yml"]:
            text = (WORKFLOWS / name).read_text()
            self.assertIn("  scope:\n", text, name)
            self.assertIn("ci-affected-areas.py", text, name)

    def test_packaging_and_supply_chain_are_final_only(self):
        for name in ["packaging-certification.yml", "supply-chain.yml"]:
            head = (WORKFLOWS / name).read_text().split("jobs:", 1)[0]
            self.assertIn("workflow_call:", head, name)
            self.assertIn("workflow_dispatch:", head, name)
            self.assertNotIn("pull_request:", head, name)
            self.assertNotIn("push:\n", head, name)

    def test_expensive_platform_live_workflows_are_path_scoped(self):
        for name in ["platformization-macos.yml", "live-x11-ewmh.yml", "live-plasma.yml"]:
            head = (WORKFLOWS / name).read_text().split("jobs:", 1)[0]
            self.assertRegex(head, r"pull_request:\n    types: \[.*\]\n    paths:\n", name)
            self.assertIn("workflow_call:", head, name)

    def pull_request_workflows(self):
        for path in sorted(WORKFLOWS.glob("*.yml")):
            workflow = yaml.safe_load(path.read_text(encoding="utf-8"))
            triggers = workflow[True]  # YAML 1.1 reads the key "on" as a boolean.
            if "pull_request" in triggers and path.name not in DRAFT_WORKFLOWS:
                yield path.name, triggers["pull_request"], workflow

    def test_heavy_jobs_wait_until_the_pull_request_is_ready(self):
        for name, trigger, workflow in self.pull_request_workflows():
            self.assertIn("ready_for_review", (trigger or {}).get("types", []), name)
            self.assertIn("format('[draft] {0}'", workflow.get("run-name", ""), name)
            for job, spec in workflow["jobs"].items():
                condition = str(spec.get("if", ""))
                if name == "ci.yml" and job in DRAFT_JOBS:
                    continue
                if "github.event_name == 'workflow_dispatch' &&" in condition:
                    continue
                self.assertIn(NOT_DRAFT, condition, f"{name}: {job}")

    def test_a_new_push_cancels_superseded_runs(self):
        for name, _, workflow in self.pull_request_workflows():
            if name == "motion-canvas-windows-render.yml":
                continue  # Its Node build is reused by later runs and must finish.
            cancel = str(workflow.get("concurrency", {}).get("cancel-in-progress"))
            self.assertIn(cancel, {"True", "${{ github.event_name == 'pull_request' }}"}, name)

    def test_a_draft_run_cannot_cancel_a_full_one(self):
        # A push and the "ready" event can arrive in either order.
        for name, _, workflow in self.pull_request_workflows():
            if name == "effect-conformance.yml":
                continue  # Changing it needs a review of its pinned sources; add the suffix then.
            if "concurrency" not in workflow:
                continue
            self.assertTrue(workflow["concurrency"]["group"].endswith(DRAFT_GROUP), name)


class PullRequestReadyTests(unittest.TestCase):
    WORKFLOWS = {
        "ci.yml": "on:\n  pull_request:\n",
        "godot.yml": "on:\n  pull_request:\n    paths: ['crates/driver-godot/**', 'Cargo.lock']\n",
        "release.yml": "on:\n  push:\n    tags: ['v*']\n",
    }

    def setUp(self):
        self.module = load(ROOT / "scripts/ci/pr-ready.py")

    def evaluate(self, runs, *, draft=False, files=("crates/driver-godot/src/lib.rs",), statuses=(),
                 base="main", events=()):
        def get(path):
            if "/issues/1/events" in path:
                return list(events) if path.endswith("page=1") else []
            if "/pulls/1/files" in path:
                return [{"filename": name} for name in files] if path.endswith("page=1") else []
            if "/pulls/1" in path:
                head = {"sha": "abc", "ref": "topic"}
                return {"state": "open", "draft": draft, "head": head, "merge_commit_sha": "merge",
                        "base": {"ref": base, "repo": {"default_branch": "main"}}}
            if "/contents/" in path:
                self.assertTrue(path.endswith("?ref=merge"), path)
                name = path.split("?")[0].rsplit("/", 1)[-1]
                if name == "workflows":
                    return [{"name": name} for name in self.WORKFLOWS]
                return {"content": b64encode(self.WORKFLOWS[name].encode()).decode()}
            if "/actions/runs" in path:
                self.assertIn("head_sha=abc", path)
                return {"total_count": len(runs), "workflow_runs": runs}
            if "/check-runs" in path:
                return {"total_count": 0, "check_runs": []}
            return {"total_count": len(statuses), "statuses": list(statuses)}

        sha, problems, running = self.module.evaluate(get, "owner/name", 1)
        self.assertEqual(sha, "abc")
        return problems, running

    @staticmethod
    def run_of(name, conclusion="success", number=1, title="Fix a thing",
               created="2026-01-02T00:00:00Z"):
        return {
            "id": number,
            "path": f".github/workflows/{name}",
            "name": title,  # GitHub reports the run name here, not the workflow's.
            "display_title": title,
            "head_branch": "topic",
            "created_at": created,
            "status": "completed" if conclusion else "queued",
            "conclusion": conclusion,
            "html_url": "",
        }

    def test_every_workflow_for_the_changed_files_passed(self):
        self.assertEqual(self.evaluate([self.run_of("ci.yml"), self.run_of("godot.yml")]), ([], []))

    def test_missing_workflow_is_not_ready(self):
        problems, _ = self.evaluate([self.run_of("ci.yml")])
        self.assertEqual(len(problems), 1)
        self.assertIn("godot.yml applies to the changed files", problems[0])

    def test_workflow_for_other_files_is_not_missing(self):
        self.assertEqual(self.evaluate([self.run_of("ci.yml")], files=["README.md"]), ([], []))

    def test_draft_only_run_is_not_ready(self):
        # The short set succeeds and a heavy workflow is skipped as a whole.
        runs = [
            self.run_of("ci.yml", title="[draft] Fix a thing"),
            self.run_of("godot.yml", "skipped", title="[draft] Fix a thing"),
        ]
        problems, _ = self.evaluate(runs)
        self.assertEqual(problems, ["2 workflows last ran from the draft"])
        self.assertIn("it is a draft", self.evaluate(runs, draft=True)[0])

    def test_run_after_the_draft_replaces_it(self):
        runs = [
            self.run_of("ci.yml", number=3),
            self.run_of("godot.yml", number=4),
            self.run_of("ci.yml", title="[draft] Fix a thing"),
            self.run_of("godot.yml", "skipped", 2, "[draft] Fix a thing"),
        ]
        self.assertEqual(self.evaluate(runs), ([], []))

    def test_draft_run_that_started_last_does_not_hide_the_full_one(self):
        drafts = [
            self.run_of("ci.yml", number=5, title="[draft] Fix a thing"),
            self.run_of("godot.yml", "skipped", 6, "[draft] Fix a thing"),
        ]
        passed = [self.run_of("ci.yml", number=3), self.run_of("godot.yml", number=4)]
        self.assertEqual(self.evaluate(drafts + passed), ([], []))
        problems, _ = self.evaluate([*drafts, passed[0], self.run_of("godot.yml", "cancelled", 4)])
        self.assertEqual(len(problems), 1)
        self.assertIn("godot.yml: cancelled", problems[0])

    def test_stacked_pull_request_is_not_ready(self):
        runs = [self.run_of("ci.yml"), self.run_of("godot.yml")]
        self.assertEqual(self.evaluate(runs, base="feat/other")[0], ["its base is feat/other, not main"])

    def test_runs_from_before_the_base_changed_do_not_count(self):
        runs = [self.run_of("ci.yml", created="2026-01-04T00:00:00Z"), self.run_of("godot.yml")]
        for event in ("base_ref_changed", "automatic_base_change_succeeded"):
            changed = {"event": event, "created_at": "2026-01-03T00:00:00Z"}
            problems, _ = self.evaluate(runs, events=[changed])
            self.assertEqual(len(problems), 1, event)
            self.assertIn("godot.yml: its latest run is from before the base", problems[0])
        earlier = {"event": "base_ref_changed", "created_at": "2026-01-01T00:00:00Z"}
        other = {"event": "labeled", "created_at": "2026-01-05T00:00:00Z"}
        self.assertEqual(self.evaluate(runs, events=[earlier, other]), ([], []))

    def test_unfinished_and_unsuccessful_runs_are_not_ready(self):
        passed = self.run_of("ci.yml")
        for conclusion in ("skipped", "cancelled", "failure", "timed_out", "action_required"):
            problems, _ = self.evaluate([passed, self.run_of("godot.yml", conclusion)])
            self.assertEqual(len(problems), 1, conclusion)
            self.assertIn(conclusion, problems[0])
        queued = [passed, self.run_of("godot.yml", None, 2), self.run_of("godot.yml")]
        self.assertEqual(self.evaluate(queued), ([], ["godot.yml"]))

    def test_checks_from_other_services_count(self):
        runs = [self.run_of("ci.yml"), self.run_of("godot.yml")]
        self.assertTrue(self.evaluate(runs, statuses=[{"context": "x", "state": "failure"}])[0])
        self.assertEqual(self.evaluate(runs, statuses=[{"context": "x", "state": "pending"}]), ([], ["x"]))

    def test_path_filters_follow_github_rules(self):
        self.assertTrue(self.module.path_matches("crates/platform-*/**", "crates/platform-linux/src/a.rs"))
        self.assertFalse(self.module.path_matches("scripts/*.py", "scripts/ci/pr-ready.py"))
        self.assertFalse(self.module.path_matches("Cargo.toml", "crates/core/Cargo.toml"))
        for unsupported in ("!docs/**", "**/README.md"):
            with self.assertRaises(ValueError):
                self.module.path_matches(unsupported, "docs/README.md")

    def test_every_pull_request_filter_is_understood(self):
        for path in WORKFLOWS.glob("*.yml"):
            self.module.applies(path.read_text(encoding="utf-8"), ["README.md"])


class ChangelogEntriesTests(unittest.TestCase):
    def test_entries_move_to_unreleased_once(self):
        module = load(ROOT / "scripts/dev/collect-changelog.py")
        with TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "changelog.d").mkdir()
            (root / "changelog.d/README.md").write_text("# Notes\n")
            (root / "changelog.d/b.md").write_text("- B\n")
            (root / "changelog.d/a.md").write_text("- A\n  more\n")
            (root / "CHANGELOG.md").write_text("# Changelog\n\n## Unreleased\n\n- Old\n")
            self.assertEqual(module.collect(root), ["a.md", "b.md"])
            self.assertEqual(module.collect(root), [])
            text = (root / "CHANGELOG.md").read_text()
            self.assertEqual(text, "# Changelog\n\n## Unreleased\n\n- A\n  more\n- B\n- Old\n")
            self.assertTrue((root / "changelog.d/README.md").exists())


if __name__ == "__main__":
    unittest.main()
