# Windows security boundaries

## Identity and session
The host identity is the current access-token `TokenUser` SID plus logon session ID. Desktop automation stays in the logged-in user session; no Session 0 service, SeDebugPrivilege, kernel driver, injection, UAC bypass or `uiAccess=true` is introduced.

## UIPI / UAC / secure desktop
`SendInput` is a same/lower-integrity fallback after target/focus revalidation. Refusal is returned as PermissionDenied/Conflict; Semwright never auto-elevates. Password text is redacted and generic UIA reads/writes to password controls fail closed. Real elevated-target and secure-desktop behavior remains `WINDOWS_INTERACTIVE_PENDING`.

## IPC
Named Pipes use a protected DACL for LocalSystem + the exact current-user SID, `PIPE_REJECT_REMOTE_CLIENTS`, kernel-reported PID/session validation and scoped impersonation. `TokenUser` is compared while impersonating and a drop guard always calls `RevertToSelf`. Client-provided identity strings are not authority.

The Windows client requires a live broker process handle supplied in `SEMWRIGHT_BROKER_PROCESS_HANDLE` by a trusted launcher. It retains a non-inheritable duplicate and checks the connected pipe server's PID, user SID and session against that live process before sending a handshake. A missing, invalid, terminated or mismatched handle is refused. The handle is a process capability in the client's own handle table, not a PID; an environment value alone does not create authority. The optional Python MCP launcher forwards an existing handle using an explicit inheritance list; it neither selects the broker nor establishes its provenance. A trusted upstream supervisor must provide the capability and protect the processes. Clients without a trusted handoff fail closed. This does not attest the executable or defend against an attacker with equivalent authority over the supervisor, process memory or pipe handles. Windows on-disk session tickets remain disabled.

The optional source-tree supervisor owns only the broker it starts, refuses an already occupied pipe, and uses a per-pipe mutex among cooperating supervisors. Independently launched brokers can race its preflight. The Windows daemon reserves its first pipe instance before initializing data or providers and keeps that instance for serving; older or unrelated binaries need not do so. Same-user processes with pipe-instance access and aliases remain separate trust boundaries, and no universal single-instance guarantee is claimed. Lifecycle Job Objects terminate owned descendants after launcher failure; they are not a sandbox or a guarantee that effects were rolled back.

## Filesystem and mounts
The generic Windows scoped-filesystem primitive remains conservative and does not claim Linux `openat2` equivalence. Sandbox workspace grants use a separate bounded model: absolute DOS paths, volume-root/UNC/device rejection, reparse and hardlink defenses, stable object identity, per-child AppContainer SID ACLs, read-only/read-write masks, transactional rollback and revocation on exit/kill/drop.

Driver workspace mounts and Plugin workspace mounts have native x64/ARM64 CI evidence. Plugin mounts are workspace-only and non-executable. Driver system-config and secret grants remain read-only/non-executable. Folders in a mount without execute can also be entered as the current directory: a separate allow entry gives folders the traverse right, and files never inherit it because the same bit means execute on a file. External MCP filesystem mounts remain `BLOCKED_PORTABLE_PATH_VIRTUALIZATION`; secure MCP spawn does not imply filesystem parity.

## Executables and sealed tools
Executable verification pins SHA-256, rejects unstable/reparse/multi-link inputs, validates PE architecture and inspects owner/DACL through the verified object. Authenticode is cache-only additional evidence and never replaces digest/ACL policy. Driver sealed tools are Host-staged, re-attested, materialized inside the unique profile and executed only through the Host-mediated protocol; direct executable-path authority remains denied.

## Child containment and resources
Untrusted Driver, Plugin and governed stdio MCP children launch only through the platform-owned secure-spawn path: unique AppContainer/LPAC security capabilities, explicit inherited-handle list, suspended creation, Job assignment before resume, bounded environment/cwd and process-tree cleanup. `WindowsSandbox::command` remains denied to prevent bypassing that pre-first-instruction boundary.

Job Objects enforce lifetime process/memory/CPU constraints and expose cumulative process-tree CPU accounting. Driver Host serializes operation-level CPU accounting when a per-operation budget is configured so concurrent calls cannot charge each other.

## Network
Ambient network is default-deny. Owner-authorized `network=true` materializes only the `internetClient` network capability and LPAC `registryRead` required for Winsock initialization. Native x64/ARM64 tests prove outbound Internet reachability, offline denial, restart stability, no direct arbitrary host loopback and no filesystem-authority increase. Host-mediated loopback is a separate authority.

A typed Host-tool child gets LPAC `registryRead`, `lpacCom` or `lpacAppExperience` only when its manifest tool contract lists it in `windows_capabilities` (`registry_read`, `lpac_com`, `lpac_app_experience`; Driver Protocol v7 typed Host tools). `registryRead` covers runtimes such as Node that initialize Winsock at startup, and tools that start their own child processes, which Windows does not allow from an LPAC token without it; `lpacCom` covers browser engines that activate system COM servers; `lpacAppExperience` covers tools that open a window, which Windows otherwise ends at startup. Tools that declare none run without them. Child processes run under the token of the tool that started them, so they hold the same capabilities. The declaration never grants network, mounts or child-process creation.

## Interactive evidence
Hosted native CI does not prove physical pixels, foreground input, capture-picker consent, UIPI, UAC secure desktop, mixed DPI/multi-monitor or lock/wake behavior. Those rows require the interactive harness run by hand on an unlocked desktop and remain pending until evidence exists.
