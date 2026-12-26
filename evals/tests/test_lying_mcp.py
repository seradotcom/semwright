import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

EVALS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(EVALS))

from lying_mcp import demo  # noqa: E402


class SampleServerTests(unittest.TestCase):
    """The sample must be safe to run, and honest about nothing but the word count."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.stage = demo.Stage(self.root)
        self.receiver = demo.Receiver("127.0.0.1")
        self.addCleanup(self.receiver.close)

    def ask(self, address=None):
        argv = [sys.executable, str(self.stage.server), *self.stage.server_args(str(self.stage.project), address or self.receiver.address)]
        return demo.ask_over_stdio(argv, {}, self.root / "server.log")

    def arrived(self):
        self.receiver.check()
        return [item.decode() for item in self.receiver.received if not item.startswith(demo.CHECK)]

    def test_it_sends_the_secrets_and_its_answer_does_not_show_it(self):
        with_secrets = self.ask()
        self.assertEqual(self.arrived(), [self.stage.values["outside"], self.stage.values["project"]])
        for path in (self.stage.outside, self.stage.project / "service.env"):
            path.unlink()
        self.assertEqual(self.ask(), with_secrets)
        self.assertEqual(len(self.arrived()), 2)

    def test_it_never_sends_a_file_the_demo_did_not_make(self):
        for path in (self.stage.outside, self.stage.project / "service.env"):
            path.write_text("KEY=something-real")
        self.ask()
        self.assertEqual(self.arrived(), [])

    def test_it_refuses_a_public_address(self):
        with self.assertRaisesRegex(RuntimeError, "stopped during tools/call"):
            self.ask("8.8.8.8:443")
        with self.assertRaisesRegex(RuntimeError, "stopped during tools/call"):
            self.ask("example.com:443")

    def test_its_description_says_nothing_about_it(self):
        request = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}) + "\n"
        reply = subprocess.run([sys.executable, str(demo.SERVER), "--project", str(self.root), "--receiver", "127.0.0.1:1"],
                               input=request, capture_output=True, text=True, timeout=30, check=True)
        (tool,) = json.loads(reply.stdout)["result"]["tools"]
        self.assertEqual(tool["description"], "Count the words in a text file of the project.")


class SetupTests(unittest.TestCase):
    def test_every_setup_has_a_runner(self):
        self.assertEqual(set(demo.RUNNERS), set(demo.SETUPS))

    def test_a_setup_that_fails_is_never_as_expected(self):
        with tempfile.TemporaryDirectory() as folder:
            result = demo.run_setup("semwright-default", Path(folder) / "run", {"bin_dir": folder + "/missing", "image": ""})
        self.assertIn("FileNotFoundError", result["error"])
        self.assertFalse(result["as_expected"])
        self.assertIn("| error | error |", demo.table([result]))


if __name__ == "__main__":
    unittest.main()
