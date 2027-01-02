"""Actual Python add-on transport/dispatcher tests; not a live Blender certification."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import random
import socket
import stat
import struct
import sys
import tempfile
import threading
import time
import types
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
POSIX = os.name != "nt"
PEER_CREDENTIALS = hasattr(socket, "AF_UNIX") and hasattr(socket, "SO_PEERCRED")


def real_temp(test):
    """Temporary directory in canonical form (Windows runners expose 8.3 short names)."""
    temp = tempfile.TemporaryDirectory()
    test.addCleanup(temp.cleanup)
    return Path(os.path.realpath(temp.name))
sys.path.insert(0, str(ROOT / "adapters/blender"))
from semwright_blender.host import (Server, Job, MAX_FRAME, read_frame, write_frame, private_directory,
                                    client_proof, endpoint_directory, endpoint_directory_warning, server_proof)
import semwright_blender.host as bridge_host
from semwright_blender.validation import CommandError, validate
from semwright_blender.commands import Commands, FileRefusal, Workspace, SCHEMAS

class FramingTests(unittest.TestCase):
    def frame(self, raw):
        a, b = socket.socketpair()
        self.addCleanup(a.close)
        self.addCleanup(b.close)
        a.sendall(struct.pack(">I", len(raw)) + raw)
        a.shutdown(socket.SHUT_WR)
        return read_frame(b)

    def test_utf8_roundtrip(self):
        a, b = socket.socketpair()
        with a, b:
            value = {"text": "México 🦀", "ok": True, "list": [1, None]}
            write_frame(a, value)
            self.assertEqual(read_frame(b), value)

    def test_short_header(self):
        a, b = socket.socketpair()
        with a, b:
            a.sendall(b"\x00\x00")
            a.shutdown(socket.SHUT_WR)
            with self.assertRaises(EOFError):
                read_frame(b)

    def test_short_payload(self):
        a, b = socket.socketpair()
        with a, b:
            a.sendall(struct.pack(">I", 10) + b"{}")
            a.shutdown(socket.SHUT_WR)
            with self.assertRaises(EOFError):
                read_frame(b)

    def test_budget_checked_before_read(self):
        for length in (0, MAX_FRAME + 1, 2**32 - 1):
            with self.subTest(length=length):
                a, b = socket.socketpair()
                with a, b:
                    a.sendall(struct.pack(">I", length))
                    with self.assertRaises(ValueError):
                        read_frame(b)

    def test_duplicate_key_rejected(self):
        with self.assertRaises(ValueError):
            self.frame(b'{"x":1,"x":2}')

    def test_nonfinite_input_rejected(self):
        for raw in (b'{"x":NaN}', b'{"x":Infinity}', b'{"x":-Infinity}'):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                self.frame(raw)

    def test_nonfinite_output_rejected(self):
        a, b = socket.socketpair()
        with a, b, self.assertRaises(ValueError):
            write_frame(a, {"x": float("nan")})

    def test_seeded_roundtrips(self):
        randomizer = random.Random(20260921)
        for _ in range(250):
            value = {"n": randomizer.randrange(-(2**53), 2**53), "text": "abé🦀" * randomizer.randrange(60)}
            self.assertEqual(self.frame(json.dumps(value).encode()), value)


class ValidationTests(unittest.TestCase):
    def test_boolean_is_not_integer(self):
        with self.assertRaises(CommandError):
            validate(True, {"type": "integer"})

    def test_boolean_is_not_number(self):
        with self.assertRaises(CommandError):
            validate(False, {"type": "number"})

    def test_infinity_rejected(self):
        for value in (float("nan"), float("inf"), -float("inf")):
            with self.subTest(value=value), self.assertRaises(CommandError):
                validate(value, {"type": "number"})

    def test_unknown_field_rejected(self):
        with self.assertRaises(CommandError):
            validate({"python": "forbidden"}, SCHEMAS["blender.status"])

    def test_unlisted_primitive_rejected(self):
        with self.assertRaises(CommandError):
            validate({"name": "x", "primitive": "eval"}, SCHEMAS["blender.object.create"])

    def test_length_rejected(self):
        with self.assertRaises(CommandError):
            validate("abcd", {"type": "string", "maxLength": 3})

    def test_nul_rejected(self):
        with self.assertRaises(CommandError):
            validate("x\x00y", {"type": "string"})

    def test_open_object_schema_rejected(self):
        with self.assertRaises(CommandError):
            validate({}, {"type": "object"})

    def test_nesting_budget(self):
        with self.assertRaises(CommandError):
            validate(1, {"type": "integer"}, 17)

    def test_bounds(self):
        schema = {"type": "number", "minimum": 0, "maximum": 1}
        for value in (0, 0.1, 1):
            validate(value, schema)
        for value in (-0.1, 1.1):
            with self.assertRaises(CommandError):
                validate(value, schema)

    def test_array_bounds(self):
        schema = {"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2}
        validate([1, 2], schema)
        for value in ([], [1], [1, 2, 3], [1, "x"]):
            with self.assertRaises(CommandError):
                validate(value, schema)

    def test_every_host_schema_is_same_as_registry(self):
        registry = json.loads((ROOT / "schemas/commands.json").read_text())
        expected = {c["name"]: c["input_schema"] for c in registry if c["name"].startswith("blender.")}
        self.assertEqual(SCHEMAS, expected)


class WorkspaceTests(unittest.TestCase):
    def setUp(self):
        self.root = real_temp(self)
        self.workspace = Workspace(self.root)

    def test_clean_new_path(self):
        self.assertEqual(self.workspace.path("scene.blend", ".blend"), str(self.root / "scene.blend"))

    def test_clean_existing_path(self):
        (self.root / "scene.blend").write_bytes(b"fixture")
        self.assertEqual(self.workspace.path("scene.blend", ".blend", True), str(self.root / "scene.blend"))

    def test_missing_existing_path(self):
        with self.assertRaises(CommandError) as caught:
            self.workspace.path("scene.blend", ".blend", True)
        self.assertEqual(caught.exception.code, "NotFound")

    def test_traversal_rejected(self):
        for path in ("../x.blend", "/x.blend", "a/../x.blend", "./x.blend", "a//x.blend", "\x00.blend", "",
                     "a\\x.blend", "..\\x.blend", "C:/x.blend", "C:x.blend", "x.blend:stream"):
            with self.subTest(path=path), self.assertRaises(CommandError):
                self.workspace.path(path, ".blend")

    def test_suffix_rejected(self):
        with self.assertRaises(CommandError):
            self.workspace.path("x.py", ".blend")

    @unittest.skipUnless(POSIX, "symlink creation needs a privilege on Windows")
    def test_leaf_symlink_rejected(self):
        (self.root / "link.blend").symlink_to("missing")
        with self.assertRaises(CommandError):
            self.workspace.path("link.blend", ".blend")

    @unittest.skipUnless(POSIX, "symlink creation needs a privilege on Windows")
    def test_parent_symlink_rejected(self):
        (self.root / "real").mkdir()
        (self.root / "link").symlink_to("real", target_is_directory=True)
        with self.assertRaises(CommandError):
            self.workspace.path("link/x.blend", ".blend")

    def test_hardlink_rejected(self):
        (self.root / "a.blend").write_bytes(b"fixture")
        os.link(self.root / "a.blend", self.root / "b.blend")
        with self.assertRaises(CommandError):
            self.workspace.path("b.blend", ".blend")

    @unittest.skipUnless(hasattr(os, "mkfifo"), "FIFOs are POSIX-only")
    def test_fifo_rejected(self):
        os.mkfifo(self.root / "pipe.blend")
        with self.assertRaises(CommandError):
            self.workspace.path("pipe.blend", ".blend")

    def test_relative_root_rejected(self):
        with self.assertRaises(ValueError):
            Workspace("relative")

    def test_filesystem_root_rejected(self):
        with self.assertRaises(ValueError):
            Workspace("/")

    @unittest.skipUnless(hasattr(os, "symlink") and POSIX, "symlinks need privileges on Windows")
    def test_root_through_a_link_is_canonicalized(self):
        link = real_temp(self) / "linked-root"
        os.symlink(self.root, link)
        workspace = Workspace(str(link))
        self.assertEqual(workspace.root, self.root.resolve())
        self.assertEqual(workspace.path("scene.blend", ".blend"), str(self.root.resolve() / "scene.blend"))

    def test_missing_root_rejected(self):
        with self.assertRaises(ValueError):
            Workspace(str(self.root / "missing"))

    @unittest.skipUnless(POSIX, "POSIX modes; Windows directories inherit the profile ACL")
    def test_private_directory_rejects_modes(self):
        target = self.root / "private"
        target.mkdir(mode=0o755)
        with self.assertRaises(PermissionError):
            private_directory(target)


@unittest.skipUnless(PEER_CREDENTIALS, "peer-credentialed Unix sockets are Linux-only")
class HostTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name) / "bridge.sock"
        self.calls = []
        self.server = Server(self.path, self.dispatch)
        self.server.start()
        self.addCleanup(self.server.stop)

    def dispatch(self, command, args):
        self.calls.append((threading.get_ident(), command, args))
        if command == "raise":
            raise RuntimeError("SECRET must not escape via traceback")
        if command == "denied":
            raise CommandError("PolicyDenied", "SECRET details")
        if command == "changed":
            raise FileRefusal("changed_on_disk")
        return {"echo": args}

    def client(self, command="echo", args=None, identifier="a" * 32):
        connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        connection.settimeout(2)
        connection.connect(str(self.path))
        write_frame(connection, {"type": "hello", "protocol": 1})
        self.assertEqual(read_frame(connection)["type"], "ready")
        write_frame(connection, {"type": "execute", "id": identifier, "command": command, "args": args or {}})
        return connection

    def wait_queue(self):
        deadline = time.monotonic() + 2
        while self.server.jobs.empty() and time.monotonic() < deadline:
            time.sleep(0.005)
        self.assertFalse(self.server.jobs.empty())

    def test_socket_mode(self):
        self.assertEqual(stat.S_IMODE(self.path.stat().st_mode), 0o600)

    def test_main_thread_dispatch_only(self):
        with self.client(args={"text": "hello"}) as client:
            self.wait_queue()
            self.assertEqual(self.calls, [])
            self.server.drain()
            self.assertTrue(read_frame(client)["ok"])
        self.assertEqual(self.calls[0][0], threading.get_ident())

    def test_closed_connection_cancels_queued_work(self):
        client = self.client()
        self.wait_queue()
        job = self.server.jobs.queue[0]
        client.close()
        self.assertTrue(job.cancelled.wait(2))
        self.server.drain()
        self.assertEqual(self.calls, [])

    def test_expired_queued_job_does_not_dispatch(self):
        self.server.jobs.put(Job({"id": "a" * 32, "command": "echo", "args": {}}, time.monotonic() - 1))
        self.server.drain()
        self.assertEqual(self.calls, [])

    def test_exception_payload_redacted(self):
        with self.client("raise") as client:
            self.wait_queue()
            self.server.drain()
            result = read_frame(client)
        self.assertEqual(result["error"], {"code": "BackendFailed"})
        self.assertNotIn("SECRET", json.dumps(result))

    def test_a_refused_save_sends_only_its_fixed_reason(self):
        with self.client("changed") as client:
            self.wait_queue()
            self.server.drain()
            result = read_frame(client)
        self.assertEqual(result["error"], {"code": "Conflict", "file": "changed_on_disk"})

    def test_declared_error_payload_redacted(self):
        with self.client("denied") as client:
            self.wait_queue()
            self.server.drain()
            result = read_frame(client)
        self.assertEqual(result["error"], {"code": "PolicyDenied"})
        self.assertNotIn("SECRET", json.dumps(result))

    def test_invalid_request_id_does_not_queue(self):
        with self.client(identifier="wrong") as client:
            self.assertEqual(client.recv(1), b"")
        self.assertTrue(self.server.jobs.empty())

    def test_wrong_handshake_closes(self):
        client = socket.socket(socket.AF_UNIX)
        self.addCleanup(client.close)
        client.settimeout(2)
        client.connect(str(self.path))
        write_frame(client, {"type": "hello", "protocol": 2})
        self.assertEqual(client.recv(1), b"")

    def test_existing_socket_not_replaced(self):
        other = Server(self.path, self.dispatch)
        with self.assertRaises(FileExistsError):
            other.start()

    def test_drain_budget(self):
        for _ in range(8):
            self.server.jobs.put(Job({"id": "a" * 32, "command": "echo", "args": {}}, time.monotonic() + 30))
        self.server.drain(max_jobs=3)
        self.assertEqual(len(self.calls), 3)
        self.assertEqual(self.server.jobs.qsize(), 5)


class EndpointDirectoryTests(unittest.TestCase):
    def test_matches_the_broker_per_os(self):
        cases = [
            ({"SEMWRIGHT_BLENDER_ENDPOINT_DIR": "/x/override", "HOME": "/home/user"}, "linux", Path("/x/override")),
            ({"HOME": "/home/user"}, "linux", Path("/home/user/.local/state/semwright/blender")),
            ({"HOME": "/home/user", "XDG_STATE_HOME": "/state"}, "linux", Path("/state/semwright/blender")),
            ({"HOME": "/Users/user"}, "darwin", Path("/Users/user/Library/Application Support/Semwright/blender")),
        ]
        for environ, platform, expected in cases:
            with self.subTest(platform=platform, environ=environ):
                if POSIX:
                    self.assertEqual(endpoint_directory(environ, platform), expected)

    def test_relative_override_is_refused(self):
        with self.assertRaises(ValueError):
            endpoint_directory({"SEMWRIGHT_BLENDER_ENDPOINT_DIR": "relative"}, "linux")

    def test_windows_warns_outside_the_profile(self):
        environ = {"LOCALAPPDATA": r"C:\Users\user\AppData\Local", "USERPROFILE": r"C:\Users\user"}
        self.assertIsNone(endpoint_directory_warning(r"C:\Users\user\AppData\Local\Semwright\blender", environ, "win32"))
        self.assertIsNone(endpoint_directory_warning(r"c:\USERS\user\custom\endpoint", environ, "win32"))
        for outside in (r"C:\Shared\endpoint", r"C:\Users\user", r"C:\Users\user\..\other\endpoint", r"C:\Users\tester\x"):
            with self.subTest(outside=outside):
                self.assertIn("Semwright endpoint directory", endpoint_directory_warning(outside, environ, "win32"))
        self.assertIsNone(endpoint_directory_warning("/tmp/anything", {}, "linux"))

    def test_windows_uses_local_app_data(self):
        if not POSIX:
            local = os.environ["LOCALAPPDATA"]
            self.assertEqual(endpoint_directory({"LOCALAPPDATA": local}, "win32"),
                             Path(local) / "Semwright" / "blender")
        with self.assertRaises(ValueError):
            endpoint_directory({}, "win32")


class LoopbackTests(unittest.TestCase):
    """Protocol 2: authenticated loopback TCP, the transport on every OS."""

    def setUp(self):
        self.directory = real_temp(self) / "endpoint"
        self.endpoint = self.directory / "bridge.json"
        self.calls = []
        self.server = Server(None, self.dispatch, self.endpoint)
        self.server.start()
        self.addCleanup(self.server.stop)
        self.document = json.loads(self.endpoint.read_text())
        self.token = bytes.fromhex(self.document["token"])

    def dispatch(self, command, args):
        self.calls.append((threading.get_ident(), command, args))
        return {"echo": args}

    def connect(self):
        connection = socket.create_connection(("127.0.0.1", self.document["port"]), timeout=2)
        self.addCleanup(connection.close)
        return connection

    def authenticate(self, connection, token=None, client_nonce="11" * 16):
        token = self.token if token is None else token
        write_frame(connection, {"type": "hello", "protocol": 2, "client_nonce": client_nonce})
        challenge = read_frame(connection)
        self.assertEqual(set(challenge), {"type", "protocol", "server_nonce", "server_proof"})
        self.assertEqual(challenge["server_proof"], server_proof(self.token, client_nonce, challenge["server_nonce"]))
        write_frame(connection, {"type": "auth", "client_proof": client_proof(token, challenge["server_nonce"], client_nonce)})
        return challenge

    def test_shared_hmac_vector_matches_the_broker(self):
        token = bytes(32)
        self.assertEqual(server_proof(token, "11" * 16, "22" * 16),
                         "c41752d2d8d0dda60ef2f71629cde3cb875c2859e5b4bcdebeaf229fa561247e")
        self.assertEqual(client_proof(token, "22" * 16, "11" * 16),
                         "3ad19b57964b8e1d4cbdeb29a2c3526fa62111a19fcd1dfd4d6a8ef4d7522b89")

    def test_endpoint_document_is_exact_and_private(self):
        self.assertEqual(set(self.document), {"version", "transport", "host", "port", "pid", "token"})
        self.assertEqual((self.document["version"], self.document["transport"], self.document["host"]), (2, "tcp", "127.0.0.1"))
        self.assertEqual(self.document["pid"], os.getpid())
        self.assertRegex(self.document["token"], "^[0-9a-f]{64}$")
        if POSIX:
            self.assertEqual(stat.S_IMODE(self.endpoint.stat().st_mode), 0o600)
            self.assertEqual(stat.S_IMODE(self.directory.stat().st_mode), 0o700)

    def test_authenticated_execute_runs_on_the_main_thread(self):
        connection = self.connect()
        self.authenticate(connection)
        self.assertEqual(read_frame(connection), {"type": "ready", "protocol": 2, "name": "blender"})
        write_frame(connection, {"type": "execute", "id": "b" * 32, "command": "echo", "args": {"x": 1}})
        deadline = time.monotonic() + 2
        while self.server.jobs.empty() and time.monotonic() < deadline:
            time.sleep(0.005)
        self.server.drain()
        self.assertEqual(read_frame(connection), {"id": "b" * 32, "ok": True, "data": {"echo": {"x": 1}}})
        self.assertEqual(self.calls[0][0], threading.get_ident())

    def test_wrong_token_is_refused_before_any_command(self):
        connection = self.connect()
        self.authenticate(connection, token=bytes(32))
        self.assertEqual(connection.recv(1), b"")
        self.assertTrue(self.server.jobs.empty())

    def test_protocol_one_hello_is_refused_on_loopback(self):
        connection = self.connect()
        write_frame(connection, {"type": "hello", "protocol": 1})
        self.assertEqual(connection.recv(1), b"")

    def test_malformed_nonce_is_refused(self):
        for nonce in ("AA" * 16, "1" * 31, 7):
            with self.subTest(nonce=nonce):
                connection = self.connect()
                write_frame(connection, {"type": "hello", "protocol": 2, "client_nonce": nonce})
                self.assertEqual(connection.recv(1), b"")

    def short_handshake(self, seconds=0.3):
        original = bridge_host.HANDSHAKE_SECONDS
        bridge_host.HANDSHAKE_SECONDS = seconds
        self.addCleanup(setattr, bridge_host, "HANDSHAKE_SECONDS", original)

    def test_silent_peers_are_dropped_and_do_not_hold_execution_slots(self):
        self.short_handshake()
        silent = [self.connect() for _ in range(bridge_host.PRE_AUTH_SLOTS)]
        started = time.monotonic()
        for connection in silent:
            self.assertEqual(connection.recv(1), b"")
        self.assertLess(time.monotonic() - started, 2)
        connection = self.connect()
        self.authenticate(connection)
        self.assertEqual(read_frame(connection), {"type": "ready", "protocol": 2, "name": "blender"})

    def test_trickling_peer_is_cut_off_by_the_overall_deadline(self):
        self.short_handshake()
        connection = self.connect()
        frame = json.dumps({"type": "hello", "protocol": 2, "client_nonce": "11" * 16}).encode()
        data = struct.pack(">I", len(frame)) + frame
        started = time.monotonic()
        closed = False
        for byte in data:
            try:
                connection.sendall(bytes([byte]))
            except OSError:
                closed = True
                break
            time.sleep(0.05)
            if time.monotonic() - started > 1:
                break
        if not closed:
            connection.settimeout(2)
            try:
                closed = connection.recv(1) == b""
            except OSError:
                closed = True
        self.assertTrue(closed)
        self.assertLess(time.monotonic() - started, 3)

    def test_stop_removes_only_its_own_endpoint(self):
        self.server.stop()
        self.assertFalse(self.endpoint.exists())
        other = Server(None, self.dispatch, self.endpoint)
        other.start()
        self.addCleanup(other.stop)
        replacement = json.loads(self.endpoint.read_text())
        self.assertNotEqual(replacement["token"], self.document["token"])
        self.server.stop()
        self.assertTrue(self.endpoint.exists())


class Items:
    def __init__(self, factory):
        self.values = {}
        self.factory = factory
    def get(self, name):
        return self.values.get(name)
    def new(self, name, *args):
        value = self.factory(name)
        self.values[name] = value
        return value
    def remove(self, value, **kwargs):
        del self.values[value.name]
    def __iter__(self):
        return iter(self.values.values())
    def __len__(self):
        return len(self.values)
    def link(self, value):
        self.values[value.name] = value


def object_data(users=1, library=None):
    return types.SimpleNamespace(materials=[], users=users, use_fake_user=False, library=library)


class Slot:
    """A material slot: the material lives in the Object data, or in the Object itself."""
    def __init__(self, obj, index):
        self.obj, self.index, self.link, self.held = obj, index, "DATA", None

    @property
    def material(self):
        return self.held if self.link == "OBJECT" else self.obj.data.materials[self.index]

    @material.setter
    def material(self, value):
        if self.link == "OBJECT":
            self.held = value
        elif self.obj.data.library is not None:
            raise AttributeError("Attribute is read-only")
        else:
            self.obj.data.materials[self.index] = value


class MockObject(types.SimpleNamespace):
    @property
    def material_slots(self):
        while len(self.slots) < len(self.data.materials):
            self.slots.append(Slot(self, len(self.slots)))
        return self.slots


def object_factory(name):
    return MockObject(name=name, type="EMPTY", location=[0, 0, 0], rotation_euler=[0, 0, 0], scale=[1, 1, 1], users_collection=[], slots=[], data=object_data(), library=None, select_set=lambda value: None)


def rna(**properties):
    return types.SimpleNamespace(properties=properties)


def rna_property(deprecated=False, enum=()):
    return types.SimpleNamespace(is_deprecated=deprecated, enum_items=[types.SimpleNamespace(identifier=item) for item in enum])


def mock_bpy(version=(4, 5, 0)):
    blender5 = version >= (5, 0, 0)
    objects = Items(object_factory)
    collections = Items(lambda name: types.SimpleNamespace(name=name, objects=Items(object_factory)))
    def material(name):
        return types.SimpleNamespace(name=name, diffuse_color=[1, 1, 1, 1], roughness=0.5, metallic=0, use_nodes=blender5, node_tree=types.SimpleNamespace(nodes={}), bl_rna=rna(use_nodes=rna_property(deprecated=blender5)))
    materials = Items(material)
    eevee = "BLENDER_EEVEE" if blender5 else "BLENDER_EEVEE_NEXT"
    render = types.SimpleNamespace(engine="CYCLES", resolution_x=64, resolution_y=64, resolution_percentage=100, filepath="", image_settings=types.SimpleNamespace(file_format="PNG"), bl_rna=rna(engine=rna_property(enum=("CYCLES", eevee, "BLENDER_WORKBENCH"))))
    scene = types.SimpleNamespace(name="Fixture", frame_current=1, objects=objects, camera=None, render=render, cycles=types.SimpleNamespace(samples=8), collection=types.SimpleNamespace(objects=objects, children=collections))
    bpy = types.SimpleNamespace(data=types.SimpleNamespace(objects=objects, collections=collections, materials=materials), context=types.SimpleNamespace(scene=scene, selected_objects=[], active_object=None, view_layer=types.SimpleNamespace(objects=types.SimpleNamespace(active=None))), app=types.SimpleNamespace(version=version), ops=types.SimpleNamespace())
    return bpy


def file_hooks():
    return types.SimpleNamespace(load_pre=[], load_post=[], load_post_fail=[], save_post=[],
                                 persistent=lambda function: function)


class DispatcherTests(unittest.TestCase):
    def setUp(self):
        self.root = real_temp(self)
        self.temp = types.SimpleNamespace(name=str(self.root))
        self.bpy = mock_bpy()
        self.commands = Commands(self.bpy, self.temp.name)

    def test_status(self):
        value = self.commands("blender.status", {})
        self.assertFalse(value["arbitrary_python"])
        self.assertEqual(value["protocol"], 1)

    def cycles_devices(self, gpu=True):
        cpu = types.SimpleNamespace(name="CPU", type="CPU", id="cpu", use=True)
        card = types.SimpleNamespace(name="GTX 1650", type="CUDA", id="gpu", use=False)
        preferences = types.SimpleNamespace(compute_device_type="NONE", devices=[cpu, card] if gpu else [cpu], refresh_devices=lambda: None)
        self.bpy.context.preferences = types.SimpleNamespace(addons={"cycles": types.SimpleNamespace(preferences=preferences)})
        return cpu, card, preferences

    def test_gpu_selection_excludes_cpu_and_reports_exact_device(self):
        cpu, card, preferences = self.cycles_devices()
        result = self.commands("blender.render.settings", {"device": "GPU", "backend": "CUDA"})
        self.assertEqual(result["backend"], preferences.compute_device_type)
        self.assertEqual(result["devices"], [{"name": "GTX 1650", "type": "CUDA", "id": "gpu"}])
        self.assertFalse(cpu.use)
        self.assertTrue(card.use)
        self.assertEqual(self.bpy.context.scene.cycles.device, "GPU")
        self.assertIsNone(result["fallback"])

    def test_backend_only_request_means_explicit_gpu(self):
        cpu, card, _ = self.cycles_devices()
        result = self.commands("blender.render.settings", {"backend": "CUDA"})
        self.assertEqual(result["device"], "GPU")
        self.assertTrue(card.use)
        self.assertFalse(cpu.use)

    def test_both_enables_cpu_and_gpu(self):
        cpu, card, _ = self.cycles_devices()
        result = self.commands("blender.render.settings", {"device": "BOTH"})
        self.assertEqual(result["device"], "BOTH")
        self.assertTrue(cpu.use and card.use)
        self.assertEqual([item["type"] for item in result["devices"]], ["CPU", "CUDA"])

    def test_auto_fallback_is_reported_and_backend_restored(self):
        _, _, preferences = self.cycles_devices(gpu=False)
        result = self.commands("blender.render.settings", {"device": "AUTO"})
        self.assertEqual(result["device"], "CPU")
        self.assertEqual(result["devices"], [])
        self.assertIn("no compatible GPU", result["fallback"])
        self.assertEqual(preferences.compute_device_type, "NONE")

    def test_explicit_gpu_does_not_silently_fall_back(self):
        _, _, preferences = self.cycles_devices(gpu=False)
        self.bpy.context.scene.cycles.device = "CPU"
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.render.settings", {"device": "GPU", "backend": "CUDA"})
        self.assertEqual(caught.exception.code, "Unsupported")
        self.assertEqual(preferences.compute_device_type, "NONE")
        self.assertEqual(self.bpy.context.scene.cycles.device, "CPU")

    def test_explicit_unavailable_backend_does_not_switch_to_cuda(self):
        _, _, preferences = self.cycles_devices()
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.render.settings", {"device": "GPU", "backend": "OPTIX"})
        self.assertEqual(caught.exception.code, "Unsupported")
        self.assertEqual(preferences.compute_device_type, "NONE")

    def test_auto_backend_uses_optix_only_when_cuda_is_absent(self):
        cpu, card, preferences = self.cycles_devices()
        card.type = "OPTIX"
        result = self.commands("blender.render.settings", {"device": "GPU", "backend": "AUTO"})
        self.assertEqual(result["backend"], "OPTIX")
        self.assertTrue(card.use)
        self.assertFalse(cpu.use)

    def test_cpu_requires_no_gpu_preferences(self):
        result = self.commands("blender.render.settings", {"device": "CPU"})
        self.assertEqual(result["device"], "CPU")
        self.assertIsNone(result["backend"])

    def test_omitting_device_and_backend_preserves_existing_selection(self):
        cpu, card, preferences = self.cycles_devices()
        self.bpy.context.scene.cycles.device = "CPU"
        result = self.commands("blender.render.settings", {"samples": 8, "width": 1920, "height": 828})
        self.assertEqual(result, {"changed": True, "engine": "CYCLES"})
        self.assertEqual(preferences.compute_device_type, "NONE")
        self.assertEqual(self.bpy.context.scene.cycles.device, "CPU")
        self.assertTrue(cpu.use)
        self.assertFalse(card.use)

    def test_gpu_rejects_eevee_before_changing_engine_or_size(self):
        with self.assertRaises(CommandError):
            self.commands("blender.render.settings", {"engine": "BLENDER_EEVEE_NEXT", "device": "GPU", "width": 1920})
        self.assertEqual(self.bpy.context.scene.render.engine, "CYCLES")
        self.assertEqual(self.bpy.context.scene.render.resolution_x, 64)

    def test_cpu_backend_is_rejected_before_changing_size(self):
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.render.settings", {"device": "CPU", "backend": "CUDA", "width": 1920})
        self.assertEqual(caught.exception.code, "InvalidArgument")
        self.assertEqual(self.bpy.context.scene.render.resolution_x, 64)

    def test_gpu_output_budget_rejects_more_than_64_devices(self):
        cpu, card, preferences = self.cycles_devices()
        preferences.devices = [cpu] + [types.SimpleNamespace(name="GPU", type="CUDA", id=str(i), use=False) for i in range(64)]
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.render.settings", {"device": "GPU"})
        self.assertEqual(caught.exception.code, "ResourceExhausted")
        self.assertEqual(preferences.compute_device_type, "NONE")
        self.assertTrue(cpu.use)

    def test_gpu_output_rejects_long_identity_before_enabling(self):
        cpu, card, preferences = self.cycles_devices()
        card.id = "a" * 257
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.render.settings", {"device": "GPU"})
        self.assertEqual(caught.exception.code, "ResourceExhausted")
        self.assertEqual(preferences.compute_device_type, "NONE")
        self.assertFalse(card.use)
        self.assertTrue(cpu.use)

    def test_gpu_inputs_remain_finite_and_preferences_are_not_exposed(self):
        for args in ({"device": "custom"}, {"backend": "HIP"}, {"device": "GPU", "python": "forbidden"}, {"device": True}):
            with self.subTest(args=args), self.assertRaises(CommandError) as caught:
                self.commands("blender.render.settings", args)
            self.assertEqual(caught.exception.code, "InvalidArgument")

    def test_inspect(self):
        self.assertEqual(self.commands("blender.scene.inspect", {})["name"], "Fixture")

    def test_create_and_list_empty(self):
        self.commands("blender.object.create", {"name": "a", "primitive": "empty"})
        self.assertEqual(self.commands("blender.object.list", {})["objects"][0]["name"], "a")

    def test_a_long_list_stops_before_the_limit_of_an_answer(self):
        for index in range(1200):
            self.bpy.data.objects.new(f"piece {index}")
        answer = self.commands("blender.object.list", {})
        self.assertTrue(answer["truncated"])
        self.assertGreater(len(answer["objects"]), 500)
        self.assertLess(len(json.dumps(answer)), 256 * 1024)

        def values(item):
            children = item.values() if isinstance(item, dict) else item if isinstance(item, list) else ()
            return 1 + sum(map(values, children))

        self.assertLessEqual(values(answer), 16384)

    def test_collision_has_no_implicit_suffix(self):
        self.commands("blender.object.create", {"name": "a", "primitive": "empty"})
        with self.assertRaises(CommandError):
            self.commands("blender.object.create", {"name": "a", "primitive": "empty"})
        self.assertEqual(len(self.bpy.data.objects), 1)

    def test_transform(self):
        self.bpy.data.objects.new("a")
        result = self.commands("blender.object.transform", {"name": "a", "location": [1, 2, 3], "scale": [2, 2, 2]})
        self.assertEqual(result["object"]["location"], [1, 2, 3])
        self.assertEqual(result["object"]["scale"], [2, 2, 2])

    def test_delete(self):
        self.bpy.data.objects.new("a")
        self.commands("blender.object.delete", {"name": "a"})
        self.assertEqual(len(self.bpy.data.objects), 0)

    def test_collection_link_idempotent(self):
        self.bpy.data.objects.new("a")
        self.commands("blender.collection.create", {"name": "group"})
        self.assertTrue(self.commands("blender.collection.link", {"object": "a", "collection": "group"})["changed"])
        self.assertFalse(self.commands("blender.collection.link", {"object": "a", "collection": "group"})["changed"])

    def test_material_creation_and_assignment(self):
        self.bpy.data.objects.new("a")
        self.commands("blender.material.create", {"name": "m", "color": [1, 0, 0, 1], "roughness": 0.4})
        self.commands("blender.material.assign", {"object": "a", "material": "m"})
        self.assertEqual(self.bpy.data.objects.get("a").data.materials[0].name, "m")

    def test_material_assignment_changes_one_object_only(self):
        self.commands("blender.material.create", {"name": "wood"})
        self.commands("blender.material.create", {"name": "red"})
        wood, red = (self.bpy.data.materials.get(name) for name in ("wood", "red"))
        for materials, library in (([wood], None), ([], None), ([wood], "library.blend")):
            with self.subTest(materials=len(materials), library=library):
                first, second = object_factory("first"), object_factory("second")
                first.data = second.data = object_data(users=2, library=library)
                first.data.materials.extend(materials)
                self.bpy.data.objects.values.update(first=first, second=second)
                self.commands("blender.material.assign", {"object": "first", "material": "red"})
                self.assertIs(first.material_slots[0].material, red)
                self.assertIs(second.material_slots[0].material, wood if materials else None)
                self.assertEqual(first.data.materials, materials or [None])

    def test_material_assignment_reaches_a_slot_the_object_holds(self):
        obj = self.bpy.data.objects.new("a")
        self.commands("blender.material.create", {"name": "wood"})
        self.commands("blender.material.create", {"name": "red"})
        obj.data.materials.append(self.bpy.data.materials.get("wood"))
        obj.material_slots[0].link = "OBJECT"
        self.commands("blender.material.assign", {"object": "a", "material": "red"})
        self.assertEqual(obj.material_slots[0].material.name, "red")
        self.assertEqual(obj.data.materials[0].name, "wood")

    def test_material_assignment_never_changes_linked_data(self):
        self.commands("blender.material.create", {"name": "red"})
        linked_object, linked_data = object_factory("object"), object_factory("data")
        linked_object.library = "library.blend"
        linked_data.data = object_data(library="library.blend")
        self.bpy.data.objects.values.update(object=linked_object, data=linked_data)
        for name in ("object", "data"):
            with self.subTest(name), self.assertRaises(CommandError) as caught:
                self.commands("blender.material.assign", {"object": name, "material": "red"})
            self.assertEqual(caught.exception.code, "PolicyDenied")
            self.assertEqual(self.bpy.data.objects.get(name).data.materials, [])

    def test_material_creation_enables_nodes_on_blender4(self):
        self.commands("blender.material.create", {"name": "m"})
        self.assertTrue(self.bpy.data.materials.get("m").use_nodes)

    def test_eevee_spelling_follows_the_running_blender(self):
        for version, registered in (((4, 5, 17), "BLENDER_EEVEE_NEXT"), ((5, 3, 1), "BLENDER_EEVEE")):
            for requested in ("BLENDER_EEVEE", "BLENDER_EEVEE_NEXT"):
                with self.subTest(version=version, requested=requested):
                    bpy = mock_bpy(version)
                    result = Commands(bpy, self.temp.name)("blender.render.settings", {"engine": requested})
                    self.assertEqual(result["engine"], registered)
                    self.assertEqual(bpy.context.scene.render.engine, registered)

    def test_blender5_material_never_writes_deprecated_use_nodes(self):
        bpy = mock_bpy((5, 3, 1))
        created = []

        class Material(types.SimpleNamespace):
            def __setattr__(self, name, value):
                if name == "use_nodes" and "use_nodes" in self.__dict__:
                    raise AssertionError("deprecated Material.use_nodes was written")
                super().__setattr__(name, value)

        def material(name):
            item = Material(name=name, diffuse_color=[1, 1, 1, 1], roughness=0.5, metallic=0, use_nodes=True, node_tree=types.SimpleNamespace(nodes={}), bl_rna=rna(use_nodes=rna_property(deprecated=True)))
            created.append(item)
            return item

        bpy.data.materials = Items(material)
        Commands(bpy, self.temp.name)("blender.material.create", {"name": "m"})
        self.assertEqual(len(created), 1)

    def test_unrestricted_python_command_absent(self):
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.python.exec", {"code": "forbidden"})
        self.assertEqual(caught.exception.code, "Unsupported")

    def test_bad_transform_fails_before_change(self):
        obj = self.bpy.data.objects.new("a")
        with self.assertRaises(CommandError):
            self.commands("blender.object.transform", {"name": "a", "location": [True, 1, 2]})
        self.assertEqual(obj.location, [0, 0, 0])

    def test_open_disables_embedded_scripts(self):
        (Path(self.temp.name) / "safe.blend").write_bytes(b"fixture")
        calls = []
        self.bpy.ops.wm = types.SimpleNamespace(open_mainfile=lambda **kwargs: calls.append(kwargs) or {"FINISHED"})
        self.commands("blender.file.open", {"path": "safe.blend"})
        self.assertIs(calls[0]["use_scripts"], False)
        self.assertIs(calls[0]["load_ui"], True)

    def test_open_leaves_the_windows_alone_when_the_person_chose_that_in_blender(self):
        (Path(self.temp.name) / "safe.blend").write_bytes(b"fixture")
        calls = []
        self.bpy.ops.wm = types.SimpleNamespace(open_mainfile=lambda **kwargs: calls.append(kwargs) or {"FINISHED"})
        self.bpy.context.preferences = types.SimpleNamespace(filepaths=types.SimpleNamespace(use_load_ui=False))
        self.commands("blender.file.open", {"path": "safe.blend"})
        self.assertIs(calls[0]["load_ui"], False)

    def test_save_is_copy_and_private(self):
        calls = []
        def save(**kwargs):
            calls.append(kwargs)
            Path(kwargs["filepath"]).write_bytes(b"fixture")
            return {"FINISHED"}
        self.bpy.ops.wm = types.SimpleNamespace(save_as_mainfile=save)
        self.commands("blender.file.save", {"path": "safe.blend"})
        self.assertIs(calls[0]["copy"], True)
        if POSIX:
            self.assertEqual(stat.S_IMODE((Path(self.temp.name) / "safe.blend").stat().st_mode), 0o600)

    def saver(self, calls):
        def save(**kwargs):
            calls.append(kwargs)
            Path(kwargs["filepath"]).write_bytes(b"BLENDER-fixture")
            return {"FINISHED"}
        self.bpy.ops.wm = types.SimpleNamespace(save_as_mainfile=save)

    def test_save_new_writes_a_copy_and_reports_its_hash(self):
        calls = []
        self.saver(calls)
        result = self.commands("blender.file.save_new", {"path": "task.blend"})
        target = self.root / "task.blend"
        self.assertEqual(target.read_bytes(), b"BLENDER-fixture")
        self.assertEqual(result["sha256"], hashlib.sha256(b"BLENDER-fixture").hexdigest())
        self.assertEqual(result["bytes"], len(b"BLENDER-fixture"))
        self.assertIs(calls[0]["copy"], True)
        self.assertNotEqual(Path(calls[0]["filepath"]), target)
        self.assertEqual(sorted(p.name for p in self.root.iterdir()), ["task.blend"])

    def test_save_new_never_replaces_a_file(self):
        (self.root / "task.blend").write_bytes(b"keep")
        calls = []
        self.saver(calls)
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.file.save_new", {"path": "task.blend"})
        self.assertEqual(caught.exception.code, "Conflict")
        self.assertEqual(caught.exception.file_refusal, "exists")
        self.assertEqual(calls, [])
        self.assertEqual((self.root / "task.blend").read_bytes(), b"keep")

    def test_save_new_loses_a_race_without_replacing(self):
        def save(**kwargs):
            Path(kwargs["filepath"]).write_bytes(b"new")
            (self.root / "task.blend").write_bytes(b"other writer")
            return {"FINISHED"}
        self.bpy.ops.wm = types.SimpleNamespace(save_as_mainfile=save)
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.file.save_new", {"path": "task.blend"})
        self.assertEqual(caught.exception.code, "Conflict")
        self.assertEqual((self.root / "task.blend").read_bytes(), b"other writer")
        self.assertEqual(sorted(p.name for p in self.root.iterdir()), ["task.blend"])

    def test_a_file_blender_cannot_read_or_write_says_so(self):
        scene = self.root / "scene.blend"
        scene.write_bytes(b"original")
        hooks = self.bpy.app.handlers = file_hooks()
        self.commands = Commands(self.bpy, self.temp.name)
        self.writer()
        self.commands("blender.file.open", {"path": "scene.blend"})

        def broken(filepath, **_):
            for hook in hooks.load_pre + hooks.load_post_fail:
                hook(filepath, None)
            raise RuntimeError("Error: Cannot open file /somewhere/private")
        self.bpy.ops.wm = types.SimpleNamespace(open_mainfile=broken, save_as_mainfile=broken)
        for command, path, reason in (("blender.file.open", "scene.blend", "not_readable"),
                                      ("blender.file.save", "scene.blend", "not_written"),
                                      ("blender.file.save_current", "scene.blend", "not_written"),
                                      ("blender.file.save_new", "copy.blend", "not_written")):
            with self.subTest(command=command), self.assertRaises(CommandError) as caught:
                self.commands(command, {"path": path})
            self.assertEqual(getattr(caught.exception, "file_refusal", None), reason)
            self.assertNotIn("private", str(caught.exception))
        self.assertEqual([(p.name, p.read_bytes()) for p in self.root.iterdir()], [("scene.blend", b"original")])

    def test_a_file_that_opened_with_problems_is_the_open_one(self):
        for name in ("scene.blend", "other.blend"):
            (self.root / name).write_bytes(b"original")
        hooks = self.bpy.app.handlers = file_hooks()
        self.commands = Commands(self.bpy, self.temp.name)
        self.writer()
        self.commands("blender.file.open", {"path": "scene.blend"})
        # Blender raises for any problem it reports, also after it put the new file in place.
        ran = hooks.load_pre + hooks.load_post

        def reports(filepath, **_):
            for hook in ran:
                hook(filepath, None)
            raise RuntimeError("Error: Failed to read blend file /somewhere/private")
        self.bpy.ops.wm.open_mainfile = reports
        opened = self.commands("blender.file.open", {"path": "other.blend"})
        row = next(row for row in json.loads((ROOT / "schemas/commands.json").read_text(encoding="utf-8"))
                   if row["name"] == "blender.file.open")
        self.assertLessEqual(set(opened), set(row["output_schema"]["properties"]))
        self.assertIn("Blender reported problems", opened.pop("warning"))
        self.assertEqual(opened, {"changed": True, "path": "other.blend", "use_scripts": False})
        self.assertEqual(self.refused({"path": "scene.blend"}), "not_opened")
        self.commands("blender.file.save_current", {"path": "other.blend"})
        # When Blender does not say which file is open now, neither does the answer.
        ran = []
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.file.open", {"path": "scene.blend"})
        self.assertEqual(caught.exception.code, "BackendFailed")

    def test_an_almost_full_disk_takes_saves_but_no_new_files(self):
        scene = self.root / "scene.blend"
        scene.write_bytes(b"original")
        self.writer()
        self.commands("blender.file.open", {"path": "scene.blend"})
        module = sys.modules[Commands.__module__]
        left = types.SimpleNamespace(free=module.KEPT_FREE_BYTES - 1)
        with mock.patch.object(module.shutil, "disk_usage", return_value=left):
            for command, args in (("blender.file.save_new", {"path": "copy.blend"}),
                                  ("blender.file.save", {"path": "copy.blend"}),
                                  ("blender.render", {"path": "copy.png"}),
                                  ("blender.export.glb", {"path": "copy.glb", "collection": "Scene"})):
                with self.subTest(command=command), self.assertRaises(CommandError) as caught:
                    self.commands(command, args)
                self.assertEqual(getattr(caught.exception, "file_refusal", None), "disk_almost_full")
            self.assertEqual([p.name for p in self.root.iterdir()], ["scene.blend"])
            self.commands("blender.file.save", {"path": "scene.blend"})
            self.assertTrue(scene.read_bytes().startswith(b"ours"))
            # Unsaved work at the end of a session is what that space is for.
            self.assertTrue((self.root / self.commands.keep_unsaved("scene.blend")).exists())
        # A drive that does not say how much is left does not stop the work.
        with mock.patch.object(module.shutil, "disk_usage", side_effect=PermissionError):
            self.commands("blender.file.save_new", {"path": "copy.blend"})

    def test_render_replaces_only_its_own_pictures(self):
        render, during = self.bpy.context.scene.render, []

        def write(write_still):
            self.assertTrue(write_still)
            Path(render.filepath).write_bytes(b"picture %d" % len(during))
            for step in during:
                step()
            return {"FINISHED"}
        self.bpy.ops.render = types.SimpleNamespace(render=write)

        def refused(name):
            with self.assertRaises(CommandError) as caught:
                self.commands("blender.render", {"path": name})
            self.assertEqual((caught.exception.code, caught.exception.file_refusal), ("Conflict", "exists"))

        photo, ours = self.root / "photo.png", self.root / "ours.png"
        photo.write_bytes(b"the client's photo")
        refused("photo.png")
        self.commands("blender.render", {"path": "ours.png"})
        self.commands("blender.render", {"path": "ours.png"})
        self.assertEqual(ours.read_bytes(), b"picture 0")
        # Someone puts another picture there, before or while the next one is rendered.
        ours.write_bytes(b"retouched by hand")
        refused("ours.png")
        during.append(lambda: (self.root / "late.png").write_bytes(b"arrived first"))
        refused("late.png")
        self.assertEqual(photo.read_bytes(), b"the client's photo")
        self.assertEqual(ours.read_bytes(), b"retouched by hand")
        self.assertEqual((self.root / "late.png").read_bytes(), b"arrived first")
        self.assertEqual(render.filepath, "")
        self.assertEqual(sorted(p.name for p in self.root.iterdir()), ["late.png", "ours.png", "photo.png"])
        # Our picture was deleted, and another one arrives right after the last look.
        during.clear()
        ours.unlink()
        module = sys.modules[Commands.__module__]
        real = module.publish_new
        def after_another(temporary, target):
            ours.write_bytes(b"arrived last")
            real(temporary, target)
        with mock.patch.object(module, "publish_new", after_another):
            refused("ours.png")
        self.assertEqual(ours.read_bytes(), b"arrived last")

    @unittest.skipIf(os.name == "nt", "Windows renames the file instead")
    def test_a_drive_without_hard_links_keeps_the_picture(self):
        render = self.bpy.context.scene.render
        def write(write_still):
            Path(render.filepath).write_bytes(b"picture")
            os.utime(render.filepath, (1, 1))
            return {"FINISHED"}
        self.bpy.ops.render = types.SimpleNamespace(render=write)
        with mock.patch("os.link", side_effect=PermissionError("no hard links")):
            for _ in range(2):  # The second one replaces our own picture.
                self.commands("blender.render", {"path": "ours.png"})
            module = sys.modules[Commands.__module__]
            (self.root / "new.png").write_bytes(b"new")
            (self.root / "taken.png").write_bytes(b"keep")
            with self.assertRaises(FileExistsError):
                module.publish_new(str(self.root / "new.png"), str(self.root / "taken.png"))
        self.assertEqual((self.root / "taken.png").read_bytes(), b"keep")
        self.assertEqual(sorted(p.name for p in self.root.iterdir()), ["new.png", "ours.png", "taken.png"])

    def writer(self, before_finish=None):
        """A fake Blender whose saves write a new version; `before_finish` runs during the write."""
        versions = iter(range(100))
        def save(**kwargs):
            Path(kwargs["filepath"]).write_bytes(b"ours %d" % next(versions))
            if before_finish:
                before_finish()
            return {"FINISHED"}
        self.bpy.ops.wm = types.SimpleNamespace(save_as_mainfile=save, open_mainfile=lambda **_: {"FINISHED"})
        self.written = types.SimpleNamespace()
        class Libraries(list):
            pass
        self.bpy.data.libraries = Libraries()
        self.bpy.data.libraries.load = lambda path, link: contextlib.nullcontext((self.written, None))

    def test_a_save_names_what_blender_left_out(self):
        self.writer()
        def material(name, **more):
            return types.SimpleNamespace(name=name, library=None, **more)
        self.bpy.data.materials = [material("Oak"), material("Night"), types.SimpleNamespace(name="Linked", library="x")]
        self.bpy.data.images = [material("Render Result", source="VIEWER", filepath="")]
        self.bpy.data.brushes = [material("Draw")]
        self.written = types.SimpleNamespace(materials=["Oak"], images=[], brushes=[])
        for command in ("blender.file.save", "blender.file.save_new"):
            saved = self.commands(command, {"path": command[-3:] + ".blend"})
            self.assertEqual(saved["dropped"], {"count": 1, "items": [{"type": "materials", "name": "Night"}]})
        self.written.materials.append("Night")
        self.assertNotIn("dropped", self.commands("blender.file.save", {"path": "ave.blend"}))
        # A file that cannot be compared is still saved.
        self.bpy.data.libraries.load = lambda path, link: (_ for _ in ()).throw(OSError())
        self.assertIs(self.commands("blender.file.save", {"path": "ave.blend"})["dropped_unknown"], True)

    def test_a_save_names_outside_files_that_changed(self):
        self.writer()
        picture = self.root / "menu.png"
        picture.write_bytes(b"menu")
        image = types.SimpleNamespace(name="menu.png", library=None, filepath="//menu.png", packed_file=None)
        self.bpy.data.images = [image]
        self.written.images = ["menu.png"]
        self.bpy.path = types.SimpleNamespace(abspath=lambda path, library: str(self.root / path[2:]))
        save = lambda: self.commands("blender.file.save", {"path": "scene.blend"})
        self.assertNotIn("external_changed", save())
        os.utime(picture, (1, 1))
        self.assertNotIn("external_changed", save(), "the same picture, written again")
        picture.write_bytes(b"another menu")
        changed = {"count": 1, "items": [{"type": "images", "name": "menu.png", "file": "//menu.png", "change": "replaced"}]}
        self.assertEqual(save()["external_changed"], changed)
        self.assertEqual(self.commands("blender.file.open", {"path": "scene.blend"})["external_changed"], changed)
        self.assertNotIn("external_changed", save(), "opening the document again takes the picture as it is")
        picture.unlink()
        self.assertEqual(save()["external_changed"]["items"][0]["change"], "missing")
        image.packed_file = object()
        self.assertNotIn("external_changed", save())

    def other_person_saves(self, name="scene.blend"):
        """Blender writes a new file and renames it over the old one."""
        (self.root / "other.tmp").write_bytes(b"someone else's work")
        os.replace(self.root / "other.tmp", self.root / name)

    def refused(self, args):
        with self.assertRaises(CommandError) as caught:
            self.commands("blender.file.save", args)
        self.assertEqual(caught.exception.code, "Conflict")
        return caught.exception.file_refusal

    def test_save_refuses_a_file_someone_else_changed(self):
        scene = self.root / "scene.blend"
        scene.write_bytes(b"original")
        self.writer()
        self.commands("blender.file.open", {"path": "scene.blend"})
        self.commands("blender.file.save", {"path": "scene.blend"})
        self.commands("blender.file.save", {"path": "scene.blend"})
        self.assertEqual(scene.read_bytes(), b"ours 1")
        self.other_person_saves()
        self.assertEqual(self.refused({"path": "scene.blend"}), "changed_on_disk")
        self.assertEqual(self.refused({"path": "scene.blend", "replace": False}), "changed_on_disk")
        self.assertEqual(scene.read_bytes(), b"someone else's work")
        # Reading their version, or an explicit replace, makes the next save possible.
        self.commands("blender.file.open", {"path": "scene.blend"})
        self.commands("blender.file.save", {"path": "scene.blend"})
        self.other_person_saves()
        self.commands("blender.file.save", {"path": "scene.blend", "replace": True})
        self.assertTrue(scene.read_bytes().startswith(b"ours"))
        self.assertEqual(sorted(p.name for p in self.root.iterdir()), ["scene.blend"])

    def test_save_notices_a_change_that_lands_while_it_writes(self):
        scene = self.root / "scene.blend"
        scene.write_bytes(b"original")
        self.writer(before_finish=self.other_person_saves)
        self.commands("blender.file.open", {"path": "scene.blend"})
        self.assertEqual(self.refused({"path": "scene.blend"}), "changed_on_disk")
        self.assertEqual(scene.read_bytes(), b"someone else's work")
        self.assertEqual(sorted(p.name for p in self.root.iterdir()), ["scene.blend"])

    def test_a_change_right_after_a_save_is_not_taken_for_ours(self):
        """Someone else's save can land between our file reaching its place and us noting it."""
        scene = self.root / "scene.blend"
        self.writer()
        module = sys.modules[Commands.__module__]
        for command, path, publish in (("blender.file.save_new", "new.blend", "publish_new"),
                                       ("blender.file.save", "scene.blend", "replace_with_backup")):
            real = getattr(module, publish)
            def then_other_person_saves(*args, real=real, path=path):
                real(*args)
                self.other_person_saves(path)
            with mock.patch.object(module, publish, then_other_person_saves):
                self.commands(command, {"path": path})
            self.assertEqual(self.refused({"path": path}), "changed_on_disk", command)
            self.assertEqual((self.root / path).read_bytes(), b"someone else's work")
        self.assertTrue(scene.exists())

    def test_save_refuses_a_file_this_session_never_opened(self):
        (self.root / "scene.blend").write_bytes(b"keep")
        self.writer()
        self.assertEqual(self.refused({"path": "scene.blend"}), "not_opened")
        self.assertEqual((self.root / "scene.blend").read_bytes(), b"keep")
        self.commands("blender.file.save_new", {"path": "mine.blend"})
        self.commands("blender.file.save", {"path": "mine.blend"})

    def test_save_refuses_a_file_that_is_no_longer_the_open_one(self):
        """Opening another file must not leave the way free to put it over the one open before."""
        for name in ("scene.blend", "other.blend"):
            (self.root / name).write_bytes(b"keep")
        hooks = file_hooks()
        self.bpy.app.handlers = hooks
        self.commands = Commands(self.bpy, self.temp.name)
        self.writer()
        self.commands("blender.file.open", {"path": "scene.blend"})
        self.commands("blender.file.open", {"path": "other.blend"})
        self.assertEqual(self.refused({"path": "scene.blend"}), "not_opened")
        self.commands("blender.file.open", {"path": "scene.blend"})
        for hook in (hooks.load_pre, hooks.load_post):  # the user starts an empty scene
            hook[0]("", None)
        self.assertEqual(self.refused({"path": "scene.blend"}), "not_opened")
        self.assertEqual((self.root / "scene.blend").read_bytes(), b"keep")
        # A scene that was saved under two names is still both of them.
        self.commands("blender.file.open", {"path": "scene.blend"})
        self.commands("blender.file.save_new", {"path": "copy.blend"})
        self.commands("blender.file.save", {"path": "copy.blend"})
        self.commands("blender.file.save", {"path": "scene.blend"})

    def test_save_current_only_updates_the_file_the_scene_came_from(self):
        for name in ("scene.blend", "other.blend"):
            (self.root / name).write_bytes(b"keep")
        self.writer()
        def refused(path):
            with self.assertRaises(CommandError) as caught:
                self.commands("blender.file.save_current", {"path": path})
            return caught.exception.code, getattr(caught.exception, "file_refusal", None)
        self.commands("blender.file.open", {"path": "scene.blend"})
        self.assertEqual(self.commands("blender.file.save_current", {"path": "scene.blend"}),
                         {"changed": True, "path": "scene.blend", "copy": True})
        self.assertEqual(refused("other.blend"), ("Conflict", "not_opened"))
        self.assertEqual(refused("new.blend"), ("NotFound", None))
        self.other_person_saves()
        self.assertEqual(refused("scene.blend"), ("Conflict", "changed_on_disk"))
        # There is no way to insist: that takes the command that always asks.
        with self.assertRaises(CommandError):
            self.commands("blender.file.save_current", {"path": "scene.blend", "replace": True})
        self.assertEqual((self.root / "scene.blend").read_bytes(), b"someone else's work")
        self.assertEqual(sorted(p.name for p in self.root.iterdir()), ["other.blend", "scene.blend", "scene.blend1"])
        self.assertEqual((self.root / "scene.blend1").read_bytes(), b"keep")

    def test_saving_again_keeps_the_version_from_before_the_work(self):
        # Blender keeps no version at all when its preference is 0; there is nobody to ask then.
        for kept in (0, 1):
            with self.subTest(save_version=kept):
                self.bpy.context.preferences = types.SimpleNamespace(
                    filepaths=types.SimpleNamespace(save_version=kept))
                name = f"scene{kept}.blend"
                (self.root / name).write_bytes(b"before")
                self.writer()
                save = lambda: self.commands("blender.file.save_current", {"path": name})
                versions = lambda: {p.name: p.read_bytes() for p in self.root.iterdir() if p.name.startswith(name)}
                self.commands("blender.file.open", {"path": name})
                for _ in range(3):
                    save()
                # Opening its own work again does not make it somebody else's.
                self.commands("blender.file.open", {"path": name})
                save()
                self.assertEqual(versions(), {name: b"ours 3", f"{name}1": b"before"})
                # Somebody else's save in between is a version worth keeping.
                self.other_person_saves(name)
                self.commands("blender.file.open", {"path": name})
                save()
                save()
                self.assertEqual(versions(), {name: b"ours 5", f"{name}1": b"someone else's work"})

    def test_save_keeps_the_previous_versions_like_blender(self):
        self.bpy.context.preferences = types.SimpleNamespace(filepaths=types.SimpleNamespace(save_version=2))
        self.writer()
        for _ in range(4):
            self.commands("blender.file.save", {"path": "scene.blend"})
        contents = {p.name: p.read_bytes() for p in self.root.iterdir()}
        self.assertEqual(contents, {"scene.blend": b"ours 3", "scene.blend1": b"ours 2", "scene.blend2": b"ours 1"})

    def test_files_opened_or_saved_from_the_interface_count_as_seen(self):
        hooks = file_hooks()
        self.bpy.app.handlers = hooks
        scene = self.root / "scene.blend"
        scene.write_bytes(b"original")
        self.commands = Commands(self.bpy, self.temp.name)
        self.writer()
        hooks.load_pre[0](str(scene), None)
        self.other_person_saves()  # lands while Blender reads the file
        hooks.load_post[0](str(scene), None)
        self.assertEqual(self.refused({"path": "scene.blend"}), "changed_on_disk")
        hooks.save_post[0](str(scene), None)  # the user saved it from Blender
        self.commands("blender.file.save", {"path": "scene.blend"})
        self.commands.seen.close()
        self.assertEqual((hooks.load_pre, hooks.load_post, hooks.load_post_fail, hooks.save_post), ([], [], [], []))

    def test_unsaved_work_is_copied_and_no_file_is_replaced_or_removed(self):
        scene, folder = self.root / "scene.blend", self.root / "semwright-recovery"
        scene.write_bytes(b"original")
        self.writer()
        first = self.commands.keep_unsaved("scene.blend")
        self.assertRegex(first, r"^semwright-recovery/scene-\d{8}-\d{6}Z-[0-9a-f]{4}\.blend$")
        self.assertEqual((self.root / first).read_bytes(), b"ours 0")
        os.utime(self.root / first, (1, 1))
        # A copy of a copy keeps the name of the scene, and a scene without a file gets one.
        second = self.commands.keep_unsaved(first)
        untitled = self.commands.keep_unsaved(None)
        self.assertRegex(second, r"/scene-\d{8}-\d{6}Z-[0-9a-f]{4}\.blend$")
        self.assertIn("/untitled-", untitled)
        self.assertEqual(sorted(p.name for p in folder.iterdir()),
                         sorted([".gdignore", ".gitignore", *(Path(p).name for p in (first, second, untitled))]))
        self.assertEqual(scene.read_bytes(), b"original")
        # Only a copy that is newer than the file has something the file may lack.
        os.utime(scene, (2, 2))
        self.assertEqual(self.commands.recovery_copies("scene.blend"), [second])
        self.assertEqual(self.commands.recovery_copies()[-1], first)
        module = sys.modules[Commands.__module__]
        self.assertFalse(self.commands.recovery_full())
        with mock.patch.object(module, "RECOVERY_BYTES", 1), self.assertRaises(CommandError) as full:
            self.assertTrue(self.commands.recovery_full())
            self.commands.keep_unsaved("scene.blend")
        self.assertEqual(full.exception.code, "ResourceExhausted")
        self.assertEqual(len(self.commands.recovery_copies()), 3)
        # A long name is cut in its copy, and the file still finds it.
        (self.root / f"{'á' * 100}.blend").touch()
        os.utime(self.root / f"{'á' * 100}.blend", (2, 2))
        long = self.commands.keep_unsaved(f"{'á' * 100}.blend")
        self.assertEqual(self.commands.recovery_copies(f"{'á' * 100}.blend"), [long])

    @unittest.skipIf(os.name == "nt", "links need a privilege on Windows")
    def test_unsaved_work_does_not_follow_a_link(self):
        with tempfile.TemporaryDirectory() as outside:
            os.symlink(outside, self.root / "semwright-recovery")
            self.writer()
            with self.assertRaises(CommandError) as caught:
                self.commands.keep_unsaved("scene.blend")
            self.assertEqual(caught.exception.code, "PolicyDenied")
            self.assertEqual(os.listdir(outside), [])

    def test_the_file_open_at_startup_counts_as_seen(self):
        scene = self.root / "scene.blend"
        scene.write_bytes(b"original")
        # Blender hides bpy.data while it enables an add-on; the first command notes the file.
        self.commands("blender.status", {})
        self.bpy.data.filepath = str(scene)
        self.commands("blender.status", {})
        self.writer()
        self.commands("blender.file.save", {"path": "scene.blend"})
        self.other_person_saves()
        self.assertEqual(self.refused({"path": "scene.blend"}), "changed_on_disk")

    def test_inspect_lists_names_without_opening(self):
        (self.root / "task.blend").write_bytes(b"BLENDER-fixture")
        opened = []

        class Load:
            def __init__(self, path, link):
                opened.append((path, link))
            def __enter__(self):
                return types.SimpleNamespace(objects=["Cube"], materials=["Mat"]), types.SimpleNamespace()
            def __exit__(self, *exc):
                return False

        self.bpy.data.libraries = types.SimpleNamespace(load=Load)
        result = self.commands("blender.file.inspect", {"path": "task.blend"})
        self.assertEqual(result["objects"], ["Cube"])
        self.assertEqual(result["materials"], ["Mat"])
        self.assertEqual(result["sha256"], hashlib.sha256(b"BLENDER-fixture").hexdigest())
        self.assertEqual(opened, [(str(self.root / "task.blend"), False)])

    def test_object_reports_material_slots(self):
        obj = self.bpy.data.objects.new("a")
        obj.data.materials = [types.SimpleNamespace(name="m"), None]
        self.assertEqual(self.commands("blender.object.get", {"name": "a"})["object"]["materials"], ["m"])

    def test_render_restores_settings(self):
        render = self.bpy.context.scene.render
        render.filepath = "previous"
        render.image_settings.file_format = "JPEG"
        def fail(**kwargs):
            raise RuntimeError("fixture render failure")
        self.bpy.ops.render = types.SimpleNamespace(render=fail)
        with self.assertRaises(RuntimeError):
            self.commands("blender.render", {"path": "render.png"})
        self.assertEqual(render.filepath, "previous")
        self.assertEqual(render.image_settings.file_format, "JPEG")


if __name__ == "__main__":
    unittest.main()
