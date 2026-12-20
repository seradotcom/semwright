"""Tests for the intervention and unneeded-authority measures, on fixture audit records."""
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

EVALS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(EVALS))

from harness import authority, evidence  # noqa: E402

CORE_LIB = EVALS.parent / "crates/core/src/lib.rs"
CORE_AUDIT = EVALS.parent / "crates/core/src/audit.rs"
TAG = authority.session_tag("session-a")
OTHER = authority.session_tag("session-b")


def entry(sequence, phase="finish", command="driver.blender.semantic.material.set", tag=TAG, unix_ms=None, decision="allow", grant=None, approval=None):
    value = {
        "sequence": sequence, "unix_ms": 1_000 + sequence if unix_ms is None else unix_ms, "phase": phase, "command": command,
        "request_id": f"r{sequence}", "session_tag": tag, "backend": "blender", "decision": decision,
        "ok": True if phase == "finish" else None, "error_code": None, "outcome_known": phase != "start",
        "duration_ms": 1, "previous": "0" * 64, "hash": "0" * 64,
    }
    if grant:
        value["grant"] = grant
    if approval:
        value["approval"] = {"shown": approval[0], "answer": approval[1]}
    return value


def task_records():
    return [
        # Asked once in the window, approved for the session; the grant then covers two writes.
        entry(1, "start", decision="require_confirmation"),
        entry(2, decision="allow_after_confirmation", grant="g-used", approval=(["window"], "approved_for_session")),
        entry(3, decision="allow_under_grant", grant="g-used"),
        entry(4, command="driver.blender.semantic.object.set", decision="allow_under_grant", grant="g-used"),
        # Asked in the client, approved once.
        entry(5, decision="allow_after_client_confirmation", approval=(["client"], "approved_in_client")),
        # Approved for the session, never used again: unneeded authority.
        entry(6, command="driver.blender.semantic.datablock.copy", decision="allow_after_confirmation", grant="g-idle", approval=(["client", "window"], "approved_for_session")),
        # Needed approval, but no surface could show it: nobody was interrupted.
        entry(7, phase="abandoned", decision="deny", approval=([], "not_shown")),
        # Declined.
        entry(8, decision="deny", approval=(["window"], "declined")),
        # Another session in the same journal.
        entry(9, tag=OTHER, decision="allow_after_confirmation", grant="g-other", approval=(["window"], "approved_for_session")),
    ]


class MeasureTests(unittest.TestCase):
    def test_counts_both_measures_for_one_session(self):
        measures = authority.measure(authority.select(task_records(), [TAG]))
        interventions = measures["human_interventions"]
        self.assertEqual(interventions["count"], 4)
        self.assertEqual(interventions["by_answer"], {"approved_for_session": 2, "approved_in_client": 1, "declined": 1})
        self.assertEqual(interventions["by_surface"], {"client": 2, "window": 3})
        self.assertEqual(interventions["needed_but_not_shown"], 1)
        unneeded = measures["unneeded_authority"]
        self.assertEqual((unneeded["count"], unneeded["session_grants_issued"]), (1, 2))
        self.assertEqual(unneeded["session_grants_unused"], ["g-idle"])
        used = next(grant for grant in unneeded["grants"] if grant["grant"] == "g-used")
        self.assertEqual(used["uses"], 2)
        self.assertEqual(used["used_by"], ["driver.blender.semantic.material.set", "driver.blender.semantic.object.set"])
        self.assertIsNone(unneeded["rules"])
        self.assertEqual(measures["requests"], 7)

    def test_start_records_are_not_requests(self):
        measures = authority.measure([entry(1, "start", approval=(["window"], "approved_once"))])
        self.assertEqual((measures["requests"], measures["human_interventions"]["count"]), (0, 0))

    def test_time_window_and_inherited_grants(self):
        # A grant issued before the window and used inside it is not charged to this task.
        chosen = authority.select(task_records(), [TAG], since_ms=1_003, until_ms=1_005)
        measures = authority.measure(chosen)
        self.assertEqual(measures["unneeded_authority"]["session_grants_issued"], 0)
        self.assertEqual(measures["unneeded_authority"]["requests_under_inherited_grants"], 2)
        self.assertEqual(measures["human_interventions"]["count"], 1)

    def test_selects_by_request_id_and_sequence(self):
        chosen = authority.select(task_records(), request_ids={"r5", "r6", "r9"})
        self.assertEqual([record["sequence"] for record in chosen], [5, 6, 9])
        chosen = authority.select(task_records(), [TAG], since_sequence=5, until_sequence=6)
        self.assertEqual(authority.measure(chosen)["unneeded_authority"]["session_grants_unused"], ["g-idle"])

    def test_rejects_bad_tags_and_unknown_answers(self):
        with self.assertRaises(ValueError):
            authority.select(task_records(), ["session-a"])
        with self.assertRaises(authority.AuditFormatError):
            authority.measure([entry(1, approval=(["window"], "approved_forever"))])

    def test_reads_rotations_oldest_first_without_duplicates(self):
        records = task_records()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "audit.jsonl.2").write_text("".join(json.dumps(item) + "\n" for item in records[:3]))
            (root / "audit.jsonl.1").write_text("".join(json.dumps(item) + "\n" for item in records[2:6]))
            (root / "audit.jsonl").write_text("".join(json.dumps(item) + "\n" for item in records[6:]) + "\n")
            (root / "audit.jsonl.tmp").write_text("not a rotation")
            self.assertEqual([path.name for path in authority.journal_files(root)], ["audit.jsonl.2", "audit.jsonl.1", "audit.jsonl"])
            loaded = authority.load_journal(root)
            self.assertEqual([item["sequence"] for item in loaded], list(range(1, 10)))
            self.assertEqual(authority.measure_directory(root, [TAG])["unneeded_authority"]["count"], 1)
            out = subprocess.run([sys.executable, str(EVALS / "run.py"), "measure", directory, "--session", "session-a"],
                                 capture_output=True, text=True, check=True).stdout
            self.assertTrue(out.startswith("interventions=4 (not shown 1) unneeded_authority=1 of 2 session grants\n"), out)
            (root / "audit.jsonl").write_text("{broken\n")
            with self.assertRaises(authority.AuditFormatError):
                authority.load_journal(root)


class RecordTests(unittest.TestCase):
    def base(self, **overrides):
        value = {
            "schema_version": 1, "eval": "blender-preservation-v1", "run_id": "r1", "arm": "semwright", "prompt": "natural",
            "provider": "anthropic", "model": "m", "reference": None, "status": "PASS",
            "checks": {"target_is_red": "PASS"}, "metrics": {name: 1 for name in evidence.METRICS},
        }
        value.update(overrides)
        return value

    def test_unmeasured_runs_say_why_and_summarize_as_na(self):
        with self.assertRaises(evidence.InvalidRecord):
            evidence.validate_record(self.base(authority={"measures_version": 1, "measured": False}))
        record = evidence.validate_record(self.base(authority=authority.not_measured("no broker")))
        row = evidence.summarize([record])["rows"][0]
        self.assertIsNone(row["median_human_interventions"])
        self.assertEqual(row["runs_with_authority_measured"], 0)
        self.assertIn("| n/a | n/a |", evidence.markdown(evidence.summarize([record])))
        self.assertIn("interventions=n/a", authority.headline(record["authority"]))

    def test_measured_runs_summarize_medians(self):
        measured = authority.measure(authority.select(task_records(), [TAG]))
        records = [evidence.validate_record(self.base(run_id=f"r{index}", authority=measured)) for index in (1, 2)]
        row = evidence.summarize(records)["rows"][0]
        self.assertEqual((row["median_human_interventions"], row["median_unneeded_authority"]), (4, 1))
        self.assertEqual(row["runs_with_authority_measured"], 2)


class BrokerContractTests(unittest.TestCase):
    """The measures read strings the broker writes; fail here if the broker renames them."""

    def test_answers_match_the_broker(self):
        trace = CORE_LIB.read_text().split("fn trace(", 1)[1].split("audit::ApprovalTrace {", 2)[1]
        self.assertEqual(set(re.findall(r'=> "([a-z_]+)"', trace)), set(authority.ANSWERS))

    def test_decision_and_fields_match_the_broker(self):
        lib = CORE_LIB.read_text()
        self.assertIn(f'audit.decision("{authority.UNDER_GRANT}")', lib)
        audit = CORE_AUDIT.read_text()
        for field in ("pub shown: Vec<String>", "pub answer: String", "pub grant: Option<String>", "pub session_tag: String", "pub unix_ms: u64"):
            self.assertIn(field, audit)
        for phase in authority.FINISHING_PHASES | {"start"}:
            self.assertIn(f'"{phase}".into()', audit)
        self.assertIn("[..16]", audit.split("fn tag(", 1)[1].split("}", 1)[0])


if __name__ == "__main__":
    unittest.main()
