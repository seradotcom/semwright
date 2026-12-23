"""Bounded local transports. Socket threads never access bpy; the timer drains a queue.

Two listeners feed the same main-thread queue:
- Linux keeps the peer-credentialed Unix socket (protocol 1) when a runtime directory exists.
- Every OS serves loopback TCP on exactly 127.0.0.1 (protocol 2). A private ``bridge.json``
  names the ephemeral port and a per-registration token; both sides prove possession of the
  token with HMAC-SHA256 before any command is accepted.
"""
import hashlib
import hmac
import json
import os
import secrets
import queue
import select
import socket
import stat
import struct
import sys
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path

from .validation import CommandError

MAX_FRAME = 1_048_576
LOOPBACK_HOST = "127.0.0.1"
LOOPBACK_PROTOCOL = 2
ENDPOINT_FILE_NAME = "bridge.json"
SERVER_LABEL = "semwright-blender/server\n"
CLIENT_LABEL = "semwright-blender/client\n"
NONCE_HEX_LEN = 32
PROOF_HEX_LEN = 64


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("Duplicate JSON key")
        result[key] = value
    return result


def read_frame(stream):
    def exact(size):
        pieces = []
        while size:
            block = stream.recv(size)
            if not block:
                raise EOFError("Truncated frame")
            size -= len(block)
            pieces.append(block)
        return b"".join(pieces)
    length = struct.unpack(">I", exact(4))[0]
    if not 0 < length <= MAX_FRAME:
        raise ValueError("Invalid frame size")
    return json.loads(exact(length), object_pairs_hook=_unique_object,
                      parse_constant=lambda _: (_ for _ in ()).throw(ValueError("Non-finite number")))


def write_frame(stream, value):
    body = json.dumps(value, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode()
    if not 0 < len(body) <= MAX_FRAME:
        raise ValueError("Output exceeds frame limit")
    stream.sendall(struct.pack(">I", len(body)) + body)


def private_directory(path):
    """Owner-only directory. On Windows the directory inherits its ACL from the user profile."""
    path = Path(path)
    if not path.exists():
        path.mkdir(mode=0o700)
    meta = path.lstat()
    if not stat.S_ISDIR(meta.st_mode):
        raise PermissionError("Private path must be a real directory")
    if os.name != "nt" and (meta.st_uid != os.getuid() or stat.S_IMODE(meta.st_mode) != 0o700):
        raise PermissionError("Directory must be owned by this user and mode 0700")
    return path


def endpoint_directory(environ=None, platform=None):
    """Directory of ``bridge.json`` and ``addon.json``; mirrors the broker's resolution."""
    environ = os.environ if environ is None else environ
    platform = sys.platform if platform is None else platform

    def absolute(name):
        value = environ.get(name)
        if not value:
            return None
        path = Path(value)
        if not path.is_absolute():
            raise ValueError(f"{name} must be an absolute path")
        return path

    override = absolute("SEMWRIGHT_BLENDER_ENDPOINT_DIR")
    if override is not None:
        return override
    if platform == "win32":
        base = absolute("LOCALAPPDATA")
        if base is None:
            raise ValueError("LOCALAPPDATA is required for the Blender bridge")
        return base / "Semwright" / "blender"
    home = absolute("HOME")
    if platform == "darwin":
        if home is None:
            raise ValueError("HOME is required for the Blender bridge")
        return home / "Library" / "Application Support" / "Semwright" / "blender"
    state = absolute("XDG_STATE_HOME")
    if state is None:
        if home is None:
            raise ValueError("HOME is required for the Blender bridge")
        state = home / ".local" / "state"
    return state / "semwright" / "blender"


def endpoint_directory_warning(directory, environ=None, platform=None):
    """Warning text when a Windows endpoint directory sits outside the user's profile, else None.

    Outside the profile the directory does not inherit the profile's owner-only ACL. The broker
    still refuses a loosely protected ``bridge.json``, so this fails closed; the warning only
    explains why the broker would refuse to connect.
    """
    environ = os.environ if environ is None else environ
    platform = sys.platform if platform is None else platform
    if platform != "win32":
        return None

    def parts(value):
        return [part.lower() for part in str(value).replace("/", "\\").split("\\") if part]

    target = parts(directory)
    if any(part in (".", "..") for part in target):
        return f"Semwright endpoint directory {directory} contains '.' or '..' components"
    for name in ("LOCALAPPDATA", "USERPROFILE"):
        root = parts(environ.get(name) or "")
        if root and len(target) > len(root) and target[:len(root)] == root:
            return None
    return (f"Semwright endpoint directory {directory} is outside your user profile, so it may not be "
            "owner-only; the broker refuses an endpoint file that other users can read or change. "
            "Unset SEMWRIGHT_BLENDER_ENDPOINT_DIR or point it inside %LOCALAPPDATA%.")


def ensure_endpoint_directory(directory):
    directory = Path(directory)
    # The parent is Semwright's state folder, which the broker requires to be owner-only.
    if not directory.parent.exists():
        directory.parent.parent.mkdir(parents=True, exist_ok=True)
        private_directory(directory.parent)
    return private_directory(directory)


def _proof(token, label, first, second):
    return hmac.new(token, (label + first + "\n" + second).encode(), hashlib.sha256).hexdigest()


def server_proof(token, client_nonce, server_nonce):
    return _proof(token, SERVER_LABEL, client_nonce, server_nonce)


def client_proof(token, server_nonce, client_nonce):
    return _proof(token, CLIENT_LABEL, server_nonce, client_nonce)


def _lower_hex(value, length):
    return isinstance(value, str) and len(value) == length and all(c in "0123456789abcdef" for c in value)


def write_private_file(path, text):
    """Atomically replace ``path`` with owner-only content (temporary file + rename)."""
    path = Path(path)
    temporary = path.with_name(f".{path.name}.{os.getpid()}.{secrets.token_hex(4)}.tmp")
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(temporary, flags, 0o600)
    try:
        with os.fdopen(descriptor, "wb") as handle:
            handle.write(text.encode())
        os.replace(temporary, path)
    except BaseException:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass
        raise


@dataclass
class Job:
    request: dict
    deadline: float
    done: threading.Event = field(default_factory=threading.Event)
    cancelled: threading.Event = field(default_factory=threading.Event)
    response: dict | None = None


# Unauthenticated peers get their own small budget and a short deadline, so a local process that
# connects and stays silent can neither hold an execution slot nor delay the broker for long.
PRE_AUTH_SLOTS = 8
HANDSHAKE_SECONDS = 2.0
EXECUTION_SLOTS = 8


class Server:
    """Main-thread job queue fed by an optional Linux Unix socket and/or a loopback listener."""

    def __init__(self, path, dispatch, endpoint_file=None):
        self.path = Path(path) if path is not None else None
        self.endpoint_file = Path(endpoint_file) if endpoint_file is not None else None
        self.dispatch = dispatch
        self.jobs = queue.Queue(maxsize=32)
        self.stopped = threading.Event()
        self.slots = threading.BoundedSemaphore(EXECUTION_SLOTS)
        self.pending = threading.BoundedSemaphore(PRE_AUTH_SLOTS)
        self.listener = None
        self.thread = None
        self.loopback = None
        self.loopback_thread = None
        self.port = None
        self.token = None
        self.connections = set()
        self.lock = threading.Lock()
        self.inode = None

    def start(self):
        if self.path is None and self.endpoint_file is None:
            raise ValueError("No bridge transport configured")
        try:
            if self.path is not None:
                self._start_unix()
            if self.endpoint_file is not None:
                self._start_loopback()
        except BaseException:
            self.stop()
            raise

    def _start_unix(self):
        private_directory(self.path.parent)
        if self.path.exists() or self.path.is_symlink():
            # Never remove another process's live or stale socket implicitly.
            raise FileExistsError("Bridge socket exists; stop its owner or remove it after inspection")
        self.listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            self.listener.bind(str(self.path))
            os.chmod(self.path, 0o600)
            self.inode = self.path.lstat().st_ino
            self.listener.listen(8)
            self.listener.settimeout(0.25)
        except BaseException:
            self.listener.close()
            self.listener = None
            raise
        self.thread = threading.Thread(target=self._accept, args=(self.listener, self._admit_unix),
                                       name="semwright-blender-accept", daemon=True)
        self.thread.start()

    def _start_loopback(self):
        ensure_endpoint_directory(self.endpoint_file.parent)
        self.token = secrets.token_bytes(32)
        self.loopback = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            if os.name == "nt":
                # Another process must not bind the same port and steal connections.
                self.loopback.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            self.loopback.bind((LOOPBACK_HOST, 0))
            self.loopback.listen(8)
            self.loopback.settimeout(0.25)
            self.port = self.loopback.getsockname()[1]
            write_private_file(self.endpoint_file, json.dumps({
                "version": LOOPBACK_PROTOCOL, "transport": "tcp", "host": LOOPBACK_HOST,
                "port": self.port, "pid": os.getpid(), "token": self.token.hex(),
            }, separators=(",", ":")) + "\n")
        except BaseException:
            self.loopback.close()
            self.loopback = None
            raise
        self.loopback_thread = threading.Thread(target=self._accept, args=(self.loopback, self._admit_loopback),
                                                name="semwright-blender-loopback", daemon=True)
        self.loopback_thread.start()

    def _accept(self, listener, admit):
        while not self.stopped.is_set():
            try:
                connection, _ = listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            if not admit(connection) or not self.pending.acquire(blocking=False):
                connection.close()
                continue
            with self.lock:
                self.connections.add(connection)
            threading.Thread(target=self._serve, args=(connection,), daemon=True).start()

    @staticmethod
    def _admit_unix(connection):
        _, uid, _ = struct.unpack("3i", connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        return uid == os.getuid()

    @staticmethod
    def _admit_loopback(connection):
        # Peer identity is proven by the token handshake; only loopback peers are served.
        try:
            return connection.getpeername()[0] == LOOPBACK_HOST
        except OSError:
            return False

    def _handshake(self, connection):
        hello = read_frame(connection)
        if connection.family == socket.AF_INET:
            if (not isinstance(hello, dict) or set(hello) != {"type", "protocol", "client_nonce"}
                    or hello["type"] != "hello" or hello["protocol"] != LOOPBACK_PROTOCOL
                    or not _lower_hex(hello["client_nonce"], NONCE_HEX_LEN)):
                return False
            client_nonce = hello["client_nonce"]
            server_nonce = secrets.token_hex(NONCE_HEX_LEN // 2)
            write_frame(connection, {"type": "challenge", "protocol": LOOPBACK_PROTOCOL,
                                     "server_nonce": server_nonce,
                                     "server_proof": server_proof(self.token, client_nonce, server_nonce)})
            auth = read_frame(connection)
            if (not isinstance(auth, dict) or set(auth) != {"type", "client_proof"} or auth["type"] != "auth"
                    or not _lower_hex(auth["client_proof"], PROOF_HEX_LEN)):
                return False
            expected = client_proof(self.token, server_nonce, client_nonce)
            if not hmac.compare_digest(expected, auth["client_proof"]):
                return False
            write_frame(connection, {"type": "ready", "protocol": LOOPBACK_PROTOCOL, "name": "blender"})
            return True
        if hello != {"type": "hello", "protocol": 1}:
            return False
        write_frame(connection, {"type": "ready", "protocol": 1, "name": "blender"})
        return True

    def _authenticate(self, connection):
        """Run the handshake under the pre-auth budget and an overall deadline.

        The deadline covers the whole exchange, not each ``recv``, so a peer that trickles bytes
        is cut off too. Returns True once the peer is authenticated and holds an execution slot.
        """
        state = {"done": False}

        def expire():
            with self.lock:
                if state["done"]:
                    return
                state["done"] = True
            try:
                connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

        timer = threading.Timer(HANDSHAKE_SECONDS, expire)
        timer.daemon = True
        timer.start()
        try:
            connection.settimeout(HANDSHAKE_SECONDS)
            authenticated = self._handshake(connection)
        finally:
            timer.cancel()
            with self.lock:
                expired = state["done"]
                state["done"] = True
            self.pending.release()
        return authenticated and not expired and self.slots.acquire(blocking=False)

    def _serve(self, connection):
        job = None
        holds_slot = False
        try:
            holds_slot = self._authenticate(connection)
            if not holds_slot:
                return
            connection.settimeout(5)
            request = read_frame(connection)
            if (not isinstance(request, dict) or set(request) != {"type", "id", "command", "args"}
                    or request["type"] != "execute" or not isinstance(request["id"], str)
                    or len(request["id"]) != 32 or any(c not in "0123456789abcdef" for c in request["id"])
                    or not isinstance(request["command"], str) or not isinstance(request["args"], dict)):
                return
            job = Job(request, time.monotonic() + 120)
            self.jobs.put_nowait(job)
            while not job.done.wait(0.1):
                if self.stopped.is_set() or time.monotonic() >= job.deadline:
                    job.cancelled.set()
                    return
                # A closed broker connection prevents work that has not reached the main thread.
                # select() reports readability first, so the peek below cannot block.
                try:
                    if select.select([connection], [], [], 0)[0] and connection.recv(1, socket.MSG_PEEK) == b"":
                        job.cancelled.set()
                        return
                except (BlockingIOError, socket.timeout):
                    pass
            write_frame(connection, job.response)
        except (OSError, ValueError, EOFError, queue.Full, TypeError):
            if job is not None:
                job.cancelled.set()
        finally:
            with self.lock:
                self.connections.discard(connection)
            connection.close()
            if holds_slot:
                self.slots.release()

    def drain(self, max_jobs=4):
        """Call only from Blender's main-thread timer (or a deterministic test driver)."""
        for _ in range(max_jobs):
            try:
                job = self.jobs.get_nowait()
            except queue.Empty:
                break
            if job.cancelled.is_set() or time.monotonic() >= job.deadline:
                job.done.set()
                continue
            try:
                result = self.dispatch(job.request["command"], job.request["args"])
                job.response = {"id": job.request["id"], "ok": True, "data": result}
            except CommandError as error:
                failure = {"code": error.code}
                refusal = getattr(error, "file_refusal", None)
                if refusal is not None:
                    # One fixed word; the broker checks it and writes the message.
                    failure["file"] = refusal
                job.response = {"id": job.request["id"], "ok": False, "error": failure}
            except Exception:
                # No Python tracebacks/paths/document contents are returned or logged.
                job.response = {"id": job.request["id"], "ok": False, "error": {"code": "BackendFailed"}}
            job.done.set()
        return None if self.stopped.is_set() else 0.02

    def stop(self):
        self.stopped.set()
        for listener in (self.listener, self.loopback):
            if listener is not None:
                listener.close()
        with self.lock:
            for connection in tuple(self.connections):
                try:
                    connection.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
        for thread in (self.thread, self.loopback_thread):
            if thread is not None:
                thread.join(timeout=1)
        if self.path is not None and self.inode is not None:
            try:
                if self.path.lstat().st_ino == self.inode:
                    self.path.unlink()
            except FileNotFoundError:
                pass
        self._remove_endpoint()

    def _remove_endpoint(self):
        """Remove ``bridge.json`` only while it still names this listener."""
        if self.endpoint_file is None or self.token is None:
            return
        try:
            current = json.loads(self.endpoint_file.read_text())
        except (OSError, ValueError):
            return
        if isinstance(current, dict) and current.get("token") == self.token.hex():
            try:
                self.endpoint_file.unlink()
            except FileNotFoundError:
                pass
