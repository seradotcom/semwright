"""Tools of the plain-agent arm, served from inside Blender.

This is the common way agents drive Blender today: a scene summary plus one tool that runs arbitrary
Python in the open session. It deliberately has no guard of any kind; the arm measures what a model
does with full access. The frame format is the one the Semwright bridge uses, so the harness talks
to both arms the same way.
"""
import contextlib
import io
import json
import os
import socket
import struct
import traceback

import bpy

MAX_FRAME = 1_048_576
MAX_OUTPUT = 16_000


def _exact(stream, size):
    pieces = []
    while size:
        block = stream.recv(size)
        if not block:
            raise EOFError("truncated frame")
        pieces.append(block)
        size -= len(block)
    return b"".join(pieces)


def _read(stream):
    (length,) = struct.unpack(">I", _exact(stream, 4))
    if not 0 < length <= MAX_FRAME:
        raise ValueError("invalid frame size")
    return json.loads(_exact(stream, length))


def _write(stream, value):
    body = json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode()
    stream.sendall(struct.pack(">I", len(body)) + body)


def scene_info():
    objects = []
    for obj in sorted(bpy.data.objects, key=lambda item: item.name):
        objects.append({
            "name": obj.name,
            "type": obj.type,
            "data": obj.data.name if obj.data is not None else None,
            "location": [round(value, 4) for value in obj.location],
            "materials": [slot.material.name if slot.material else None for slot in obj.material_slots],
        })
    return {
        "scene": bpy.context.scene.name,
        "objects": objects,
        "materials": sorted(material.name for material in bpy.data.materials),
    }


def execute(code):
    namespace = {"bpy": bpy, "__name__": "__eval__"}
    output = io.StringIO()
    try:
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            exec(compile(code, "<agent>", "exec"), namespace)
    except Exception:
        text = output.getvalue() + traceback.format_exc(limit=4)
        return {"ok": False, "output": text[-MAX_OUTPUT:]}
    return {"ok": True, "output": output.getvalue()[-MAX_OUTPUT:]}


def handle(request, workspace):
    command, args = request["command"], request["args"]
    if command == "plain.scene_info":
        return scene_info()
    if command == "plain.execute":
        return execute(args["code"])
    if command == "plain.save":
        target = os.path.join(workspace, args["path"])
        result = bpy.ops.wm.save_as_mainfile(filepath=target, check_existing=False, copy=True)
        if "FINISHED" not in result:
            raise RuntimeError("save did not finish")
        return {"changed": True, "path": args["path"]}
    raise ValueError(f"unknown command {command}")


def serve(socket_path, workspace):
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(socket_path)
    os.chmod(socket_path, 0o600)
    listener.listen(4)
    while True:
        connection, _ = listener.accept()
        with connection:
            try:
                _write(connection, {"ok": True, "data": handle(_read(connection), workspace)})
            except Exception as error:  # the harness records the failure; the server keeps running
                _write(connection, {"ok": False, "error": {"code": "BackendFailed", "message": str(error)[:2048]}})
