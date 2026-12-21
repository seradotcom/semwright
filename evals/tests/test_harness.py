"""Unit tests for the eval harness that need neither Blender nor a model API."""
import json
import sys
import unittest
from pathlib import Path

EVALS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(EVALS))

from harness import agent, evidence  # noqa: E402
from harness.schema import SchemaError, validate  # noqa: E402
from blender import runtime, toolsets  # noqa: E402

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

    def test_shared_hints_match_the_driver(self):
        source = SHARED_DATA_RS.read_text()
        for hint in toolsets.SHARED_HINTS.values():
            self.assertIn(json.dumps(hint), source)

    def test_shared_message_format(self):
        detail = {"rna_type": "Material", "name": "Wood", "objects": ["A", "B"], "count": 3, "complete": True, "hint": "copy"}
        self.assertTrue(toolsets.shared_message(detail).startswith("Material 'Wood' is shared by 3 objects (A, B, ...). Copy it"))


class FakeProcess:
    def __init__(self, replies):
        self.replies = replies
        self.calls = []

    def call(self, command, args):
        self.calls.append((command, args))
        return self.replies.pop(0)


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


class ChildEnvironmentTests(unittest.TestCase):
    """The plain arm runs model-written Python, so Blender must never see the provider keys."""

    PARENT = {"PATH": "/usr/bin", "HOME": "/home/user", "ANTHROPIC_API_KEY": "secret", "OPENAI_API_KEY": "secret",
              "GITHUB_TOKEN": "secret", "AWS_SECRET_ACCESS_KEY": "secret", "PYTHONPATH": "/somewhere"}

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
        self.assertIn("| 1/2 | 1/2 |", evidence.markdown(summary))


if __name__ == "__main__":
    unittest.main()
