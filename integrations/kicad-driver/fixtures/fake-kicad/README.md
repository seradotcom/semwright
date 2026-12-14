# Independent fake IPC

`server.py` uses the Python stdlib, a temporary Unix socket and protobuf bytes. It implements SP IPC/REQ-REP v0 and the curated responses, staged commits, selection and controlled failures. It does not use the Go parser or open project files. The Google Protobuf library separately validates an envelope/version fixture.

The fake supports the normal/busy/hang/drop/oversized/malformed/wrong_id/reject_item/apply_then_drop states. Tests control token changes, document changes, deletion/reuse and socket replacement. The only tokens included are explicitly synthetic constants. They are not KiCad credentials.

This implementation **is neither libnng nor KiCad**. A pass verifies the implemented contract and its negative tests, not compatibility with a real editor.
