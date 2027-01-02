# Blender semantic completeness

Target runtime: **Blender 5.3** (latest stable). Certified runtimes: **Blender 5.3.1** and **Blender 4.5.17 LTS**, both verified end to end in CI. See [Blender versions](#blender-versions).

Semwright calls the first-party Blender driver semantically complete inside the managed persistent-authoring boundary defined here. Completeness does not mean mirroring every Python method, editor action or context-sensitive operator. It means an agent can discover, address, inspect and mutate the supported Blender authoring model without falling back to pixels, coordinates, arbitrary Python or generic `bpy.ops` invocation.

## Generic RNA substrate

The substrate provides, on every certified runtime:

- allowlisted persistent `bpy.data` roots and generation-bound opaque refs;
- root-type and concrete RNA type discovery/description;
- paged datablock discovery and scalar query pushdown;
- typed property get/set/reset with bounds, enum and finite-number validation;
- pointer/collection traversal plus explicitly classified relation mutation;
- safe pointer set and collection link/unlink where Blender exposes those semantics;
- semantic rename and bounded JSON-compatible custom properties;
- bounded datablock lifecycle for roots with direct Blender APIs;
- a shared data guard: generic content writes refuse a datablock used by two or more Objects unless `allow_shared` is set, and `semantic.datablock.copy` gives one Object its own copy;
- stale-reference rejection after every semantic mutation.

Deep relation traversal means one persistent root can reach subobjects such as mesh vertices, modifiers, constraints, Action/F-Curve data, node sockets, pose bones, Mask points, Sequence strips, tracking markers and other nested RNA state.

## Authoring-domain overlays

| Domain | Status | Primary semantic surface |
| --- | --- | --- |
| Scenes / objects / collections | Managed | roots, typed Object+data creation, relations, rename, create/remove, curated common operations |
| View layers / timeline markers | Managed | add/remove/move ViewLayers and add/remove markers |
| Transforms and ordinary RNA state | Managed | `semantic.property.*` |
| Materials | Managed | material commands + RNA + node-tree traversal |
| Cameras / lights / light probes / worlds | Managed | datablock lifecycle + RNA properties/relations |
| Modifiers | Managed | modifier lifecycle + RNA properties |
| Constraints | Managed | Object and PoseBone constraint lifecycle + RNA properties |
| Layered Actions (Blender 4.4+) | Managed | Action slots, layers, keyframe strips, channelbags and F-Curves |
| F-Curves | Managed | keyframe lifecycle, typed F-Curve modifiers and generic RNA editing |
| NLA | Managed | track/strip lifecycle + RNA |
| Sequence Editor | Managed | editor ensure; scoped media/datablock/meta/effect strips; strip modifiers; removal |
| Node graphs | Managed | type discovery, node/link lifecycle, NodeTree interface sockets/panels/reparenting |
| Mesh topology | Managed | bounded topology read/replace, audit of modeling faults + vertex/edge/polygon refs |
| Mesh attributes / color attributes | Managed | attribute lifecycle + attribute-data refs |
| UV maps | Managed | UV layer lifecycle + UV data refs |
| Shape keys | Managed | shape-key lifecycle + KeyBlock refs |
| Vertex groups / weights | Managed | group lifecycle and bounded membership/weight mutation |
| Curves / splines | Managed | spline lifecycle + point refs/properties |
| Masks | Managed | Mask datablock, layer/spline/point lifecycle + point RNA properties |
| Armatures / bones | Managed | bounded Edit Mode bone lifecycle/parenting, Bone Collections, Pose constraints + RNA |
| Grease Pencil | Managed | legacy/modern persistent roots; layer/frame/drawing/stroke lifecycle + RNA |
| Hair Curves | Managed | curve add/remove/resize/reorder/type mutation + RNA |
| MetaBall | Managed | element lifecycle + RNA |
| Movie Tracking | Managed | tracking-object/track/marker authoring; marker removal; contained-track cleanup via object lifecycle |
| PointCloud and other persistent geometry IDs | Managed state | persistent root + RNA/property/attribute semantics; no generic operator fallback |
| Geometry Nodes | Managed | Nodes modifier + node-group datablock + node/interface semantics |
| Compositor / shader / texture node trees | Managed | node-tree traversal and generic node graph semantics |
| Scoped file-backed assets | Managed | allowlisted image/sound/font/movie/cache/volume loading from workspace |
| Render settings / stills / sequences / video | Managed | curated render commands + nested RNA settings; `render.animation`, `render.video` |
| Whole models (GLB, FBX, OBJ, PLY, STL, BVH) | Managed | `model.import` from workspace files; collection GLB export |
| Skeletons and movements as a whole | Managed | build, describe and bind skeletons; write, bake, retarget and measure movement |
| Mesh data in bulk | Managed | attributes, weights, shape keys and materials of a whole mesh in one call, with `.npy` files |
| Cloth, soft bodies and particles | Managed | modifier/RNA settings; `simulation.bake`, `simulation.clear` |
| Professional modeling / UV / bake actions | Managed | 16 fixed typed operations (modifier apply, boolean, remesh, decimate, normals, shading, merge, triangulate, separate, join, origin, transform apply, convert, UV unwrap/pack, texture bake) |
| Add-ons / operators | Discovery only | bounded introspection; no generic invocation |

## Property classification

Every property in the managed RNA graph is classified as one of:

- `managed`: bounded semantic get/set/reset;
- `read_only`: inspectable but not mutable through the generic codec;
- `relation`: identity-bearing pointer/collection with an explicit mutation classification;
- `runtime_owned`: metadata/back-references/evaluated runtime state;
- `unsupported_by_design`: crosses code, filesystem, network or ambient-authority boundaries.

CI generates `RNA_COVERAGE.json` from each certified Blender runtime. Certification requires, per runtime:

- zero unclassified persistent ID types;
- zero unresolved relation target types;
- only the version-specific roots below unavailable;
- at least 1,000 reachable authoring RNA types;
- no `*_OT_*` operator classes in the reachable authoring graph;
- no Window/Screen/Area/Region/Space/Operator/UI runtime types in that graph;
- a managed root for layered Grease Pencil data, with modern Layer/Frame/Drawing RNA reachable.

| Runtime | Managed roots | Reachable RNA types | Unavailable roots | Layered Grease Pencil root |
|---|---:|---:|---|---|
| Blender 5.3.1 | 34 | 1,392 | `grease_pencils_v3` (renamed) | `grease_pencils` (`GreasePencil`) |
| Blender 4.5.17 LTS | 34 | 1,255 | `annotations` (added in 5.0) | `grease_pencils_v3` (`GreasePencilv3`) |

Counts come from `crates/driver-blender/tools/rna_coverage.py` (December 2026); CI recomputes them on every run. Blender 5 split the old Grease Pencil data in two: layered Grease Pencil moved to `grease_pencils`, and legacy annotation data became the `Annotation` ID under the new `annotations` root. The typed Grease Pencil operations accept the layered root of whichever version is running.

The full matrix is retained as a CI artifact instead of committing tens of thousands of generated property rows to Git.

## Deliberate authority boundary

Semantic completeness does **not** authorize:

- arbitrary Python, `eval`, `exec`, arbitrary imports or shell execution;
- generic `bpy.ops` invocation;
- animation-driver expressions or script-backed relations;
- Blender Text datablocks as executable source;
- arbitrary external-library linking/appending;
- arbitrary filesystem paths or URLs;
- unrestricted add-on execution;
- Window/Screen/Workspace/editor runtime state;
- network access.

Where Blender exposes lifecycle only through context-sensitive operators and no dedicated context-safe wrapper exists, that lifecycle remains outside the generic semantic substrate rather than becoming an escape hatch. The bounded armature Edit Mode transaction is an explicit reviewed exception: the operator and transition are fixed internally and are not agent-selectable.

The professional operations in `crates/driver-blender/src/operations.py` are a second reviewed exception of the same kind. Each capability maps to one fixed Blender operator or data API call; operator identifiers, modes, context, output targets and every argument outside the typed schema are fixed internally, and the driver's catalog test rejects any operator call in that file outside the reviewed list. Context-free data APIs (bmesh, Mesh methods, modifiers) are used wherever Blender offers them.

## Blender versions

Blender 5 is the official target. The driver certifies two release series and still runs on others:

| Blender | Status | What happens |
|---|---|---|
| 5.3.x | Certified | Full operation set, verified in CI. |
| 4.5.x LTS | Certified | Full operation set, verified in CI. |
| 4.2 or newer, other series (for example 5.2, or 6.x when it ships) | Compatibility mode | The driver starts, probes the APIs each operation family needs and turns off only the families this Blender lacks. Reports state the version and that it is not certified. |
| Older than 4.2 | Refused | The driver does not start and names the certified versions. |

The probe (`features()` in `src/bridge.py`) checks layered Actions, layered Grease Pencil, the strip-based Sequencer, hair Curves, bone collections, node tree interfaces and the bundled glTF exporter. A disabled family answers `Unsupported` with the missing API and the certified versions. `driver.blender.introspect.summary` and the driver health report include the running version, whether it is certified and the disabled features. On an uncertified version, any failure that could come from Blender itself names that version, so a version problem is never reported as an ordinary failure. Risky operations keep the same approval rules on every version.

Where the evidence comes from: the semantic, adoption and professional operations oracles run on both certified series in `blender-semantic.yml`. The sandboxed driver runs on Linux, and on Windows inside the Driver Host AppContainer; the Windows sandbox evidence (`blender-windows-render.yml`) covers Blender 5.3.1 and 4.5.17, with one session that creates an object, renders with Cycles, loads an image and saves. macOS runs of the certified series, and the other Windows runs, come from the add-on bridge. The authoring, adversarial lab, Tideling and effects lanes still pin Blender 4.5.14 and have no Blender 5 evidence yet.

Version differences the shared code handles:

- EEVEE is `BLENDER_EEVEE_NEXT` in 4.2 to 4.5 and `BLENDER_EEVEE` in 5.x. `blender.render.settings` accepts either name and applies the one the running Blender registers.
- `Material.use_nodes` and `World.use_nodes` are deprecated in 5.x (removal planned for 6.0) because node trees are always on. The code reads and writes the flag only where it still exists and is not deprecated.
- Layered Grease Pencil lives in `grease_pencils_v3` on 4.x and in `grease_pencils` on 5.x (see the RNA coverage table).
