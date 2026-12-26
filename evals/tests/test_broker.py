"""The scripted operator, and the broker lane against semwrightd's deterministic fixtures.

The live test needs built binaries; it runs when SEMWRIGHT_EVAL_BIN names their directory (CI's
broker job sets it) and is skipped otherwise.
"""
import json
import os
import pty
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

EVALS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(EVALS))

from blender import broker  # noqa: E402
from blender.preservation import references  # noqa: E402
from harness import authority  # noqa: E402

QUESTION = (
    "\nSEMWRIGHT HUMAN APPROVAL\nCommand: driver.blender.semantic.property.set\nBackend: driver:blender\n"
    "Risk: MutatingReversible\nSet default_value\nBroker desktop I/O is locked while this question is pending.\n"
    "Type exactly: approve 0123abcd4567\n"
    "To stop being asked for similar changes in this session, type instead:\n"
    "  session-command 0123abcd4567   (this command only)\n"
    "  session-provider 0123abcd4567   (any command of this provider at this risk or lower)\n> "
)


class DecideTests(unittest.TestCase):
    def test_policies(self):
        body = QUESTION.split("Command: driver.blender.semantic.property.set\n", 1)[1]
        self.assertEqual(broker.decide("once", "task", body), ("approve", "0123abcd4567"))
        self.assertEqual(broker.decide("session-command", "task", body), ("session-command", "0123abcd4567"))
        self.assertEqual(broker.decide("session-provider", "task", body), ("session-provider", "0123abcd4567"))
        # Setup and teardown are the harness's own steps: approved once whatever the policy.
        self.assertEqual(broker.decide("session-provider", "setup", body), ("approve", "0123abcd4567"))

    def test_no_session_offer_means_approve_once(self):
        body = "Backend: x\nType exactly: approve 99\n"
        self.assertEqual(broker.decide("session-provider", "task", body), ("approve", "99"))
        with self.assertRaises(ValueError):
            broker.decide("once", "task", "no challenge here")


class OperatorTests(unittest.TestCase):
    def test_answers_questions_on_the_terminal(self):
        master, slave = pty.openpty()
        operator = broker.Operator(master, "session-command")
        operator.phase = "task"
        operator.start()
        try:
            os.write(slave, QUESTION.encode())
            answer = b""
            deadline = time.monotonic() + 5
            while b"\n" not in answer and time.monotonic() < deadline:
                answer += os.read(slave, 256)
            self.assertIn(b"session-command 0123abcd4567", answer)
            self.assertEqual(operator.summary()["task_questions"], 1)
            self.assertEqual(operator.questions[0]["command"], "driver.blender.semantic.property.set")
            self.assertTrue(operator.questions[0]["session_offered"])
        finally:
            os.close(slave)
            operator.join(timeout=5)
            os.close(master)


class ReferenceExpectationTests(unittest.TestCase):
    def test_mismatches_are_named(self):
        measured = {"measured": True, "human_interventions": {"count": 3}, "unneeded_authority": {"count": 1, "session_grants_issued": 3}}
        self.assertEqual(references.authority_mismatches(measured, {"human_interventions": 3, "unneeded_authority": 1}), [])
        self.assertEqual(references.authority_mismatches(measured, {"unneeded_authority": 2}), ["unneeded_authority: expected 2, got 1"])
        self.assertEqual(references.authority_mismatches(authority.not_measured("x"), {"human_interventions": 1}), ["authority was not measured"])

    def test_every_broker_reference_names_a_policy(self):
        for name, (_, expected, policy, measures) in references.BROKER_REFERENCES.items():
            self.assertIn(policy, broker.OPERATOR_POLICIES, name)
            self.assertEqual(expected, "PASS", name)
            self.assertEqual(set(measures), {"human_interventions", "unneeded_authority", "session_grants_issued"}, name)


class StartupTests(unittest.TestCase):
    def test_a_failed_start_leaves_no_temporary_folder(self):
        with tempfile.TemporaryDirectory() as folder:
            base = Path(folder)
            for name in broker.BINARIES:
                (base / name).write_text("")
                (base / name).chmod(0o700)
            made = base / "made"
            made.mkdir()
            with mock.patch.object(broker, "blender_root", return_value=(base, base / "blender", "5.3.1")), \
                    mock.patch.object(broker.shutil, "which", return_value="/usr/bin/bwrap"), \
                    mock.patch.object(broker.tempfile, "mkdtemp", return_value=str(made)), \
                    self.assertRaises(FileNotFoundError):
                broker.BrokerProcess("blender", str(base), base / "missing.blend", base, "once")
            self.assertFalse(made.exists())


@unittest.skipUnless(os.environ.get("SEMWRIGHT_EVAL_BIN"), "set SEMWRIGHT_EVAL_BIN to the built binaries")
class FakeBrokerTests(unittest.TestCase):
    """The whole lane (pty, operator, CLI, audit window, measures) on the broker's fixtures."""

    def run_policy(self, policy):
        bin_dir = Path(os.environ["SEMWRIGHT_EVAL_BIN"])
        root = Path(tempfile.mkdtemp(prefix="sw-fake-"))
        try:
            os.chmod(root, 0o700)
            for name in ("runtime", "state", "home"):
                (root / name).mkdir(mode=0o700)
            config = root / "daemon.toml"
            config.write_text('[policy]\nprofile = "observe"\nallow = ["clipboard.write", "clipboard.read"]\nconfirm_mutations = true\n')
            os.chmod(config, 0o600)
            env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": str(root / "home"),
                   "XDG_RUNTIME_DIR": str(root / "runtime"), "XDG_STATE_HOME": str(root / "state")}
            socket_path = root / "runtime/b.sock"
            pid, operator = broker.start_broker(
                [str(bin_dir / "semwrightd"), "--fake", "--config", str(config), "--socket", str(socket_path), "--approval-console"],
                env, root / "daemon.log", socket_path, policy, 60)
            audit_dir = root / "runtime/semwright/fake-state/audit"

            def call(command, args):
                result = subprocess.run([str(bin_dir / "semwright"), "--socket", str(socket_path), "--session-file", str(root / "runtime/c"),
                                         "--json", "execute", command, "--args-json", json.dumps(args)],
                                        capture_output=True, text=True, timeout=60, env=env)
                return json.loads(result.stdout.splitlines()[-1])

            try:
                setup = call("clipboard.write", {"text": "setup"})
                operator.phase = "task"
                task = [call("clipboard.write", {"text": f"step {index}"}) for index in range(3)]
                task.append(call("clipboard.read", {}))
                operator.phase = "teardown"
                replies = [setup, *task, call("clipboard.write", {"text": "teardown"})]
                measures = authority.measure(broker.settled_records(audit_dir, {reply["request_id"] for reply in task}))
            finally:
                broker.stop(pid)
            return replies, measures, operator.summary(), (root / "daemon.log").read_text()
        finally:
            shutil.rmtree(root, ignore_errors=True)

    def test_audit_window_counts_only_the_task(self):
        # Built-in fixtures offer no session permission (only installed drivers do), so every
        # policy falls back to approving once. The three task writes and the clipboard read (secret
        # access) each ask; the harness's setup and teardown writes stay outside the window. The Blender broker job
        # checks the session policies with the real driver.
        for policy, (interventions, issued, unneeded) in {"once": (4, 0, 0), "session-provider": (4, 0, 0)}.items():
            with self.subTest(policy=policy):
                replies, measures, operator, log = self.run_policy(policy)
                self.assertTrue(all(reply.get("ok") for reply in replies), (replies, log[-2000:]))
                self.assertEqual(operator["task_questions"], interventions, operator)
                self.assertEqual(len(operator["questions"]), interventions + 2, operator)
                self.assertFalse(any(question["session_offered"] for question in operator["questions"]), operator)
                self.assertEqual(measures["human_interventions"]["count"], interventions, measures)
                self.assertEqual(measures["human_interventions"]["by_surface"], {"console": interventions} if interventions else {})
                self.assertEqual(measures["unneeded_authority"]["session_grants_issued"], issued, measures)
                self.assertEqual(measures["unneeded_authority"]["count"], unneeded, measures)


if __name__ == "__main__":
    unittest.main()
