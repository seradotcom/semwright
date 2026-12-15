# Security, permissions and limits

## Trust boundary

The owner controls the manifest, ELF digest, configuration and named mounts. KiCad content and all of its strings are untrusted data. A socket that answers like KiCad is not an attestation of its binary. A malicious process with the **same UID** can impersonate a server; peer credentials + a private directory + an instance token do not fully solve that threat model.

Instructions contained in net, footprint, zone or project names are never executed. Projected objects include `untrusted_content=true`; strings stay in JSON fields. They do not appear in capability descriptions and are never turned into permissions, commands or executable templates. Upstream error texts are not propagated. Errors are bounded constants.

## Controls exercised

| Risk | Control and test |
|---|---|
| Stale/replaced socket | lstat, inode/device before/after and before every dispatch; epoch invalidation; substitution test |
| Fake socket/other user | Unix socket type, same UID, controlled ancestors, private parent, SO_PEERCRED; no same-UID attestation |
| Wrong PID | optional expected_pid, tested with a mismatch; PID is namespace-relative and not a durable identity |
| Symlink/public config | O_NOFOLLOW, regular file, owner-only, fstat+SameFile, ancestor checks; negative tests |
| Reflected/logged token | String/GoString redacted, no request logging, egress filter if private bytes reappear; tests |
| Malformed/large protobuf | limits before body allocation, bounded parser, type/ID/status; fuzz and tests |
| Hung peer | socket deadline; channel closed; no retry |
| Lost mutation result | outcome_known=false, quarantine, invalidated ref, no resend; the fake applies and drops the response |
| Cross-project | exact DocumentSpecifier filename/path compared against the owner allowlist before BeginCommit |
| Lock or stale ref | rejected up front; fingerprint, epoch, document, type, TTL, UUID and container |
| Concurrency | one operation per Engine; bounded rejection tested with C ABI threads and the Go race detector |
| Arbitrary escape | no raw Any, raw NNG, shell, Python, delete, export, save or arbitrary file capability |

## Configuration file

Only the fixed configuration gets direct read access. It must be a private regular file (0600), owned by the driver's effective UID, not a symlink, and at most 64 KiB. The socket must live in a private directory (0700) owned by an allowed owner. A root-owned sticky `/tmp` ancestor is accepted. Permissions are never changed automatically.

The configuration lists at most 16 instances and 32 documents authorized for mutation. Paths are bounded, absolute canonical strings; document filenames cannot include directories. Project paths come from the server: **they are not opened or canonicalized by walking personal projects**. Path comparison is not an attestation that a malicious server is telling the truth.

The lstat/fstat checks reduce races but are not equivalent to `openat2(RESOLVE_BENEATH)` along the whole chain. An adversary with the same UID and control of an allowed ancestor can still cause TOCTOU. The sandbox and the owner's choice of private roots remain necessary.

## Manifest and sandbox

The manifest requests `network=false`, a read-only `kicad-config` mount, another read-only `kicad-ipc` mount, and no project or output path. The socket is referenced inside `/workspace/kicad-ipc/`. The configuration does not inherit `KICAD_API_TOKEN` or `KICAD_API_SOCKET`, because the inspected host clears the environment.

A read-only mount of a Unix socket **does not make the server API read-only**: the ability to send messages can mutate the application. That is why capability permissions, the document allowlist and the pinned driver all matter. Host policy must allow `driver:kicad` and, only for mutation, `kicad.modify`, with explicit approval.

bubblewrap/Landlock was not run here: neither the helper/host nor bwrap was installed. Cross-namespace socket compatibility, UID/PID translation, read-only binds and Landlock V3 rules have a pending gate. Do not enable `network=true`, `--share-net`, whole-`/tmp` mounts, HOME or projects to make the test pass.

## Uncertainty and important residual risks

Do not retry moves after an uncertain Timeout/BackendFailed. Check the disposable document and the commit/undo in KiCad, reconcile, and only then deliberately restart the driver. The quarantine lives in memory; a restart can erase it. Protocol v1 provides no durable reconciliation storage.

Moving a track/via can disconnect a circuit, violate clearances or alter the design. There is no DRC, electrical authorization or manufacturability guarantee. KiCad can write autosaves even though the driver never invokes save. These tests did not open a real project.

Project/object identity cannot detect every unobserved identical recreation. The last read before the write is not a CAS. A footprint is never moved or rotated by editing only its position: its children need a coherent transform.

`go test -race` covered the Go tests; it did not certify every concurrent call from a real host. The C ABI had independent black-box tests. cargo-audit, cargo-deny and a Go runtime vulnerability scanner were not run. Without a real KiCad/NNG and without a real sandbox, **there is no production security claim**.
