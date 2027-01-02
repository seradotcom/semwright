"""Static/data contract checks. These deliberately do not claim to execute Rust."""
import json
import re
from pathlib import Path
import tomllib
import unittest
import xml.etree.ElementTree as ET
import jsonschema
import yaml

ROOT = Path(__file__).resolve().parents[2]
COMMANDS = json.loads((ROOT / "schemas/commands.json").read_text())
REGISTRY = {command["name"]: command for command in COMMANDS}

class ContractTests(unittest.TestCase):
    def test_all_command_schemas_valid(self):
        self.assertEqual(len(COMMANDS), 188)
        for command in COMMANDS:
            for key in ("input_schema", "output_schema"):
                with self.subTest(command=command["name"], kind=key):
                    jsonschema.Draft202012Validator.check_schema(command[key])

    def test_bound_provider_release_is_explicit_and_session_scoped(self):
        release = REGISTRY["providers.release_bound"]
        self.assertEqual(release["requires"], ["providers.release_bound"])
        self.assertEqual(release["backends"], ["core"])
        self.assertEqual(release["risk"], "mutating")
        self.assertEqual(release["idempotency"], "non_idempotent")
        self.assertFalse(release["dry_run"])
        self.assertFalse(release["interactive_consent"])
        self.assertFalse(release["input_schema"]["additionalProperties"])
        self.assertEqual(
            set(release["input_schema"]["required"]),
            {"provider", "root", "binding_ref"},
        )
        result = release["output_schema"]
        self.assertFalse(result["additionalProperties"])
        self.assertEqual(result["properties"]["lease_shutdown_completed"], {"const": True})
        self.assertEqual(result["properties"]["native_process_closure_inferred"], {"const": False})
        self.assertEqual(
            set(result["required"]),
            {"provider", "connection", "provider_generation", "binding_ref",
             "catalog_revision", "lease_shutdown_completed", "native_process_closure_inferred"},
        )

    def test_blender_glb_export_is_registered_and_bounded(self):
        export = REGISTRY["blender.export.glb"]
        self.assertEqual(set(export["input_schema"]["required"]), {"collection", "path"})
        self.assertFalse(export["input_schema"]["additionalProperties"])
        self.assertEqual(set(export["input_schema"]["properties"]), {"collection", "path", "animations", "active_only"})
        output = export["output_schema"]["properties"]
        self.assertEqual(output["format"]["const"], "glb")
        self.assertEqual(output["bytes"]["maximum"], 268435456)
        self.assertEqual(output["objects"]["maximum"], 2048)
        self.assertIn("sha256", export["output_schema"]["required"])
        provenance = json.loads((ROOT / "schemas/builtin-provenance.json").read_text())
        self.assertEqual(set(provenance), set(REGISTRY))
        self.assertEqual(provenance[export["name"]]["provider"], "blender-native")
        self.assertIn("artifact-out:model/3d", provenance[export["name"]]["tags"])

    def test_native_graph_reconciliation_requires_an_owner_binding_and_exact_version(self):
        command = REGISTRY["project.asset.reconcile_native"]
        self.assertEqual(command["risk"], "mutating")
        self.assertEqual(set(command["requires"]), {"filesystem.read:root", "project.manage"})
        self.assertEqual(command["backends"], ["core"])
        schema = command["input_schema"]
        self.assertFalse(schema["additionalProperties"])
        self.assertEqual(set(schema["required"]), {"root", "binding_ref", "resource", "generation", "revision"})

    def test_native_origin_is_a_closed_owner_read_without_client_receipt_admission(self):
        command = REGISTRY["project.asset.native_origin"]
        self.assertEqual(command["risk"], "read_only")
        self.assertEqual(command["requires"], ["filesystem.read:root"])
        self.assertEqual(command["backends"], ["core"])
        schema = command["input_schema"]
        self.assertFalse(schema["additionalProperties"])
        self.assertEqual(
            set(schema["required"]),
            {"root", "binding_ref", "resource", "generation", "revision", "receipt_id"},
        )
        output = command["output_schema"]
        self.assertFalse(output["additionalProperties"])
        self.assertEqual(set(output["required"]), {"project", "graph_schema", "result"})
        variants = output["properties"]["result"]["oneOf"]
        self.assertEqual([v["properties"]["state"]["const"] for v in variants],
                         ["unknown", "mux_verified"])
        self.assertEqual(variants[0]["required"], ["state"])
        self.assertTrue(all(not v["additionalProperties"] for v in variants))
        verified = variants[1]
        properties = verified["properties"]
        self.assertNotIn("sealed_tools_sha256", verified["required"])
        self.assertEqual(properties["sealed_tools_sha256"]["pattern"], "^[0-9a-f]{64}$")
        media = properties["media_inputs"]
        self.assertFalse(media["additionalProperties"])
        self.assertEqual(set(media["required"]), {"video_sha256", "audio_sha256"})
        self.assertNotIn("media_inputs", variants[0]["properties"])

    def test_native_master_recording_reuses_the_closed_owner_selector(self):
        read = REGISTRY["project.asset.native_origin"]
        write = REGISTRY["project.asset.record_native_master"]
        self.assertEqual(write["input_schema"], read["input_schema"])
        self.assertEqual(set(write["requires"]), {"filesystem.read:root", "project.manage"})
        self.assertEqual(write["backends"], ["core"])
        self.assertEqual(write["risk"], "mutating")
        self.assertEqual(write["idempotency"], "non_idempotent")
        self.assertFalse(write["dry_run"])

    def test_unique_command_names(self):
        self.assertEqual(len(COMMANDS), len(REGISTRY))

    def test_browser_semantic_action_filters_cover_advertised_actions(self):
        node_actions = set(
            REGISTRY["browser.semantic.snapshot"]["output_schema"]["properties"]["nodes"]
            ["items"]["properties"]["actions"]["items"]["enum"]
        )
        for command in ("browser.semantic.query", "browser.semantic.wait"):
            advertised = set(
                REGISTRY[command]["input_schema"]["properties"]["action"]["enum"]
            )
            self.assertEqual(advertised, node_actions, command)

    def test_browser_outputs_never_expose_internal_native_ref_markers(self):
        def contains_internal_marker(value):
            if isinstance(value, dict):
                if value.get("propertyNames") == {"const": "$ref"}:
                    return True
                return any(contains_internal_marker(child) for child in value.values())
            if isinstance(value, list):
                return any(contains_internal_marker(child) for child in value)
            return False

        for command in COMMANDS:
            if command["name"].startswith("browser."):
                self.assertFalse(
                    contains_internal_marker(command["output_schema"]),
                    command["name"],
                )

    def test_browser_upload_is_grant_scoped_sensitive_and_bounded(self):
        upload = REGISTRY["browser.element.upload"]
        self.assertEqual(upload["risk"], "secret_access")
        self.assertTrue(upload["interactive_consent"])
        self.assertEqual(
            set(upload["requires"]),
            {"browser.modify", "filesystem.read:root"},
        )
        paths = upload["input_schema"]["properties"]["paths"]
        self.assertEqual(paths["minItems"], 1)
        self.assertEqual(paths["maxItems"], 8)
        self.assertEqual(
            upload["output_schema"]["properties"]["host_source_paths_exposed_to_browser"]["const"],
            False,
        )

    def test_schema_unions_have_unique_branches(self):
        def walk(value, path):
            if isinstance(value, dict):
                for union in ("oneOf", "anyOf"):
                    variants = value.get(union)
                    if isinstance(variants, list):
                        canonical = [json.dumps(v, sort_keys=True, separators=(",", ":")) for v in variants]
                        self.assertEqual(
                            len(canonical),
                            len(set(canonical)),
                            f"duplicate {union} branches at {path}",
                        )
                for key, child in value.items():
                    walk(child, f"{path}/{key}")
            elif isinstance(value, list):
                for index, child in enumerate(value):
                    walk(child, f"{path}/{index}")

        for command in COMMANDS:
            walk(command["input_schema"], f"{command['name']}/input_schema")
            walk(command["output_schema"], f"{command['name']}/output_schema")

    def test_job_outputs_accept_bounded_progress_and_artifacts(self):
        job = {
            "id": "a" * 32,
            "command": "driver.fixture.long",
            "state": "running",
            "created_at_ms": 1,
            "cancellation_requested": False,
            "cancellable": True,
            "progress": {"completed": 2, "total": 4, "message": "halfway"},
            "artifacts": [{
                "name": "preview",
                "reference": "artifact:fixture-preview",
                "media_type": "image/png",
                "sha256": "b" * 64,
                "bytes": 128,
            }],
            "result_omitted": False,
        }
        for name in ("jobs.start", "jobs.get", "jobs.cancel"):
            jsonschema.validate({"job": job}, REGISTRY[name]["output_schema"])
        jsonschema.validate({"jobs": [job]}, REGISTRY["jobs.list"]["output_schema"])

    def test_every_input_is_closed(self):
        for command in COMMANDS:
            with self.subTest(command=command["name"]):
                self.assertEqual(command["input_schema"]["type"], "object")
                self.assertIs(command["input_schema"]["additionalProperties"], False)

    def test_every_output_has_a_closed_top_level_contract(self):
        def assert_closed(schema):
            if schema.get("type") == "object":
                self.assertTrue(schema.get("properties"))
                self.assertIs(schema.get("additionalProperties"), False)
                return
            variants = schema.get("oneOf") or schema.get("anyOf") or schema.get("allOf")
            self.assertTrue(variants)
            for variant in variants:
                assert_closed(variant)

        for command in COMMANDS:
            with self.subTest(command=command["name"]):
                assert_closed(command["output_schema"])

    def test_workflow_outputs_have_no_unbounded_object_escape_hatches(self):
        def walk(value, path):
            if isinstance(value, dict):
                self.assertIsNot(
                    value.get("additionalProperties"),
                    True,
                    f"unbounded workflow output object at {path}",
                )
                for key, child in value.items():
                    walk(child, f"{path}/{key}")
            elif isinstance(value, list):
                for index, child in enumerate(value):
                    walk(child, f"{path}/{index}")

        for command in COMMANDS:
            if command["name"].startswith("workflow."):
                walk(command["output_schema"], command["name"])

    def test_all_descriptors_bounded(self):
        for command in COMMANDS:
            with self.subTest(command=command["name"]):
                self.assertRegex(command["name"], r"^[a-z0-9_.-]{1,128}$")
                self.assertTrue(command["requires"])
                # The setup question waits five minutes for the owner's answer, and the
                # command has to outlive it.
                limit = 330000 if command["name"] == "permissions.project.use" else 300000
                self.assertLessEqual(command["timeout_ms"], limit)
                self.assertGreater(command["timeout_ms"], 0)
                self.assertTrue(command["backends"])
                self.assertIn(command["idempotency"], ("read_only", "idempotent", "non_idempotent", "destructive"))

    def test_no_unrestricted_code_surface(self):
        for command in REGISTRY:
            self.assertNotIn(command, ("shell.exec", "browser.evaluate", "blender.python.exec", "system.sudo"))

    def test_backend_internal_arguments_rejected(self):
        validator = jsonschema.Draft202012Validator(REGISTRY["ui.invoke"]["input_schema"])
        self.assertFalse(validator.is_valid({"ref": "ui:" + "a" * 32, "_target": {}}))

    def test_ref_rejects_native_identifiers(self):
        validator = jsonschema.Draft202012Validator(REGISTRY["window.focus"]["input_schema"])
        for ref in ("0x12345", "123", "/org/a11y/root", "win:short", "win:" + "A" * 32):
            self.assertFalse(validator.is_valid({"ref": ref}))
        self.assertTrue(validator.is_valid({"ref": "win:" + "a" * 32}))

    def test_cli_payload_examples(self):
        cases = [("ui.find", {"selector": {"role": "button", "name": {"op": "exact", "value": "Save"}, "states": []}}), ("pointer.click", {"button": "left", "ref": "win:" + "a" * 32}), ("ui.snapshot", {"max_nodes": 200, "max_depth": 5, "actionable": True})]
        for name, payload in cases:
            jsonschema.validate(payload, REGISTRY[name]["input_schema"])

    def test_recipe_static_budgets_and_commands(self):
        for path in sorted((ROOT / "recipes").glob("*.yaml")):
            recipe = yaml.safe_load(path.read_text())
            self.assertEqual(recipe["version"], 1)
            self.assertTrue(0 < len(recipe["steps"]) <= 64)
            ids = set()
            for step in recipe["steps"]:
                self.assertNotIn(step["id"], ids)
                ids.add(step["id"])
                command = REGISTRY[step["command"]]
                self.assertLessEqual(step["timeout_ms"], command["timeout_ms"])
                self.assertNotIn(command["name"], ("recipe.run", "recipe.validate"))
                attempts = step.get("retry", {}).get("attempts", 1)
                if attempts > 1:
                    self.assertIn(command["idempotency"], ("read_only", "idempotent"))

    def test_toml_parses(self):
        for path in ROOT.rglob("*.toml"):
            with self.subTest(path=str(path.relative_to(ROOT))):
                tomllib.loads(path.read_text())

    def test_canonical_cli_is_semwright(self):
        manifest = tomllib.loads((ROOT / "crates" / "cli" / "Cargo.toml").read_text())
        binaries = {entry["name"]: entry["path"] for entry in manifest.get("bin", [])}
        self.assertEqual(binaries, {"semwright": "src/semwright.rs"})
        self.assertFalse((ROOT / "crates" / "cli" / "src" / "computerctl.rs").exists())

    def test_workspace_local_paths_exist(self):
        cargo = tomllib.loads((ROOT / "Cargo.toml").read_text())
        for dependency in cargo["workspace"]["dependencies"].values():
            if isinstance(dependency, dict) and "path" in dependency:
                self.assertTrue((ROOT / dependency["path"] / "Cargo.toml").is_file())
        for crate in (ROOT / "crates").iterdir():
            cargo = tomllib.loads((crate / "Cargo.toml").read_text())
            for binary in cargo.get("bin", []):
                self.assertTrue((crate / binary["path"]).is_file(), str(crate))

    def test_frontends_cannot_import_live_backends(self):
        for name in ("cli", "mcp", "tui"):
            manifest = tomllib.loads((ROOT / "crates" / name / "Cargo.toml").read_text())
            deps = manifest["dependencies"]
            for forbidden in ("semwright-backends", "semwright-adapters", "semwright-core", "zbus", "x11rb"):
                self.assertNotIn(forbidden, deps)

    def test_no_placeholder_rust_macros(self):
        for path in (ROOT / "crates").rglob("*.rs"):
            self.assertNotRegex(path.read_text(), r"\b(?:todo|unimplemented)!\s*\(", str(path))

    def test_gnome_xml_well_formed(self):
        text = (ROOT / "bridges/gnome/extension.js").read_text()
        xml = re.search(r"const XML = `(.*?)`;", text, re.S).group(1)
        root = ET.fromstring(xml)
        self.assertEqual([m.attrib["name"] for m in root.findall("interface/method")], ["Hello", "Snapshot", "Execute"])

    def test_bridge_metadata(self):
        for path in (ROOT / "bridges").rglob("metadata.json"):
            self.assertIsInstance(json.loads(path.read_text()), dict)

    def test_semantic_ui_outputs_use_closed_rich_nodes(self):
        node_schema = REGISTRY["ui.hit_test"]["output_schema"]["$defs"]["semantic_node"]
        self.assertIs(node_schema["additionalProperties"], False)
        self.assertIs(node_schema["properties"]["facets"]["additionalProperties"], False)
        self.assertEqual(
            set(node_schema["properties"]["facets"]["properties"]),
            {"text", "value", "selection", "table", "document", "hypertext", "image", "scroll", "window", "transform"},
        )
        sample = {
            "ref": "ui:" + "a" * 32,
            "node_id": "ui-node:fixture",
            "role": "image",
            "name": "Architecture diagram",
            "description": "",
            "help": "Semwright architecture",
            "accessibility_id": "architecture",
            "framework": "gtk4",
            "attributes": {"class": "diagram"},
            "relations": [{"kind": "labelled_by", "targets": ["ui:" + "b" * 32]}],
            "facets": {"image": {"description": "Architecture graph", "locale": "en-US"}},
            "states": ["enabled"],
            "actions": [],
            "app": "org.semwright.Fixture",
            "parent_ref": None,
            "bounds": {
                "x": -10.25,
                "y": 20.5,
                "width": 640.5,
                "height": 360.25,
                "coordinate_space": "screen",
            },
            "children_count": 0,
        }
        jsonschema.validate(sample, node_schema)
        invalid = dict(sample)
        invalid["native_hwnd"] = "0x1234"
        self.assertFalse(jsonschema.Draft202012Validator(node_schema).is_valid(invalid))

    def test_browser_semantic_completeness_matrix_is_closed(self):
        coverage = json.loads((ROOT / "adapters" / "chromium" / "CDP_COVERAGE.json").read_text())
        self.assertEqual(coverage["completeness"]["status"], "complete")
        self.assertIs(coverage["completeness"]["agent_arbitrary_javascript"], False)
        self.assertIs(coverage["completeness"]["raw_cdp_exposed"], False)
        for row in coverage["domains"] + coverage["intents"]:
            status = row["status"]
            self.assertFalse(status.startswith("planned"), row)
            self.assertFalse(status.startswith("blocked"), row)
        self.assertEqual(coverage["domains"][-3]["name"], "Runtime")
        self.assertEqual(coverage["domains"][-3]["status"], "unsupported_by_design")
        self.assertIn("browser.element.upload", REGISTRY)
        self.assertIn("browser.element.drag_to", REGISTRY)
        self.assertIn("browser.page.scroll", REGISTRY)

    def test_runtime_schema_has_no_remote_refs(self):
        def walk(value):
            if isinstance(value, dict):
                for key, child in value.items():
                    if key == "$ref":
                        self.assertTrue(child.startswith("#"))
                    walk(child)
            elif isinstance(value, list):
                for child in value:
                    walk(child)
        walk(COMMANDS)

if __name__ == "__main__":
    unittest.main()
