# Bridge protocol v2

Transport is WebSocket bound only to loopback. The bridge always binds `127.0.0.1` and also binds `::1` when IPv6 loopback is available, on the same port used by the plugin's `ws://localhost:<port>` URL. No LAN/public bind is permitted.

Handshake:

```text
Hello(session/document/generation/revision/plugin metadata)
  <- Challenge(nonce)
Authenticate(HMAC-SHA256 proof)
  <- Ready(revision)
Request / Response / Event / Ping-Pong / Close
```

A fresh 256-bit pairing secret is generated per driver lifetime. The proof binds the fresh server nonce, session ID and generation. Captured proofs cannot authenticate a new challenge; wrong proofs never register a session.

Requests carry correlation IDs, session/generation and optional expected revision. Responses from the wrong generation are stale. Duplicate/late IDs are rejected. Remote document-change events advance revision state.

Connection continuity is generation-based. After the first authenticated pairing, the plugin retains the pairing secret only in process memory. A transient WebSocket close triggers bounded exponential reconnect (250 ms to 4 s), reuses the same session ID and increments generation before performing a fresh server challenge/HMAC authentication. The server heartbeats idle sessions, retires stale generations on every exit path, clears pending waiters immediately when a connection dies or is superseded, and asks older generations to close when a newer generation authenticates. Manual Disconnect clears the in-memory secret and cancels reconnect attempts.

Bridge-backed requests remain bounded. If a session writer closes or a pending response channel disappears, that generation is invalidated immediately rather than remaining visible as a ghost session. A normal operation timeout does not tear down an otherwise healthy WebSocket: the timed-out request ID is retained in a bounded tombstone set so a late plugin response can advance revision state and be discarded without being misclassified as a duplicate protocol violation. Read/write callers therefore fail promptly on dead connections while slow-but-live sessions remain connected.

When `SEMWRIGHT_FIGMA_BRIDGE_LOG` is set, the bridge emits secret-safe JSON diagnostics to stderr for listener startup, authentication, supersession, disconnect cleanup, request completion/failure, operation name and latency. Pairing secrets, HMAC proofs and authorization material are never logged.

Limits include a 1 MiB control-message ceiling, bounded pending requests, bounded session metadata and operation-specific semantic budgets. Export bytes are retained behind bounded plugin artifact tokens and retrieved with paginated `artifact.read` chunks rather than giant JSON arrays; successful export operations are promoted to Driver Protocol v2 `JobArtifact` metadata. A generic child-to-host binary stream/store handoff remains future SDK work.

The production Rust driver starts this bridge and `Driver::execute` dispatches bridge-backed operations through it. This bridge protocol is distinct from Semwright Driver Protocol v2: the driver negotiates `events=true` at the child-driver layer and forwards allowlisted plugin events as bounded `figma.*` child events. The production fake-Figma E2E exercises Driver Protocol v2 -> WebSocket -> fake-plugin request/response flow.

Security invariants: loopback only, ephemeral secret, HMAC authentication, strict serde envelopes, replay/generation rejection, no eval/Function/import surface, and untrusted Figma content treated as data.

## Trusted resume after application restart

Manual pairing issues a separate rotating resume credential in `Ready`. The pairing secret itself remains memory-only. The plugin main thread persists only the resume credential through the official document-scoped `figma.clientStorage` API.

Resume uses a fresh server nonce and a domain-separated HMAC transcript (`figma-resume-v1`). Credentials remain opaque and stable only for the lifetime of the running driver, use a fresh nonce and generation for every resume, refresh their bounded TTL after successful authentication, and are revoked by explicit Disconnect. A driver restart intentionally invalidates all stored resume credentials. A plugin the broker remembers then reconnects through approval-based pairing without a question (see below); any other plugin must be approved or paired again.

## Approval-based pairing

Driver protocol v9 lets the plugin connect without a code. Instead of `Hello`, the plugin sends `PairRequest` (the same fields plus an optional `document_name` and `device_token`). The bridge answers `PairPending { comparison_code, expires_in_ms }` and asks the broker, through the driver host, with a `PairingPrompt`. The broker puts the question only to the person at the desktop: its approval window or console, never an agent or an MCP client form. The window and the plugin show the same six-digit code, so the person can tell their plugin apart from another local program on the same port. Nothing is sent by the plugin until the answer; the request expires after 330 seconds, longer than the question stays open.

On approval the bridge registers the session and sends `Ready` with the resume credential and a `device_token`. The pairing secret never leaves the driver. On refusal it sends `Close` with `pairing_declined`, `pairing_busy` or `pairing_unavailable`; the last means the host cannot ask, and the plugin offers the pairing code instead.

The broker remembers approved plugins across restarts. It stores only a SHA-256 digest of each `device_token`, bound to the provider that requested it, and forgets entries unused for 180 days. A later `PairRequest` carrying a remembered token connects without a question; every recognition is still audited. `ForgetDevice { device_token }`, sent when the person presses Disconnect, makes the broker forget the plugin.
