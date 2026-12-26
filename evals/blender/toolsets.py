"""The tools each Blender arm offers a model, and how a tool call becomes a bridge request.

semwright: driver commands from semwright-tools.json. That catalog is checked against the Rust
descriptors by `eval_tool_catalog_matches_driver_descriptors` in crates/driver-blender/src/main.rs,
so names, descriptions and input schemas are the ones the driver publishes. Input is validated
against the schema before it reaches Blender and failures are reported the way the driver reports
them: the error code, a fixed message, and for shared-data refusals the same English sentence.

plain: a scene summary and arbitrary Python, the common shape of Blender agent integrations.
"""
from __future__ import annotations

import json
import re
from dataclasses import dataclass
from pathlib import Path

from harness.schema import SchemaError, validate

HERE = Path(__file__).resolve().parent
SEMWRIGHT_CATALOG = HERE / "semwright-tools.json"
PREFIX = "driver.blender."
# Kept in step with `SharedDataHint` in crates/types/src/shared_data.rs.
SHARED_HINTS = {
    "copy": "To change only one user, give it its own copy with driver.blender.semantic.relation.single_user, or copy it with driver.blender.semantic.datablock.copy and assign the copy. Pass allow_shared: true to change all of them.",
    "object_data": "To change one Object only, give it its own copy with driver.blender.semantic.relation.single_user on the Object and property 'data', or pass allow_shared: true to change all of them.",
    "slot_link": "To give one Object its own material, call driver.blender.semantic.relation.single_user on this slot and property 'material', or set the slot's link to 'OBJECT' first. Pass allow_shared: true to change all of them.",
}
# Kept in step with `FileRefusal` in crates/types/src/file_refusal.rs.
FILE_REFUSALS = {
    "changed_on_disk": "Nothing was saved: the file changed on disk after this session last read it, so saving would erase someone else's work. Tell the user. Save under a new name with file.save_new, or open the file again and repeat the changes on it. Use file.save with replace: true only if the user agrees to lose what is on disk",
    "not_opened": "Nothing was saved: a file with this name already exists and it is not the one open in this session. Choose a new name, or open that file first. Use file.save with replace: true only if the user agrees to lose what is on disk",
    "exists": "Nothing was changed: there is already a file with this name, and this command does not replace files it did not make. Choose a new name",
    "not_written": "Nothing was saved: Blender could not write the file, so whatever was there before is as it was. The disk may be full, or the folder may not take new files. The open document keeps its changes. Tell the user, or save to another folder with file.save_new",
    "not_readable": "Nothing was opened: Blender could not read the file. It may be damaged, or not a .blend at all. The document that was open is still open. Tell the user",
    "disk_almost_full": "Nothing was written: the disk has less than 2 GB left, and that space is kept so that open work can still be saved. Tell the user. Saving over the file that is open still works",
}
MAX_RESULT = 24_000


@dataclass(frozen=True)
class Tool:
    name: str
    description: str
    input_schema: dict
    command: str


@dataclass
class ToolOutcome:
    text: str
    status: str  # ok | error | refused_shared


def tool_name(command: str) -> str:
    """Model APIs only accept [A-Za-z0-9_-] in tool names."""
    return re.sub(r"[^A-Za-z0-9_]", "_", command[len(PREFIX):] if command.startswith(PREFIX) else command)


def semwright_tools() -> list[Tool]:
    catalog = json.loads(SEMWRIGHT_CATALOG.read_text())
    return [Tool(tool_name(entry["command"]), entry["description"], entry["input_schema"], entry["command"]) for entry in catalog["tools"]]


def plain_tools() -> list[Tool]:
    return [
        Tool("get_scene_info", "List the objects in the open Blender scene with their type, data, location and materials.",
             {"type": "object", "properties": {}, "additionalProperties": False}, "plain.scene_info"),
        Tool("execute_blender_code", "Execute Python code in the open Blender session (bpy is available). Returns printed output, or the traceback on error.",
             {"type": "object", "properties": {"code": {"type": "string", "minLength": 1, "maxLength": 20000}}, "required": ["code"], "additionalProperties": False},
             "plain.execute"),
    ]


def tools_for(arm: str) -> list[Tool]:
    return {"semwright": semwright_tools, "semwright-broker": semwright_tools, "plain": plain_tools}[arm]()


# The driver's fixed texts (crates/driver-blender/src/main.rs); a test keeps them equal.
REJECTED_MESSAGE = "Blender rejected the typed operation"
STALE_MESSAGE = "A reference or plan in this call is out of date because the Blender file changed after it was read. Look it up again and use the new one"


def shared_message(detail: dict) -> str:
    names = ", ".join(detail["objects"])
    if detail["count"] > len(detail["objects"]):
        names += ", ..."
    qualifier = "" if detail["complete"] else " or more"
    return f"{detail['rna_type']} '{detail['name']}' is shared by {detail['count']}{qualifier} objects ({names}). {SHARED_HINTS[detail['hint']]}"


def _clip(value) -> str:
    text = json.dumps(value, ensure_ascii=False, sort_keys=True)
    return text if len(text) <= MAX_RESULT else text[:MAX_RESULT] + "...(truncated)"


def invoke(arm_process, tool: Tool, args: dict) -> ToolOutcome:
    try:
        validate(tool.input_schema, args)
    except SchemaError as error:
        return ToolOutcome(_clip({"error": {"code": "InvalidArgument", "message": f"Input does not match the tool schema: {error}"}}), "error")
    reply = arm_process.call(tool.command, args)
    if reply.get("ok"):
        data = reply["data"]
        if tool.command == "plain.execute" and not data.get("ok"):
            return ToolOutcome(_clip(data), "error")
        return ToolOutcome(_clip(data), "ok")
    failure = reply.get("error") or {}
    if reply.get("via_broker"):
        # The broker's error is what an MCP client sees: its code and message, verbatim. A
        # shared-data refusal carries the driver's sentence and the affected objects as candidates.
        error = {"code": failure.get("code", "BackendFailed"), "message": failure.get("message", "")}
        if failure.get("candidates"):
            error["candidates"] = failure["candidates"]
        shared = error["code"] == "Conflict" and " is shared by " in error["message"]
        return ToolOutcome(_clip({"error": error}), "refused_shared" if shared else "error")
    if tool.command.startswith(PREFIX):
        if isinstance(failure.get("shared"), dict):
            message = shared_message(failure["shared"])
            return ToolOutcome(_clip({"error": {"code": "Conflict", "message": message, "candidates": failure["shared"]["objects"]}}), "refused_shared")
        if failure.get("file") in FILE_REFUSALS:
            return ToolOutcome(_clip({"error": {"code": "Conflict", "message": FILE_REFUSALS[failure["file"]]}}), "error")
        return ToolOutcome(_clip({"error": {"code": failure.get("code", "BackendFailed"), "message": STALE_MESSAGE if failure.get("code") == "StaleReference" else REJECTED_MESSAGE}}), "error")
    return ToolOutcome(_clip({"error": failure}), "error")


def save(arm: str, arm_process, path: str) -> dict:
    """Save the open file after the conversation; the harness does this, never the model."""
    command = "driver.blender.file.save" if arm.startswith("semwright") else "plain.save"
    reply = arm_process.call(command, {"path": path})
    if not reply.get("ok"):
        raise RuntimeError(f"saving the result failed: {reply.get('error')}")
    return reply["data"]
