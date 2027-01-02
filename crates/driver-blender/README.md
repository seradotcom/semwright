# Semwright Blender deep driver

This first-party driver runs a private Blender process inside the Semwright DriverProvider sandbox.
It is separate from the interactive `blender.*` add-on backend: the existing add-on remains useful
for an already-open user session, while this driver provides a disposable, reproducible,
policy-scoped Blender runtime for agents and CI.

## Control surface

The driver reuses the existing curated Blender operations under the `driver.blender.*` namespace:

- scene inspection;
- object list/get/create/delete/transform;
- collection list/create/link;
- material list/create/assign;
- typed, collection-scoped GLB export;
- render settings, PNG render, picture sequences and video;
- scoped `.blend` open/save;
- the broader bounded semantic RNA authoring surface documented by the capability catalog.

It also exposes bounded read-only introspection:

- `driver.blender.introspect.summary`
- `driver.blender.introspect.operators`
- `driver.blender.introspect.operator.describe`
- `driver.blender.introspect.types`
- `driver.blender.introspect.addons`

`driver.blender.semantic.state` returns a portable snapshot of the open file for comparing two
states by effect. Every persistent datablock is identified by root and name (never by a
generation-bound ref) and carries three SHA-256 digests:

- `values`: generically managed scalar properties, the values `semantic.property.set` accepts;
- `relations`: top-level pointers and collections whose targets are persistent datablocks;
- `content`: everything else reachable through bounded RNA traversal, including mesh geometry
  and embedded node trees, which have no generic typed mutation.

Up to eight datablocks per call can be requested in `detail` to obtain their property values,
relation targets (with writability) and per-property content digests. Read-only and runtime-only
fields are excluded because they are derived or differ between a file and its reload.
`complete: false` means a traversal budget was reached and the snapshot cannot prove the absence
of a change.

`driver.blender.adoption.scan` maps the open file for teams adopting Semwright on an existing
project: typed datablocks and controls, datablocks that also hold add-on data, drivers or script
nodes, Python texts and protected linked data. It changes nothing. See `docs/adoption.md`.

`driver.blender.effect.plan` and `driver.blender.effect.apply` build on the snapshot to review a
change by its effect. `plan` takes two workspace files, a base and a target produced elsewhere
(for example by a script run against a copy), and replays the difference on an unsaved copy of the
base using only typed semantic mutations: datablock and object creation, property and pointer
sets, collection link/unlink and datablock removal. It repeats until the replay stops changing and
reports the typed changes, what remains opaque (geometry, node trees, modifiers, custom
properties, text datablocks, read-only relations, rejected values), and digests of the replayed
and target states. A snapshot that could not read everything (a failed read, a value it cannot
represent, a traversal budget, a data root it does not read) is incomplete, and the plan then
carries a `coverage` entry whose sections name each gap and where it is, up to 16. Text
datablocks are compared by content only and never become typed changes. Every plan also lists
in `not_observed` the data no snapshot reads by design (image pixels and previews, runtime-only
images, linked data, derived values, unauthored runtime flags and storage layout, user interface
layout, and read-only values other than packed file bytes), so a fully typed plan is not proof
that nothing else changed. Vertex group weights and the bytes of packed files are compared as
content. It
replaces the session's open document and never writes a file (`mutating`).

`apply` opens a workspace file, checks that it reads as the plan's `base_state`, performs the
typed changes, and compares the result with the plan's `replay_state` before saving. A different
base or a change that no longer applies is a `Conflict` and nothing is saved; a file the snapshot
cannot read completely is refused with `ResourceExhausted`, naming the first gap, since its digest
would cover only part of it; a digest mismatch returns `verified: false` without saving. After saving, the file is
reopened and `persisted` reports whether the saved state still matches (`destructive`). When it
does not, `changed_on_save` names the datablocks that read differently: Blender itself can change
a file as it saves and loads it, for example by filling in settings an older file lacked.

RNA and operator metadata are data for discovery. **There is no generic operator invoke, Python
`exec`/`eval`, shell command, or user-site import surface.**

Common editor actions that Blender only offers as context-sensitive operators (modifier apply,
booleans, remesh, decimate, normals, shading, merge by distance, triangulate, separate, join,
origin, transform apply, convert to mesh, UV unwrap/pack and texture bake) are exposed as 16 fixed,
typed operations. Each one is reviewed individually in `src/operations.py`; the agent never picks
the operator, its context or an output path. See `docs/blender/CAPABILITIES.md`.

Seventeen commands work on whole models and whole movements: import a model, build and bind a skeleton,
write weights, shape keys, attributes and keys in bulk, bake, retarget and measure a movement, keep a
simulation, and render a sequence or a video. They live in `src/model_import.py`, `src/arrays.py`,
`src/animation.py` and `src/film.py`, and their schemas in `src/scene_work.rs`. Those that take long are
Python generators that `src/jobs.py` runs one step at a time, so that the driver reports progress and can
stop them. See "Whole models and whole movements" in `docs/blender/CAPABILITIES.md`.

`driver.blender.semantic.outside` says what a change would reach outside some collections without
making it. The broker uses it for tasks that were given a part of the file; see "Giving a task part
of a document" in `docs/permissions.md`. It lives in `src/parts.py`. A new command that changes
something without taking a reference has to be added there, or the owner is asked every time.

`driver.blender.file.still_opens` says whether a file would still open after a save over it, without
saving. The bridge writes a copy to its private folder and answers that it needs a second Blender;
the session runner starts one with the same limits, which runs `src/opens_again.py` on the copy and,
if that fails, on the file it would replace. It plays only the scenes that can have changed:
`src/parts.py` keeps them from what each change was said to reach, and a change that nobody asked
about counts for all of them. `src/still_opens.py` decides what to try and what the results mean.
The broker asks this before a task that was given a part of the file saves over it.

## Typed GLB handoff

`driver.blender.export.glb` is the supported game-asset handoff primitive. It exports exactly one
named collection to one new self-contained glTF 2.0 binary artifact below the owner-granted
workspace.

Example input:

```json
{
  "collection": "Fish_Player_Juvenile",
  "path": "exports/fish-player-juvenile.glb",
  "animations": true
}
```

The command:

- accepts only a named collection;
- requires 1–2048 collection objects;
- accepts meshes, armatures and empties;
- rejects parents or armature dependencies outside the collection;
- rejects non-object-mode export;
- never overwrites an existing destination;
- publishes from a private temporary file with a no-clobber hard-link step;
- emits GLB 2.0 only, with cameras/lights/Draco disabled;
- restores the previous Blender selection and active object;
- validates the GLB header and bounded artifact size;
- returns the relative path, SHA-256, byte size and exported object count;
- with `active_only`, exports only what each Object plays now, joined into one animation.

The exported capability is tagged `artifact-out:model/3d`, so downstream orchestration can treat
the result as a typed 3D-model handoff without granting generic Blender operator execution.

## Blender runtime authority

`semwright blender connect <folder>` sets up all of this section and the next one; see
[Connect a folder](../../docs/blender.md#connect-a-folder). Read on to configure the driver by hand.

The deep driver no longer discovers Blender from `/usr/bin`, `/usr/local/bin` or ambient
`PATH`. The owner must explicitly grant the supported Blender runtime:

1. a read-only `blender-runtime` mount containing a portable Blender directory (certified: 5.3.x
   and 4.5.x LTS; see `docs/blender/SEMANTIC_COMPLETENESS.md` for other versions); and
2. a `blender-executable` tool grant for that runtime's exact `blender` executable, pinned by
   SHA-256 and materialized by Driver Host as `/plugin/tools/blender`.

The session runner verifies that the portable runtime contains `lib` and exactly one `MAJOR.MINOR`
resource directory (for example `5.3`) with its `scripts`, `extensions`, `datafiles` and `python`
subdirectories, and configures Blender's system-resource environment to those read-only paths. The
driver then reads the version Blender reports: 5.3.x and 4.5.x run as certified, other versions from
4.2 on run in compatibility mode with probed operation families, and older versions are refused.

See `driver.manifest.example.json` for the manifest side. The daemon policy must map both logical
roots to the same owner-approved portable installation, for example:

```toml
[[policy.filesystem]]
name = "blender-runtime"
path = "/home/user/.local/opt/blender-5.3.1"
read = true
write = false

[[policy.filesystem]]
name = "blender-executable"
path = "/home/user/.local/opt/blender-5.3.1/blender"
read = true
write = false
```

The executable file may live inside the runtime directory. Driver Host treats the file-backed tool
authority separately from generic directory-backed filesystem/artifact providers.

## Windows

On Windows the driver, the session runner and Blender run inside the Driver Host AppContainer and
Job Object. The setup differs from Linux in these points:

1. Unpack the official Blender ZIP release into a folder of its own. The `blender-runtime` mount
   points to that folder and needs `"execute": true` as well as `"read_only": true`, because
   Blender loads its DLLs and its Python from there.
2. The `blender-executable` tool is `blender.exe` in that same folder. The runner refuses to start
   when it is not byte for byte the file that was pinned.
3. Only your account may have access to the Blender folder and to the two Semwright executables.
   Driver Host refuses a tool that another account could change. In PowerShell:

   ```powershell
   icacls "D:\Apps\blender-5.3.1" /inheritance:r /grant:r "${env:USERDOMAIN}\${env:USERNAME}:(OI)(CI)(F)"
   icacls "D:\Apps\semwright\semwright-blender-driver.exe" /inheritance:r /grant:r "${env:USERDOMAIN}\${env:USERNAME}:(F)"
   icacls "D:\Apps\semwright\semwright-blender-session-runner.exe" /inheritance:r /grant:r "${env:USERDOMAIN}\${env:USERNAME}:(F)"
   ```

4. The `blender-session-runner` tool entry declares `"windows_lpac": ["registry_read"]`; see
   [runtime tools](../../docs/runtime-tools.md). Blender works without `com_activation`, and it
   opens files from other people, so do not declare it.
5. The `scratch` and `font-config` mounts are ordinary folders of yours. `font-config` can be empty.

The first command of a session waits up to 60 seconds for Blender to start, on top of the time the
command itself has. Windows checks every file of the release the first time, so that start is the
slowest. If Blender does not start, the reason is in `.semwright-native-failures` inside the
workspace.

`blender-windows-render.yml` runs this setup, and then `semwright blender connect`, with Blender
5.3.1 and 4.5.17.

## How long Blender stays open

Each client gets its own Blender, up to 16 at once. It stays open, with the changes that are not
saved yet, until that client ends, asks to close it, or sends nothing for seven days. A client that
stops without a word, such as after a crash, keeps it for 30 more minutes. A command that is
cancelled or takes too long does not close it: Blender finishes that command first, and the next one
waits. If Blender still does not answer after five minutes, it is closed.

Commands that change something run one at a time, so a long render makes the other clients wait.

### Copies of unsaved work

When Blender closes because its client ended, or after seven quiet days, and the scene has changes
that nobody saved, Semwright first saves a copy of it in the `semwright-recovery` folder of the
workspace, such as `semwright-recovery/scene-20261222-193005Z-4f1c.blend`. The file you were working
on is never touched. The next `driver.blender.file.open` of a file with that name returns the newest
copy as `recovery_copy` when it is newer than the file, and `driver.blender.introspect.summary` lists
the last five as `recovery_copies`. What a plan replays, or a composition that went to its own file, is
not unsaved work.

Semwright never deletes a copy: remove the ones you do not need. Once the folder holds 2 GiB, no more
copies are written until you do, and the summary says so in `recovery_full`. The folder tells Git to
ignore the copies and Godot not to import them. A copy has no record of its own in the audit log.

A command that makes a new file (a copy, a render or an export) is refused while the disk has less
than 2 GB free, so that one task cannot fill it. That space is kept for saves over a file that exists
and for these copies.

There is no copy when Blender crashes, when it does not answer for five minutes, when the client asks
to close it, when it is still working ten seconds after the owner stopped all work, when the copy
cannot be written, or when the broker or the computer stops first. Save important work as you go.

## Isolation

The DriverProvider pins the Rust driver ELF by SHA-256 and launches it through Bubblewrap plus
Landlock. The Blender executable is separately digest-attested as an owner-pinned sealed tool.
The driver starts Blender with `--background --factory-startup --disable-autoexec`, a private
temporary user/runtime directory and a single writable owner-granted workspace. Network access is
disabled. The live targets are Blender 5.3.1 and Blender 4.5.17 LTS.

The driver requires read-only access to `/etc/fonts`, the read-only portable Blender runtime and a
writable `workspace` grant. Blender itself remains a large native application; the sandbox reduces
authority but is not a claim that Blender or third-party add-ons are memory-safe.

## Verification

The native GitHub Actions jobs download Blender 5.3.1 and 4.5.17 LTS from blender.org, verify the published
archive SHA-256, and then exercise the same portable-runtime/sealed-tool architecture expected in
production. Each job is expected to run:

1. the pinned Blender RNA coverage inventory;
2. the real typed GLB adapter contract, including path/overwrite/dependency denials;
3. a scoped Bubblewrap preflight with Blender mounted only as `/workspace/blender-runtime` plus
   `/plugin/tools/blender`;
4. a DriverProvider integration inside the production sandbox;
5. RNA/operator/add-on and semantic authoring coverage;
6. object/material mutation;
7. a real collection-scoped GLB export with SHA-256 verification and a no-overwrite probe;
8. a 64×64 CPU Cycles render;
9. a real `.blend` save;
10. a full CLI → daemon → broker → DriverProvider → Blender smoke path including GLB export;
11. the existing interactive add-on path under Xvfb as a separate compatibility surface.

Mocked add-on tests remain useful regression coverage but are not used as evidence for this live
driver.

## Cycles GPU sessions

`driver.blender.render.settings` accepts the finite process-local compute selector
documented in `../../adapters/blender/README.md`. For a production GPU session,
request `{"engine":"CYCLES","device":"GPU","backend":"CUDA"}` explicitly and
verify its returned device identities. `AUTO` permits an explicit CPU fallback;
it is unsuitable when GPU usage must be guaranteed.

GPU authority is disabled by default and belongs to the Host-owned Blender
session-runner tool. The owner must enable `driver_nvidia_gpu` in the daemon,
`nvidia_gpu` in the driver manifest, and `nvidia_gpu` on the
`blender-session-runner` tool contract. The Rust driver itself receives no GPU
device nodes. Network, filesystem grants, sealed executables and resource limits
remain independently enforced.

The runner starts every Blender session from factory settings. Compute selection
must therefore be repeated after each native session reopen. No user preferences
file is read or written, and persistent semantic authoring does not gain a general
preferences interface. GPU and CPU may produce numerical pixel differences;
benchmark a representative shot with unchanged cameras, lighting, samples,
denoising and bounce settings before adopting a new execution revision. A typed
device-selection response proves enumeration and enabled settings; an actual
native render and its receipt are still required to prove GPU execution.

The Linux compute grant currently selects `/dev/nvidia0`, `nvidiactl`, and
`nvidia-uvm`, plus `nvidia-uvm-tools` when present. Host verification requires
root-owned character devices and refuses symlinks. Other GPU vendors, additional
GPU indices, and non-Linux platforms are unsupported by this grant.

For CUDA workloads that exceed the ordinary 4 GiB address-space limit, the owner
may add a `resources` object to the `blender-session-runner` tool contract. It
must match every enclosing driver resource except `address_space_bytes`, which
may be at most `8589934592` (8 GiB). The driver keeps its original limits; CPU
tools, network access, process counts and other limits receive no expansion.
The GPU override requires `operation_cpu_seconds = 0`.

The runner sets process-local `MALLOC_CONF=narenas:4,retain:false` for Blender's
allocator and confines GPU caches to its private session. It passes an immutable
Host policy to the fixed native helper, which applies Landlock before Blender
starts. NVIDIA thread naming needs write/truncate access under this native
process's own `/proc/<pid>/task` subtree; this also covers other own-thread
metadata subject to kernel permissions. It grants no other PID tree or proc
driver-state writes.

Native transport failures retain at most 8 KiB of log tail in a private local
`.semwright-native-failures` directory before deleting session scratch. Public
errors expose only the validated failure phase, exit status, byte count and
digest; they remain uncertain and carry no raw log text or local path.
