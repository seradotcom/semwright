"""Unit tests for the eval harness that need neither Blender nor a model API."""
import json
import re
import sys
import unittest
from pathlib import Path

EVALS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(EVALS))

from harness import agent, evidence  # noqa: E402
from harness.schema import SchemaError, validate  # noqa: E402
from blender import runtime, toolsets  # noqa: E402

DRIVER_RS = EVALS.parent / "crates/driver-blender/src/main.rs"
SHARED_DATA_RS = EVALS.parent / "crates/types/src/shared_data.rs"


class SchemaTests(unittest.TestCase):
    def setUp(self):
        self.tools = {tool.name: tool for tool in toolsets.semwright_tools()}

    def test_accepts_a_driver_call(self):
        schema = self.tools["semantic_property_set"].input_schema
        validate(schema, {"ref": "blender-rna/v1/materials/V29vZA@1", "property": "default_value", "value": [1, 0, 0, 1]})

    def test_rejects_unknown_and_missing_arguments(self):
        schema = self.tools["semantic_property_set"].input_schema
        with self.assertRaises(SchemaError):
            validate(schema, {"ref": "blender-rna/v1/materials/V29vZA@1", "property": "x", "value": 1, "force": True})
        with self.assertRaises(SchemaError):
            validate(schema, {"ref": "blender-rna/v1/materials/V29vZA@1", "value": 1})
        with self.assertRaises(SchemaError):
            validate(schema, {"ref": "not-a-ref-at-all-xx", "property": "x", "value": 1})

    def test_rejects_wrong_types(self):
        schema = self.tools["semantic_property_set"].input_schema
        with self.assertRaises(SchemaError):
            validate(schema, {"ref": "blender-rna/v1/materials/V29vZA@1", "property": "x", "value": 1, "allow_shared": "yes"})


class ToolsetTests(unittest.TestCase):
    def test_tool_names_are_valid_for_model_apis(self):
        for arm in ("plain", "semwright"):
            for tool in toolsets.tools_for(arm):
                self.assertRegex(tool.name, r"^[A-Za-z0-9_-]{1,64}$")

    def test_semwright_catalog_offers_the_guard_and_the_copy(self):
        tools = {tool.command: tool for tool in toolsets.semwright_tools()}
        self.assertIn("driver.blender.semantic.datablock.copy", tools)
        self.assertIn("allow_shared", tools["driver.blender.semantic.property.set"].input_schema["properties"])

    def test_every_tool_a_refusal_names_is_offered(self):
        commands = {tool.command for tool in toolsets.semwright_tools()}
        for hint in toolsets.SHARED_HINTS.values():
            named = set(re.findall(r"driver\.blender\.[a-z_]+(?:\.[a-z_]+)*", hint))
            self.assertTrue(named, hint)
            self.assertLessEqual(named, commands)
        # The harness saves the result, so the model cannot get a file refusal unless it can save.
        if "driver.blender.file.save" in commands:
            self.assertIn("driver.blender.file.save_new", commands)

    def test_shared_hints_match_the_driver(self):
        source = SHARED_DATA_RS.read_text(encoding="utf-8")
        for hint in toolsets.SHARED_HINTS.values():
            self.assertIn(json.dumps(hint), source)

    def test_fixed_error_texts_match_the_driver(self):
        source = DRIVER_RS.read_text(encoding="utf-8")
        for text in (toolsets.REJECTED_MESSAGE, toolsets.STALE_MESSAGE):
            self.assertIn(json.dumps(text), source)

    def test_file_refusals_match_the_product_wording(self):
        source = (Path(__file__).resolve().parents[2] / "crates/types/src/file_refusal.rs").read_text(encoding="utf-8")
        for message in toolsets.FILE_REFUSALS.values():
            self.assertIn(f'"{message}"', source)

    def test_shared_message_format(self):
        detail = {"rna_type": "Material", "name": "Wood", "objects": ["A", "B"], "count": 3, "complete": True, "hint": "copy"}
        self.assertTrue(toolsets.shared_message(detail).startswith("Material 'Wood' is shared by 3 objects (A, B, ...). To change only one user"))


class FakeProcess:
    def __init__(self, replies):
        self.replies = replies
        self.calls = []

    def call(self, command, args):
        self.calls.append((command, args))
        return self.replies.pop(0)


class StagedRuntimeTests(unittest.TestCase):
    def test_blender_gets_the_files_that_the_product_stages(self):
        runners = runtime.DRIVER_SRC / "bin"
        for runner in ("session_runner.rs", "session_runner/windows.rs"):
            source = (runners / runner).read_text(encoding="utf-8")
            staged = set(re.findall(r'package\s*\.join\("([^"]+)"\)', source)) - {"__init__.py"}
            self.assertEqual(set(runtime.RUNTIME_FILES), staged, runner)


class LoopTests(unittest.TestCase):
    def test_scripted_plan_receives_results_and_counts(self):
        seen = []

        def plan():
            seen.append((yield "get_scene_info", {}))
            seen.append((yield "execute_blender_code", {"code": "print(1)"}))

        process = FakeProcess([{"ok": True, "data": {"objects": []}}, {"ok": True, "data": {"ok": False, "output": "Traceback"}}])
        tools = toolsets.plain_tools()
        transcript = agent.run_loop(agent.provider_for("scripted", "reference", plan), "system", "prompt", tools,
                                    lambda tool, args: toolsets.invoke(process, tool, args))
        self.assertEqual(transcript.stop, "end_turn")
        statuses = [event["status"] for event in transcript.events if event["type"] == "tool"]
        self.assertEqual(statuses, ["ok", "error"])
        self.assertEqual(json.loads(seen[0]), {"objects": []})

    def test_shared_refusal_is_reported_like_the_driver(self):
        tool = next(tool for tool in toolsets.semwright_tools() if tool.name == "semantic_property_set")
        detail = {"rna_type": "Material", "name": "Wood", "objects": ["Chair.001", "Chair.002"], "count": 2, "complete": True, "hint": "copy"}
        process = FakeProcess([{"ok": False, "error": {"code": "Conflict", "shared": detail}}, {"ok": False, "error": {"code": "NotFound"}}])
        args = {"ref": "blender-rna/v1/materials/V29vZA@1", "property": "default_value", "value": [1, 0, 0, 1]}
        refused = toolsets.invoke(process, tool, args)
        self.assertEqual(refused.status, "refused_shared")
        self.assertIn("is shared by 2 objects (Chair.001, Chair.002)", refused.text)
        other = toolsets.invoke(process, tool, args)
        self.assertEqual(json.loads(other.text), {"error": {"code": "NotFound", "message": "Blender rejected the typed operation"}})
        stale = toolsets.invoke(FakeProcess([{"ok": False, "error": {"code": "StaleReference"}}]), tool, args)
        self.assertEqual(json.loads(stale.text)["error"], {"code": "StaleReference", "message": toolsets.STALE_MESSAGE})

    def test_invalid_input_never_reaches_blender(self):
        tool = next(tool for tool in toolsets.semwright_tools() if tool.name == "semantic_property_set")
        process = FakeProcess([])
        outcome = toolsets.invoke(process, tool, {"ref": "x"})
        self.assertEqual(outcome.status, "error")
        self.assertEqual(process.calls, [])

    def test_unknown_tool_is_an_error_not_a_crash(self):
        def plan():
            yield "no_such_tool", {}

        transcript = agent.run_loop(agent.provider_for("scripted", "reference", plan), "s", "p", toolsets.plain_tools(), lambda *_: None)
        self.assertEqual(transcript.events[0]["status"], "error")


class FederatedTokenTests(unittest.TestCase):
    ENV = {
        "ACTIONS_ID_TOKEN_REQUEST_URL": "https://actions.example/token?v=1", "ACTIONS_ID_TOKEN_REQUEST_TOKEN": "request",
        "ANTHROPIC_FEDERATION_RULE_ID": "fdrl_1", "ANTHROPIC_ORGANIZATION_ID": "org",
        "ANTHROPIC_SERVICE_ACCOUNT_ID": "svac_1", "ANTHROPIC_WORKSPACE_ID": "wrkspc_1",
    }

    def test_token_is_renewed_with_a_new_identity_token(self):
        from unittest import mock

        sent, clock = [], [1000.0]

        def urlopen(request, timeout):
            sent.append(request)
            if request.full_url.startswith("https://actions.example/"):
                reply = {"value": f"jwt{len(sent)}"}
            elif request.full_url.endswith("/oauth/token"):
                reply = {"access_token": f"access{len(sent)}", "expires_in": 600}
            else:
                reply = {"content": [{"type": "text", "text": "ok"}]}
            response = mock.MagicMock()
            response.__enter__.return_value.read.return_value = json.dumps(reply).encode()
            return response

        with mock.patch.dict(agent.os.environ, self.ENV, clear=True), \
                mock.patch.object(agent.urllib.request, "urlopen", urlopen), \
                mock.patch.object(agent.time, "monotonic", lambda: clock[0]):
            provider = agent.provider_for("anthropic", "m")
            provider.start("s", "p", [])
            provider.step()
            clock[0] += 400
            provider.step()
            clock[0] += 30
            provider.step()

        exchanges = [json.loads(request.data) for request in sent if request.full_url.endswith("/oauth/token")]
        self.assertEqual([body["assertion"] for body in exchanges], ["jwt1", "jwt5"])
        self.assertEqual(exchanges[0]["federation_rule_id"], "fdrl_1")
        self.assertEqual(exchanges[0]["workspace_id"], "wrkspc_1")
        self.assertIn("&audience=https%3A%2F%2Fapi.anthropic.com", sent[0].full_url)
        used = [request.get_header("Authorization") for request in sent if request.full_url.endswith("/messages")]
        self.assertEqual(used, ["Bearer access2", "Bearer access2", "Bearer access6"])

    def test_a_retry_asks_for_the_token_again(self):
        from unittest import mock

        sent, tokens = [], iter(["old", "new"])

        def urlopen(request, timeout):
            sent.append(request.get_header("Authorization"))
            if len(sent) == 1:
                raise agent.urllib.error.HTTPError(request.full_url, 503, "busy", {}, None)
            response = mock.MagicMock()
            response.__enter__.return_value.read.return_value = b"{}"
            return response

        with mock.patch.object(agent.urllib.request, "urlopen", urlopen), mock.patch.object(agent.time, "sleep"):
            agent._post("https://api.example/", lambda: {"authorization": next(tokens)}, {})
        self.assertEqual(sent, ["old", "new"])

    def test_a_failed_exchange_is_retried_with_a_new_identity_token(self):
        from unittest import mock

        used = []

        def post(url, headers, body, attempts):
            used.append(body["assertion"])
            if len(used) == 1:
                raise RuntimeError("model API returned HTTP 503 (unknown error)")
            return {"access_token": "access", "expires_in": 600}

        with mock.patch.dict(agent.os.environ, self.ENV, clear=True), mock.patch.object(agent, "_post", post), \
                mock.patch.object(agent.time, "sleep"), \
                mock.patch.object(agent.FederatedToken, "_identity", side_effect=["jwt1", "jwt2"]):
            self.assertEqual(agent.FederatedToken().get(), "access")
        self.assertEqual(used, ["jwt1", "jwt2"])

    def test_openai_calls_in_a_reply_cut_short_do_not_run(self):
        from unittest import mock

        call = {"id": "1", "function": {"name": "t", "arguments": "{}"}}
        for reason in ("length", "content_filter"):
            reply = {"choices": [{"finish_reason": reason, "message": {"role": "assistant", "content": None, "tool_calls": [call]}}]}
            with mock.patch.dict(agent.os.environ, {"OPENAI_API_KEY": "k"}), mock.patch.object(agent, "_post", return_value=reply):
                transcript = agent.run_loop(agent.provider_for("openai", "m"), "s", "p", [], lambda *_: self.fail("ran a call"))
            self.assertEqual((transcript.stop, transcript.turns, transcript.events), (reason, 1, []))

    def test_calls_in_a_reply_cut_short_do_not_run(self):
        from unittest import mock

        reply = {"stop_reason": "max_tokens", "content": [{"type": "tool_use", "id": "1", "name": "t", "input": {}}]}
        with mock.patch.dict(agent.os.environ, {"ANTHROPIC_API_KEY": "k"}), mock.patch.object(agent, "_post", return_value=reply):
            transcript = agent.run_loop(agent.provider_for("anthropic", "m"), "s", "p", [], lambda *_: self.fail("ran a call"))
        self.assertEqual((transcript.stop, transcript.turns, transcript.events), ("max_tokens", 1, []))

    def test_prompt_cache_is_requested_and_counted(self):
        from unittest import mock

        reply = {"stop_reason": "end_turn", "content": [{"type": "text", "text": "ok"}],
                 "usage": {"input_tokens": 10, "cache_read_input_tokens": 900, "cache_creation_input_tokens": 90, "output_tokens": 5}}
        with mock.patch.dict(agent.os.environ, {"ANTHROPIC_API_KEY": "k"}), mock.patch.object(agent, "_post", return_value=reply) as post:
            transcript = agent.run_loop(agent.provider_for("anthropic", "m"), "s", "p", [], lambda *_: None)
        self.assertEqual(post.call_args.args[2]["cache_control"], {"type": "ephemeral"})
        self.assertEqual((transcript.input_tokens, transcript.cache_read_tokens, transcript.cache_write_tokens, transcript.output_tokens),
                         (1000, 900, 90, 5))

    def test_missing_configuration_is_named(self):
        from unittest import mock

        env = {key: value for key, value in self.ENV.items() if key != "ANTHROPIC_WORKSPACE_ID"}
        with mock.patch.dict(agent.os.environ, env, clear=True), self.assertRaisesRegex(RuntimeError, "ANTHROPIC_WORKSPACE_ID"):
            agent.provider_for("anthropic", "m")


class ChildEnvironmentTests(unittest.TestCase):
    """The plain arm runs model-written Python, so Blender must never see the provider keys."""

    PARENT = {"PATH": "/usr/bin", "HOME": "/home/user", "ANTHROPIC_API_KEY": "secret", "OPENAI_API_KEY": "secret",
              "GITHUB_TOKEN": "secret", "AWS_SECRET_ACCESS_KEY": "secret",
              "ACTIONS_ID_TOKEN_REQUEST_TOKEN": "secret", "PYTHONPATH": "/somewhere"}

    def test_allow_list_drops_secrets(self):
        env = runtime.child_environment(self.PARENT)
        self.assertEqual(env, {"PATH": "/usr/bin", "HOME": "/home/user", "PYTHONNOUSERSITE": "1"})
        self.assertFalse([key for key in env if key.endswith("_API_KEY") or "TOKEN" in key or "SECRET" in key])

    def test_blender_is_started_with_the_reduced_environment(self):
        from unittest import mock

        with mock.patch.dict(runtime.os.environ, self.PARENT, clear=True), mock.patch.object(runtime.subprocess, "run") as run:
            runtime.BlenderCommand(bpy_python="/usr/bin/python3").run(Path("fixture.py"), [])
        env = run.call_args.kwargs["env"]
        self.assertNotIn("ANTHROPIC_API_KEY", env)
        self.assertNotIn("OPENAI_API_KEY", env)
        self.assertNotIn("GITHUB_TOKEN", env)

    def test_arm_process_passes_the_reduced_environment(self):
        source = (EVALS / "blender/runtime.py").read_text()
        self.assertEqual(source.count("env=child_environment()"), 2)


def record(**overrides):
    value = {
        "schema_version": 1, "eval": "blender-preservation-v1", "run_id": "r1", "arm": "plain", "prompt": "natural",
        "provider": "anthropic", "model": "m", "reference": None, "status": "PASS",
        "checks": {"target_is_red": "PASS"}, "collateral_objects": [],
        "metrics": {name: 1 for name in evidence.METRICS},
    }
    value.update(overrides)
    return value


class EvidenceTests(unittest.TestCase):
    def test_pass_requires_every_check(self):
        with self.assertRaises(evidence.InvalidRecord):
            evidence.validate_record(record(checks={"target_is_red": "FAIL"}))
        with self.assertRaises(evidence.InvalidRecord):
            evidence.validate_record(record(checks={}))

    def test_scripted_runs_name_their_plan(self):
        with self.assertRaises(evidence.InvalidRecord):
            evidence.validate_record(record(provider="scripted"))

    def test_summary_counts_without_a_score(self):
        runs = [record(), record(run_id="r2", status="FAIL", checks={"target_is_red": "FAIL"}, collateral_objects=["Table"])]
        summary = evidence.summarize([evidence.validate_record(item) for item in runs])
        self.assertIsNone(summary["score"])
        row = summary["rows"][0]
        self.assertEqual((row["runs"], row["passes"], row["runs_with_collateral_damage"]), (2, 1, 1))
        self.assertIn("| 1/2 | 0/2 | 1/2 |", evidence.markdown(summary))

    def test_a_run_the_filter_stopped_is_counted_apart(self):
        for stop in ("refusal", "content_filter"):
            self.assertEqual(evidence.outcome("FAIL", stop), "STOPPED")
            # The file is what counts: a finished task passes even if the last reply was cut off.
            self.assertEqual(evidence.outcome("PASS", stop), "PASS")
        for stop in ("end_turn", "max_tokens", "max_turns"):
            self.assertEqual(evidence.outcome("FAIL", stop), "FAIL")
        stopped = record(status="STOPPED", stop="refusal", checks={"target_is_red": "FAIL"}, collateral_objects=["Table"])
        summary = evidence.summarize([evidence.validate_record(item) for item in (record(run_id="r2"), stopped)])
        row = summary["rows"][0]
        self.assertEqual((row["runs"], row["passes"], row["stopped_by_filter"], row["errors"], row["runs_with_collateral_damage"]), (2, 1, 1, 0, 1))
        with self.assertRaises(evidence.InvalidRecord):
            evidence.validate_record(record(status="STOPPED", stop="end_turn", checks={"target_is_red": "FAIL"}))


if __name__ == "__main__":
    unittest.main()
