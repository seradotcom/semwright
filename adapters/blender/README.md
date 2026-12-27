# Blender adapter

This is the add-on for the Blender you already have. To install and use it, follow
[Blender: first task](../../docs/blender.md), which works on Windows, macOS and Linux.

The add-on receives allowlisted typed operations on a loopback port, where both sides prove a private
token, or on Linux over a private user-owned Unix socket.
A main-thread timer drains a bounded queue; socket threads never call bpy. The Rust client
is a broker backend. No arbitrary `python.exec`, `eval`, expression, shell or remote TCP
interface exists.

Operations cover status/scene inspection, object listing/get/create/delete/transform,
collections, materials, render settings, render and scoped open/save. Consult
`../../schemas/commands.json` or `semwright commands search blender` for exact names.
Only allowlisted primitive kinds and constrained numeric/path inputs are accepted.
Duplicate/non-finite JSON, oversized frames and unknown command fields are rejected.

## Manual setup on Linux

`semwright blender install-addon`, `setup` and `launch` do this for you. By hand:

Choose a **private, canonical, trusted workspace**, not your whole home directory. Start
Blender from the same graphical login with:

```sh
export SEMWRIGHT_BLENDER_WORKSPACE=/home/YOUR_USER/projects/blender-fixture
blender
```

`XDG_RUNTIME_DIR` must already be provided by your login. Do not use `sudo`, a guessed
another-user runtime, or an untrusted shared workspace. Package the `semwright_blender/`
folder into an add-on ZIP for your Blender version, install through Blender preferences,
and explicitly enable it. Packaging uses the legacy add-on registration path.

The Unix socket is `$XDG_RUNTIME_DIR/semwright-blender/bridge.sock`. A custom socket
is configured by top-level `blender_socket` in the broker's owner TOML. Allow
`blender.observe` separately from `blender.modify`. Deletion/open/save/render may require
additional capability or sensitive-action confirmation according to their descriptors.

```sh
semwright execute blender.status
semwright execute blender.scene.inspect
semwright execute blender.object.create --args-json '{"name":"FixtureCube","primitive":"cube"}'
```

## Path and privilege limitations

Paths are relative to the add-on's configured workspace, with traversal, symlink, hardlink
and suffix checks. `.blend` loading disables auto-run scripts, and saving is performed as
a copy. Nevertheless bpy opens paths, not broker-provided directory FDs; malicious concurrent
filesystem changes can race validation. Existing Blender has the interactive user's
privileges. This is **not** a sandbox for untrusted `.blend` files or plugins. Test only
trusted fixtures in a disposable account. Render duration may leave an uncertain timeout;
inspect the scene/output before retrying.

## Evidence and removal

The Python suite exercises framing, validation, queue handling and operations against mocked
bpy objects. CI also runs the full first task on real Blender 5.3 and 4.5 LTS, on Linux, macOS and
Windows. Disable the add-on in preferences before uninstalling its folder;
its unregister handler stops the host and removes its endpoint. Keep project files. Never
remove a live socket owned by an unrelated process to force startup.

## Finite Cycles compute selection

`blender.render.settings` and the deep-driver equivalent
`driver.blender.render.settings` accept `device` (`CPU`, `GPU`, `BOTH`, `AUTO`) and
`backend` (`AUTO`, `CUDA`, `OPTIX`). Omitting both preserves the current selection.
Supplying only `backend` requests GPU explicitly. CPU requires backend `AUTO`.
Device selection is supported only for Cycles.

Explicit `GPU` and `BOTH` report `Unsupported` when the requested GPU backend has no
compatible device. They do not fall back to CPU. `AUTO` tries CUDA, then OptiX,
and may select CPU with an explicit `fallback` reason. An explicit backend is
never replaced by another backend. `BOTH` enables CPU and GPU; measure it against
GPU alone before choosing it for production.

The result reports the selected device, actual backend and exact enabled device
names, types and IDs. At most 64 devices with names/IDs of at most 256 characters
are accepted; identities are never silently truncated. A GPU selection verifies
the backend and enabled flags by reading them back. These settings affect only
the current Blender process and never save global preferences. No general
preferences or Python execution interface is added.

```json
{"engine":"CYCLES","device":"GPU","backend":"CUDA"}
```

The sandboxed deep driver additionally requires owner-approved GPU authority in
its daemon, manifest and session-runner tool contract. Host hardware detection or
mocked adapter tests alone do not certify native GPU rendering.
