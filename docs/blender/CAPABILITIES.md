# Blender semantic capabilities

The catalog deliberately avoids one tool per Blender property. Broad coverage comes from typed RNA refs plus focused lifecycle overlays. The driver exposes **200 Blender capabilities total**: semantic/introspection/authoring descriptors, 3 geometry questions, 16 fixed professional operations, 17 commands on whole models and movements, and the curated operations, with no name overlap. Most Blender breadth is still behind the generic semantic substrate rather than one tool per RNA property.

## Generic semantic substrate

- `driver.blender.semantic.summary`
- `driver.blender.semantic.types`
- `driver.blender.semantic.type.describe`
- `driver.blender.semantic.rna.describe`
- `driver.blender.semantic.objects`
- `driver.blender.semantic.query`
- `driver.blender.semantic.object.describe`
- `driver.blender.semantic.relations`
- `driver.blender.semantic.property.get/set/reset`
- `driver.blender.semantic.relation.set/link/unlink`
- `driver.blender.semantic.rename`
- `driver.blender.semantic.custom.list/get/set/remove`
- `driver.blender.semantic.object.create`
- `driver.blender.semantic.datablock.create/copy/remove`
- `driver.blender.asset.load`

Refs are generation-bound; semantic mutation rotates the generation and stale refs fail closed.

### Shared data guard

A generic write lands in one persistent datablock, and every Object that uses it sees the change:
setting a color inside the node tree of Material `Wood` recolors every chair that uses `Wood`, and
editing a Mesh shared by three Objects changes all three. `semantic.property.set/reset`,
`semantic.relation.set/link/unlink` and `node.add/remove/link/unlink` therefore find the datablock
the write changes and refuse with `Conflict` when two or more Objects use it, directly or through
other datablocks:

- The owning datablock is the one that Blender stores the written value in, whatever the ref path
  looks like. Embedded data such as a Material's node tree belongs to the Material; a path through
  an Object's `data` writes into the Mesh, not the Object. The bones shown by an Object's pose belong
  to its Armature, and an Object's vertex groups, mesh symmetry options and materials (while the
  slot's `link` is `DATA`) belong to the Object data.
- `semantic.rename`, `semantic.custom.set` and `semantic.custom.remove` are guarded in the same way
  when the ref reaches the shared datablock through another one, such as an Object. Naming or
  labelling the shared datablock by its own ref stays allowed.
- Affected Objects are found through `bpy.data.user_map`, following users until Objects are reached
  (at most 8 levels and 4,096 datablocks; past those bounds the write is refused). Fake users do
  not count.
- Writes owned by an Object (its transform, visibility, modifiers, material slot `link`) are never
  guarded.
- The refusal names up to eight affected Objects, also listed as error `candidates`, and says how to
  proceed. Pass `allow_shared: true` to change all of them deliberately. Effect replays always pass
  it, because they reproduce an exact target state.
- The refusal crosses the driver boundary as typed, bounded data and the host words the message, so
  it reaches the client while other driver error text stays redacted. Nothing was changed, so the
  outcome is known and a session permission stays active.

The guard covers these generic writes. Some commands with one purpose, such as `vertex_group.add`,
`shape_key.add` and `mesh.geometry.replace`, still change shared data without a refusal.

The numbers that hold a mesh or a set of curves together (which corners a face has, which vertices
an edge joins, where each curve starts and of which type it is) are refused by
`semantic.property.set/reset`: Blender does not check them, and a file saved with a wrong one may not
open again. Change geometry with the mesh and curve commands. The attributes `resolution`,
`nurbs_order` and `knots_mode` of hair curves only take numbers that Blender can use, and no other
attribute can be renamed to one of these names. Flags that Blender only uses while it runs are
refused too.

Data linked from another .blend file is never changed, also when the ref starts at a local Object
that uses it.

`driver.blender.semantic.datablock.copy` takes a root datablock ref and a new exact name (existing
names are refused, nothing is suffixed) and returns the copy's ref. The copy starts with no users.
It refuses linked library data, datablocks holding third-party add-on data, and Objects, Scenes and
shape keys. To give one Object its own version of a shared Material:

1. `driver.blender.semantic.datablock.copy` `{ref: <materials/Wood>, name: "Wood.Chair002"}`.
2. `driver.blender.semantic.property.set` on the copy's node socket (reached through
   `semantic.relations` `node_tree` -> `nodes` -> `inputs`), e.g. `default_value` of `Base Color`.
3. `driver.blender.semantic.property.set` `{ref: <objects/Chair.002 material_slots[0]>, property: "link", value: "OBJECT"}`.
4. `driver.blender.semantic.relation.set` `{ref: <the same slot>, property: "material", target_ref: <the copy>}`.

The shared Mesh and the other Objects are left unchanged.

`driver.blender.semantic.relation.single_user` does the same in one call, like Blender's *Make Single
User*. It takes the ref that holds the pointer, the pointer property and a new exact name, copies
the datablock and assigns the copy to that user only:

| To separate | `ref` | `property` |
|---|---|---|
| an Object's Mesh, Light, Text or other data | the Object | `data` |
| the Material of one Object | its material slot | `material` |
| a node group used by several Materials | the group node | `node_tree` |
| an Action used by several Objects | the Object's `animation_data` | `action` |

A material slot of Object data that is shared, or linked from another file, is linked to the Object
first, so that data stays as it is; an animated owner keeps its Action slot. It refuses, with the same `Conflict`, a pointer that
itself lives in shared data, and returns `copied: false` when the datablock already has one user.
This is the only generic way to reassign `Object.data`.

`driver.blender.material.assign` names one Object, so it needs no `allow_shared`: when other Objects
use the Object's data, or that data is linked from another file, the Object's first slot holds the
material itself and the data keeps its own. If shared data has no slot yet, it gains an empty one.

## High-level authoring overlays

- Object/data creation and collection relationships.
- Modifiers and Object/PoseBone constraints.
- Blender 4.5 Action slots/layers/keyframe strips/channelbags/F-Curves.
- F-Curve keyframes and built-in F-Curve modifiers.
- NLA track/strip lifecycle.
- Scene ViewLayers and timeline markers.
- Sequence Editor media/datablock/meta/effect strips and strip modifiers.
- Node graphs, links and NodeTree interface sockets/panels/reparenting.
- Mesh topology, attributes, UV layers, vertex groups and weights.
- Shape keys.
- Curve splines.
- Masks: layers, splines and points.
- Armature bones, Bone Collections and Pose constraints.
- Grease Pencil layers/frames/drawings/strokes.
- Hair Curves add/remove/resize/reorder/type mutation.
- MetaBall elements.
- Movie Tracking objects/tracks/markers.
- Scoped workspace asset loading, and `driver.blender.image.pack` to keep an Image file of the
  workspace (up to 64 MiB, and 512 MiB of pixels) inside the .blend. It refuses files outside the workspace, links, and an
  Image that two or more Objects show unless `allow_shared` is set.
  Both refuse a PNG with more than 16 compressed texts, which Blender would unpack one by one.
- Render settings, still render and scoped .blend open/save.

The original curated scene/object/material/render/file capabilities remain for ergonomic common cases. RNA/operator/add-on introspection remains bounded and read-only; it does not grant generic operator execution.

## Professional operations

Sixteen fixed operations cover the editor actions that Blender only exposes through
context-sensitive operators. Each is one typed capability with bounded arguments; the
agent never names an operator, a mode, a context or a file path.

| Capability | What it does | Risk |
| --- | --- | --- |
| `driver.blender.modifier.apply` | Apply one Object modifier to single-user Mesh data | destructive |
| `driver.blender.mesh.boolean` | Union, difference or intersect with another Mesh Object (EXACT, FAST or MANIFOLD solver); optionally hide the cutter | destructive |
| `driver.blender.mesh.remesh` | Voxel, sharp, smooth or blocks remesh within a bounded grid | destructive |
| `driver.blender.mesh.decimate` | Collapse ratio, un-subdivide or planar dissolve | destructive |
| `driver.blender.mesh.normals.recalculate` | Make face normals consistent, outside or inside | mutating |
| `driver.blender.mesh.shade.set` | Smooth, flat or smooth-by-angle shading | mutating |
| `driver.blender.mesh.merge_by_distance` | Merge vertices closer than a distance | destructive |
| `driver.blender.mesh.triangulate` | Triangulate quads and n-gons | destructive |
| `driver.blender.mesh.separate` | Split into new Objects by loose parts or material | destructive |
| `driver.blender.object.join` | Join Mesh Objects into a target; sources are removed | destructive |
| `driver.blender.object.origin.set` | Origin to geometry median, bounds center or a world point | mutating |
| `driver.blender.object.transform.apply` | Apply location, rotation and/or scale to the data | mutating |
| `driver.blender.object.convert.mesh` | Convert Curve, Text, Surface or modified Mesh to plain Mesh | destructive |
| `driver.blender.uv.unwrap` | Angle based, conformal, minimum stretch or smart project into an existing UV layer | mutating |
| `driver.blender.uv.pack` | Pack UV islands of a UV layer | mutating |
| `driver.blender.bake.texture` | Bake one Cycles pass (optionally selected-to-active from up to 16 sources) into an Image datablock and pack it, replacing its pixels | destructive |

Shared rules:

- Targets must be local (not library-linked), in the active view layer and visible. Join also refuses
  sources that hold third-party add-on data, because joining removes them.
- Geometry edits refuse Mesh data shared by several Objects instead of silently changing every user.
- Inputs are capped at 2,000,000 faces; voxel remesh refuses grids above 2,048 cells per axis; separate
  refuses more than 1,024 resulting Objects; join accepts at most 64 sources; bakes are capped at
  8192 x 8192 pixels and 4,096 samples.
- Selection, active object, Object mode, active UV layer, UV selection sync, 3D cursor, render engine,
  Cycles samples and the active shader node are restored after every call, including on failure.
- Bakes always replace the pixels of the given Image datablock and pack it into the .blend; output paths
  are never accepted.
- Results return refreshed refs plus before/after vertex, edge and face counts where geometry changes.

`crates/driver-blender/tests/operations_oracle.py` verifies every operation against real Blender 4.5 in CI.

## Geometry questions

Three read-only commands answer what counts of vertices and faces cannot. They change nothing in the
file and work inside fixed limits.

- `driver.blender.mesh.audit` lists what is wrong with a base Mesh, in its own units and without
  modifiers: open edges, edges with more than two faces, faces turned against their neighbours or
  looking inward, repeated, bent or empty faces, vertices in the same place, loose edges and vertices,
  and coordinates that are not numbers. Each finding has a count and its first eight elements. For
  every UV layer it reports faces without area, corners outside the unit square and stretched
  triangles.
- `driver.blender.mesh.geometry.read` returns vertices, edges or faces in pages of up to 1,000, in the
  form that `mesh.geometry.replace` accepts.
- `driver.blender.object.distance` measures the gap between the surfaces of two mesh Objects where they
  are placed, with parents and scale. It says if they are `apart`, `touching`, `crossing`
  or one is `inside` the other, and returns the closest points. Surfaces nearer than `tolerance`
  touch. Aligned solids that share space are `crossing` even when their sides are flush. An open
  surface has no inside.

None of them makes Blender work the scene out: a scene can be too heavy for that, and Blender would
close with the unsaved work in it. So `object.distance` refuses an Object with visible modifiers or
shape keys, unless `base_shape: true` asks for the mesh without them, and one that is placed by a
constraint, an animation, a driver or a simulation.

A question ends after about 10 seconds, because everybody else who uses that Blender waits meanwhile.
`mesh.audit` then answers with an error, which can happen near the largest meshes it takes.
Nothing limits how often one agent repeats a heavy question, so the others can keep waiting.

Very dense surfaces can reach the work limit. The answer then has `settled: false`, and
`distance_at_least` and `distance` hold the range that is certain. A relation that is not certain is
`unknown`.

`crates/driver-blender/tests/inspection_oracle.py` checks the answers against shapes whose result is
known, in real Blender.

## Whole models and whole movements

Seventeen commands work on a model or a movement as a whole, where the semantic commands work on one
property, bone or key. With them an agent can make a figure act: bring it in or build it, give it a
skeleton and a face, move it, check the movement, and render it.

| Capability | What it does |
| --- | --- |
| `driver.blender.model.import` | Bring a `.glb`, `.fbx`, `.obj`, `.ply`, `.stl` or `.bvh` of the workspace into a new collection, with its materials, skeletons, weights, shape keys and Actions. Says what came and how large it is |
| `driver.blender.armature.build` | Make a skeleton from a list of up to 1,024 bones |
| `driver.blender.armature.describe` | List bones with their parents and rest pose |
| `driver.blender.armature.bind` | Make up to 64 meshes follow a skeleton, with automatic weights, envelopes or the weights they have. Says how many vertices no bone moves |
| `driver.blender.mesh.materials.set` | Give a mesh its materials, one for each slot |
| `driver.blender.mesh.attribute.write` | Write an attribute of every vertex, edge, face or corner, such as positions, colours or `material_index` |
| `driver.blender.vertex_group.weights.write` | Write the weights of every vertex in up to 1,024 groups |
| `driver.blender.shape_key.write` | Write up to 512 shape keys |
| `driver.blender.mesh.array.read` | Write an attribute, the weights or the shape keys to a new `.npy` file |
| `driver.blender.animation.write` | Write keys for up to 4,096 channels: bones, shape keys, constraint influence, the Object, and its data, such as the lens of a camera |
| `driver.blender.animation.bake` | Turn what constraints, inverse kinematics and parents do into plain keys |
| `driver.blender.animation.retarget` | Make a skeleton move like another with other names, rest pose and size |
| `driver.blender.animation.measure` | For each frame: where bones are, how close two meshes come and if they cross, and how far a mesh is from the floor |
| `driver.blender.simulation.bake` / `.clear` | Keep, or forget, the result of cloth, soft bodies and particles |
| `driver.blender.render.animation` | Render frames as numbered `.png` pictures |
| `driver.blender.render.video` | Join such pictures, and a sound if wanted, into an `.mp4` or `.webm` |

**Many numbers.** The commands that write arrays take up to 50,000 numbers in the call as `values`, or
a NumPy `.npy` file of the workspace as `path`. A file holds plain numbers only, up to 64 million; one
with Python objects is refused. The whole call takes up to 256 KiB, which numbers with many digits fill
well before 50,000 of them.

**Data that Objects share.** `mesh.materials.set`, `mesh.attribute.write`, `vertex_group.weights.write`,
`shape_key.write`, `armature.bind` with new weights, and `animation.write` on shape keys or with
`data: true` change a mesh, a lens or a light. When two or more Objects use it they are refused and name
those Objects, like the semantic writes, unless `allow_shared: true` is passed.

**Time.** Ten of them can take long: the import, `armature.bind`, the two that write weights and shape
keys, `animation.*`, `simulation.bake` and `render.animation`. They run in steps of about a second,
report their progress and stop between two steps when they are cancelled. One that is cancelled, fails
or has no time left (five minutes for a call) puts back what it changed. What Blender does in one piece
cannot be stopped in the middle: reading a file, the weights of one mesh, or one picture. A render
longer than one call keeps its pictures and returns `complete: false` with the `next_frame` to go on
from. `render.video` is one step.

**What is kept.** `animation.write`, `.bake` and `.retarget` put the movement in an Action of its own.
The Action that the Object played before stays in the file, and it can be put back with
`semantic.relation.set` on the Object's `animation_data`, or layered with `nla.track.add` and
`nla.strip.add`. `animation.write` only replaces keys when it is given the Action that the Object plays.
With `keep_outside` the curve also keeps its modifiers, such as a loop, what it does after its last key,
and the handles of the keys that stay. Without it only the new keys remain.

**Files from others.** `model.import` copies the file, alone, to a private folder before it is read.
Pictures that are not inside it, movies and tiled ones included, are left out and counted in
`dropped_textures`. An `.obj` keeps its materials in an `.mtl` beside it, which is not read: the answer
counts those files in `dropped_material_files`, and the materials come with their names only. Use a
`.glb` or an `.fbx` to bring materials. It takes files up to 512 MiB (`.glb`) or 256 MiB, 4 million vertices, 16,384 nodes
with their instances, and 256 pictures. An import that is refused leaves nothing.

`crates/driver-blender/tests/scene_work_oracle.py` checks each command against results that are known,
and `scene_work_calls.py` makes a small figure with nothing but commands, both in real Blender.

### Recipes

- **A hand that holds something for a while.** Add a `CHILD_OF` constraint to the thing with
  `constraint.add`, set its `target` to the skeleton and its `subtarget` to the bone, and key its
  influence with `animation.write`: `channels: [{"constraint": "Held"}]`, `interpolation: "CONSTANT"`.
  For a hand or a foot that has to reach a place, do the same with an `IK` constraint of the pose bone
  (`pose_constraint.add`) and a channel with `bone` and `constraint`. `animation.bake` then turns both
  into plain keys, which a `.glb` needs.
- **A camera.** Create it with `semantic.datablock.create` and `semantic.object.create`, set it as the
  `camera` of the Scene, turn on `use_dof` in its `dof`, and key `lens` and `dof.focus_distance` with
  `data: true`. Lights work the same way.
- **Only the shadow on a clear background.** Set `is_shadow_catcher` on the floor and render with
  Cycles and `transparent: true`.
- **One picture at a frame.** `render.animation` with the same `frame_start` and `frame_end`.
- **Flat shading with an outline, in Cycles.** A material with a `ShaderNodeBsdfToon`, `Smooth` at 0. For
  the outline, a second material and a `SOLIDIFY` modifier with a negative `thickness`, `offset` -1,
  `use_flip_normals` and `material_offset` 1, so that a shell in the second material surrounds the mesh.
  That material mixes black emission with a transparent shader where either `Backfacing` (Geometry) or
  `Is Shadow Ray` (Light Path) is 1. `scene_work_calls.py` has every call. EEVEE can use
  `ShaderNodeShaderToRGB` instead, but it needs a graphics card, which the sandbox does not give.

## Collection GLB export

`driver.blender.export.glb` exports an explicitly named collection of meshes,
armatures and empties to a new `.glb` within the granted workspace. Parents and
armature dependencies must be in the collection. Instancers are rejected because
the native exporter expands them beyond the selected object set and object budget.
Textures outside the workspace are refused, both in materials of the Mesh and in materials that an
Object's slot holds itself.
Animation is enabled by default, with the Actions of Objects and of their shape keys. Each Action
becomes an animation of its own, and every Action of the file has to belong to the collection. Pass
`active_only: true` to export only what each Object plays now, body and face together in one animation;
other Actions may then stay in the file.
The fixed exporter returns SHA-256, byte size and object count; it restores editor
selection and refuses existing outputs. It does not expose generic operators or
exporter scripts. Filesystem confinement has the same trusted-workspace race
boundary as other Blender path APIs. Atomic publication never replaces a target.
The artifact carries `artifact-out:model/3d` for broker-mediated handoff.
