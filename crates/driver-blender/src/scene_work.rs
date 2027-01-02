//! Commands on whole models and whole movements. Those that can take long run one step at a time,
//! so that they report how far they are and stop in between; see `jobs.py`.
use super::{MAX_COMMAND_MS, allow_shared_schema, semantic_descriptor, semantic_ref_schema};
use async_trait::async_trait;
use semwright_driver_sdk::{Capability, DriverExecutionContext, artifact_output_tag};
use semwright_types::{Error, ErrorCode, Idempotency, JobProgress, Result, Risk};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const JOB_START: &str = "driver.blender._job.start";
const JOB_STEP: &str = "driver.blender._job.step";
const JOB_STOP: &str = "driver.blender._job.stop";
/// What stays free at the end of a command: to put back what it changed, and for the answer.
const RESERVE: Duration = Duration::from_secs(12);
/// The commands that run one step at a time.
const STEPPED: [&str; 10] = [
    "driver.blender.model.import",
    "driver.blender.armature.bind",
    "driver.blender.vertex_group.weights.write",
    "driver.blender.shape_key.write",
    "driver.blender.animation.write",
    "driver.blender.animation.bake",
    "driver.blender.animation.retarget",
    "driver.blender.animation.measure",
    "driver.blender.simulation.bake",
    "driver.blender.render.animation",
];

pub(super) fn is_stepped(command: &str) -> bool {
    STEPPED.contains(&command)
}

/// What a command that runs in steps needs from the session.
#[async_trait]
pub(super) trait Steps: Sync {
    fn check_cancelled(&self) -> Result<()>;
    fn report(&self, done: u64, total: u64);
    async fn ask(&self, command: &str, args: Value, limit: Duration) -> Result<Value>;
}

#[async_trait]
impl Steps for super::EffectSession<'_> {
    fn check_cancelled(&self) -> Result<()> {
        self.context.check_cancelled()
    }

    fn report(&self, done: u64, total: u64) {
        report(self.context, done, total);
    }

    async fn ask(&self, command: &str, args: Value, limit: Duration) -> Result<Value> {
        let limit = u64::try_from(limit.as_millis()).unwrap_or(MAX_COMMAND_MS);
        super::BlenderDriver::exchange(self.context, self.session, command, args, limit).await
    }
}

/// Progress is a courtesy: a Host that does not take it does not stop the work.
fn report(context: &DriverExecutionContext, done: u64, total: u64) {
    let _ = context.report_progress(
        JobProgress {
            completed: done.min(total),
            total: Some(total),
            message: None,
        },
        vec![],
    );
}

/// Run one command to its end. `until` is when its caller stops waiting.
///
/// A cancelled call may not ask for anything more, so nothing tells Blender to stop. It works only
/// while it is asked for the next step, and it puts everything back before the next command.
pub(super) async fn run(
    steps: &impl Steps,
    command: &str,
    args: Value,
    until: Instant,
) -> Result<Value> {
    let left = || {
        until
            .saturating_duration_since(Instant::now())
            .saturating_sub(RESERVE)
    };
    let mut reply = steps
        .ask(
            JOB_START,
            json!({"command":command,"args":args,"seconds":left().as_secs_f64()}),
            left() + RESERVE / 2,
        )
        .await?;
    loop {
        if let Some(result) = reply.get_mut("result") {
            return Ok(result.take());
        }
        let (Some(job), Some(done), Some(total)) = (
            reply["job"].as_str().map(str::to_owned),
            reply["done"].as_u64(),
            reply["total"].as_u64().filter(|total| *total > 0),
        ) else {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Blender step exceeds its fixed schema",
            ));
        };
        steps.report(done, total);
        steps.check_cancelled()?;
        if left().is_zero() {
            steps.ask(JOB_STOP, json!({}), RESERVE / 2).await?;
            return Err(Error::new(
                ErrorCode::Timeout,
                "The command did not finish in time and left nothing changed. Ask for less at once: fewer frames, Objects or names",
            ));
        }
        reply = steps
            .ask(JOB_STEP, json!({"job":job}), left() + RESERVE / 2)
            .await?;
    }
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

/// The answer of a command that changes the document.
fn changed(mut properties: Value, required: &[&str]) -> Value {
    if let Some(all) = properties.as_object_mut() {
        all.insert("changed".into(), json!({"const":true}));
        all.insert("generation".into(), count());
    }
    let mut needed = required.to_vec();
    needed.extend(["changed", "generation"]);
    object(properties, &needed)
}

fn count() -> Value {
    json!({"type":"integer","minimum":0})
}

fn number() -> Value {
    json!({"type":"number"})
}

fn flag() -> Value {
    json!({"type":"boolean"})
}

fn text(maximum: u32) -> Value {
    json!({"type":"string","minLength":1,"maxLength":maximum})
}

fn label() -> Value {
    json!({"type":"string","maxLength":256})
}

fn list(item: &Value, minimum: u32, maximum: u32) -> Value {
    json!({"type":"array","minItems":minimum,"maxItems":maximum,"items":item})
}

fn vector() -> Value {
    list(&number(), 3, 3)
}

fn names(maximum: u32) -> Value {
    json!({"type":"array","minItems":1,"maxItems":maximum,"uniqueItems":true,"items":text(63)})
}

fn refs() -> Value {
    json!({"type":"array","minItems":1,"maxItems":64,"uniqueItems":true,"items":semantic_ref_schema()})
}

fn frame() -> Value {
    json!({"type":"integer","minimum":-1_000_000,"maximum":1_000_000})
}

fn step() -> Value {
    json!({"type":"integer","minimum":1,"maximum":1_000_000,"description":"Every how many frames. 1 when left out"})
}

fn array_path() -> Value {
    json!({"type":"string","minLength":1,"maxLength":4096,"description":"A NumPy .npy file in the workspace, for many numbers. Give this or values"})
}

fn inline_values(shape: &str) -> Value {
    json!({"type":"array","minItems":1,"maxItems":50_000,"description":format!("The numbers themselves, when they are few: {shape}. The whole call takes up to 256 KiB, which long numbers fill well before 50,000")})
}

/// Exactly one of `path` and `values`.
fn one_source(mut schema: Value) -> Value {
    schema["oneOf"] = json!([{"required":["path"]},{"required":["values"]}]);
    schema
}

/// The answer of everything that writes an Action.
fn movement(extra: Value, required: &[&str]) -> Value {
    let mut all = json!({
        "ref":semantic_ref_schema(),"action":label(),"action_ref":semantic_ref_schema(),"created":flag(),
        "channels":count(),"frames":count(),"keys":count(),"frame_start":number(),"frame_end":number()
    });
    if let (Some(all), Some(extra)) = (all.as_object_mut(), extra.as_object()) {
        all.extend(extra.clone());
    }
    let mut needed = vec![
        "ref",
        "action",
        "action_ref",
        "created",
        "channels",
        "frames",
        "keys",
        "frame_start",
        "frame_end",
    ];
    needed.extend_from_slice(required);
    changed(all, &needed)
}

struct Row {
    name: &'static str,
    description: &'static str,
    input: Value,
    output: Value,
    risk: Risk,
    idempotency: Idempotency,
    seconds: u64,
    artifact: Option<&'static str>,
}

pub(super) fn capabilities() -> Result<Vec<Capability>> {
    let mut rows = models();
    rows.extend(skeletons());
    rows.extend(arrays());
    rows.extend(movements());
    rows.extend(simulations());
    rows.extend(films());
    rows.into_iter()
        .map(|row| {
            let mut value = semantic_descriptor(
                row.name,
                row.description,
                row.input,
                row.output,
                row.risk,
                row.idempotency,
            );
            value.descriptor.timeout_ms = row.seconds * 1000;
            if let Some(kind) = row.artifact {
                value.tags.push(artifact_output_tag(kind)?);
            }
            Ok(value)
        })
        .collect()
}

fn models() -> Vec<Row> {
    let counts = [
        "objects",
        "meshes",
        "vertices",
        "faces",
        "materials",
        "images",
        "armatures",
        "bones",
        "shape_keys",
        "actions",
        "cameras",
        "lights",
    ];
    let counted: serde_json::Map<String, Value> = counts
        .iter()
        .map(|name| ((*name).to_owned(), count()))
        .collect();
    vec![Row {
        name: "driver.blender.model.import",
        description: "Bring a whole model or a recorded movement from a .glb, .fbx, .obj, .ply, .stl or .bvh of the workspace into a new collection: meshes, materials, skeletons with their weights, shape keys and Actions. Says what came, its size in meters with Z up, and the references to work on it. Pictures and materials outside the file, such as the .mtl of an .obj, are left out",
        input: object(
            json!({
                "path":text(4096),
                "collection":{"type":"string","minLength":1,"maxLength":63,"description":"The name of the new collection"},
                "scale":{"type":"number","minimum":0.0001,"maximum":10000,"description":"For a file in other units, such as 0.01 for centimeters. Not for .glb, which is always in meters"}
            }),
            &["path", "collection"],
        ),
        output: changed(
            json!({
                "collection":label(),"collection_ref":semantic_ref_schema(),
                "objects":list(&object(json!({"name":label(),"type":label(),"parent":{"type":["string","null"],"maxLength":256},"ref":semantic_ref_schema()}), &["name","type","parent","ref"]), 0, 128),
                "actions":list(&object(json!({"name":label(),"frame_start":number(),"frame_end":number(),"ref":semantic_ref_schema()}), &["name","frame_start","frame_end","ref"]), 0, 128),
                "truncated":flag(),
                "counts":object(Value::Object(counted), &counts),
                "bounds":{"anyOf":[{"type":"null"},object(json!({"min":vector(),"max":vector()}), &["min","max"])]},
                "path":text(4096),"format":{"enum":["glb","fbx","obj","ply","stl","bvh"]},"bytes":count(),
                "sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"},"dropped_textures":count(),
                "dropped_material_files":{"type":"integer","minimum":0,"description":"How many .mtl files an .obj asks for. They are not read, so its materials come with their names only"}
            }),
            &[
                "collection",
                "collection_ref",
                "objects",
                "actions",
                "truncated",
                "counts",
                "bounds",
                "path",
                "format",
                "bytes",
                "sha256",
                "dropped_textures",
                "dropped_material_files",
            ],
        ),
        risk: Risk::MutatingReversible,
        idempotency: Idempotency::NonIdempotent,
        seconds: 300,
        artifact: None,
    }]
}

fn skeletons() -> Vec<Row> {
    let bone = object(
        json!({
            "name":text(63),"head":vector(),"tail":vector(),
            "parent":{"type":"string","minLength":1,"maxLength":63,"description":"A bone earlier in the list"},
            "roll":{"type":"number","minimum":-1000,"maximum":1000,"description":"Radians"},
            "connected":{"type":"boolean","description":"Starts where its parent ends and stays there"},
            "deform":{"type":"boolean","description":"Moves the mesh. true when left out"}
        }),
        &["name", "head", "tail"],
    );
    let described = object(
        json!({
            "name":label(),"parent":{"type":["string","null"],"maxLength":256},"head":vector(),"tail":vector(),
            "deform":flag(),"connected":flag(),"rotation_mode":label(),"rest":list(&number(), 16, 16)
        }),
        &[
            "name",
            "parent",
            "head",
            "tail",
            "deform",
            "connected",
            "rotation_mode",
            "rest",
        ],
    );
    let bound = object(
        json!({
            "name":label(),"ref":semantic_ref_schema(),"vertices":count(),"without_weight":{"type":["integer","null"],"minimum":0},
            "examples":list(&count(), 0, 16)
        }),
        &["name", "ref", "vertices", "without_weight", "examples"],
    );
    vec![
        Row {
            name: "driver.blender.armature.build",
            description: "Make a skeleton from a list of bones, each after its parent, with heads and tails in the space of the new Object",
            input: object(
                json!({"name":text(63),"bones":list(&bone, 1, 1024),"collection":text(63)}),
                &["name", "bones"],
            ),
            output: changed(
                json!({"ref":semantic_ref_schema(),"data_ref":semantic_ref_schema(),"bones":count()}),
                &["ref", "data_ref", "bones"],
            ),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::NonIdempotent,
            seconds: 30,
            artifact: None,
        },
        Row {
            name: "driver.blender.armature.describe",
            description: "List the bones of a skeleton in its rest pose: names, parents, heads, tails and matrices by rows, in the space of the Object, whose own matrix is `world`",
            input: object(
                json!({"armature_ref":semantic_ref_schema(),"offset":{"type":"integer","minimum":0,"maximum":100_000},"limit":{"type":"integer","minimum":1,"maximum":128}}),
                &["armature_ref"],
            ),
            output: object(
                json!({"ref":semantic_ref_schema(),"total":count(),"offset":count(),"truncated":flag(),"world":list(&number(), 16, 16),"bones":list(&described, 0, 128)}),
                &["ref", "total", "offset", "truncated", "world", "bones"],
            ),
            risk: Risk::ReadOnly,
            idempotency: Idempotency::ReadOnly,
            seconds: 15,
            artifact: None,
        },
        Row {
            name: "driver.blender.armature.bind",
            description: "Make meshes follow a skeleton, with weights that Blender works out or with those they have. Says how many vertices no bone moves, with the first of them, so that they can be given a weight",
            input: object(
                json!({
                    "armature_ref":semantic_ref_schema(),"mesh_refs":refs(),
                    "method":{"enum":["AUTOMATIC","ENVELOPE","KEEP_WEIGHTS"],"description":"AUTOMATIC when left out. KEEP_WEIGHTS uses the vertex groups with the names of the bones"},
                    "allow_shared":allow_shared_schema()
                }),
                &["armature_ref", "mesh_refs"],
            ),
            output: changed(json!({"meshes":list(&bound, 1, 64)}), &["meshes"]),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::NonIdempotent,
            seconds: 300,
            artifact: None,
        },
    ]
}

fn arrays() -> Vec<Row> {
    vec![
        Row {
            name: "driver.blender.mesh.attribute.write",
            description: "Write one attribute of a whole mesh in one call, such as a colour, a mask, or the position of every vertex. Creates it when it does not exist",
            input: one_source(object(
                json!({
                    "mesh_ref":semantic_ref_schema(),"name":text(67),
                    "data_type":{"enum":["FLOAT","INT","INT8","BOOLEAN","FLOAT2","FLOAT_VECTOR","FLOAT_COLOR","BYTE_COLOR","QUATERNION","INT32_2D"],"description":"Needed for a new attribute"},
                    "domain":{"enum":["POINT","EDGE","FACE","CORNER"],"description":"Needed for a new attribute"},
                    "path":array_path(),"values":inline_values("one row for each element"),
                    "allow_shared":allow_shared_schema()
                }),
                &["mesh_ref", "name"],
            )),
            output: changed(
                json!({"ref":semantic_ref_schema(),"name":label(),"data_type":label(),"domain":label(),"elements":count(),"created":flag()}),
                &["ref", "name", "data_type", "domain", "elements", "created"],
            ),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::Idempotent,
            seconds: 120,
            artifact: None,
        },
        Row {
            name: "driver.blender.mesh.materials.set",
            description: "Give a mesh its materials, one for each slot, in order. Each face chooses a slot by its number, from 0, in the attribute material_index of domain FACE",
            input: object(
                json!({"mesh_ref":semantic_ref_schema(),"material_refs":{"type":"array","minItems":1,"maxItems":64,"items":semantic_ref_schema()},"allow_shared":allow_shared_schema()}),
                &["mesh_ref", "material_refs"],
            ),
            output: changed(
                json!({"ref":semantic_ref_schema(),"materials":list(&label(), 1, 64)}),
                &["ref", "materials"],
            ),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::Idempotent,
            seconds: 30,
            artifact: None,
        },
        Row {
            name: "driver.blender.vertex_group.weights.write",
            description: "Write the weights of every vertex in several vertex groups in one call, creating the groups that do not exist. 0 takes the vertex out of the group",
            input: one_source(object(
                json!({
                    "object_ref":semantic_ref_schema(),"groups":names(1024),
                    "path":array_path(),"values":inline_values("one row for each vertex with one weight for each group"),
                    "normalize":{"type":"boolean","description":"Make the weights of each vertex add up to 1"},
                    "allow_shared":allow_shared_schema()
                }),
                &["object_ref", "groups"],
            )),
            output: changed(
                json!({"ref":semantic_ref_schema(),"groups":count(),"created":count(),"vertices":count(),"weights":count(),"without_weight":count()}),
                &[
                    "ref",
                    "groups",
                    "created",
                    "vertices",
                    "weights",
                    "without_weight",
                ],
            ),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::Idempotent,
            seconds: 300,
            artifact: None,
        },
        Row {
            name: "driver.blender.shape_key.write",
            description: "Write the points of several shape keys in one call, creating those that do not exist, and the Basis if there is none",
            input: one_source(object(
                json!({
                    "object_ref":semantic_ref_schema(),"names":names(512),
                    "path":array_path(),"values":inline_values("for each shape key, one [x, y, z] for each vertex"),
                    "mode":{"enum":["OFFSETS","POSITIONS"],"description":"How far each vertex moves from the Basis, or where it is. OFFSETS when left out"},
                    "allow_shared":allow_shared_schema()
                }),
                &["object_ref", "names"],
            )),
            output: changed(
                json!({"ref":semantic_ref_schema(),"shape_keys":count(),"created":count(),"vertices":count()}),
                &["ref", "shape_keys", "created", "vertices"],
            ),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::Idempotent,
            seconds: 300,
            artifact: None,
        },
        Row {
            name: "driver.blender.mesh.array.read",
            description: "Write an attribute, the weights or the shape keys of a mesh Object to a new NumPy .npy file in the workspace, in the shape that the commands which write them take. Shape keys are offsets from the Basis",
            input: object(
                json!({
                    "object_ref":semantic_ref_schema(),"kind":{"enum":["ATTRIBUTE","WEIGHTS","SHAPE_KEYS"]},"path":text(4096),
                    "names":{"type":"array","minItems":1,"maxItems":1024,"uniqueItems":true,"items":text(67),"description":"The attribute, or the groups or shape keys and their order. All of them when left out"}
                }),
                &["object_ref", "kind", "path"],
            ),
            output: object(
                json!({"path":text(4096),"shape":list(&count(), 1, 3),"data_type":label(),"kind":label(),"names":list(&label(), 1, 1024),"changed":{"const":true}}),
                &["path", "shape", "data_type", "kind", "names", "changed"],
            ),
            risk: Risk::Mutating,
            idempotency: Idempotency::NonIdempotent,
            seconds: 120,
            artifact: None,
        },
    ]
}

#[allow(clippy::too_many_lines)]
fn movements() -> Vec<Row> {
    let channel = object(
        json!({
            "property":{"type":"string","minLength":1,"maxLength":128,"description":"Such as location, rotation_quaternion, scale or influence. With data, also a path such as dof.focus_distance. `value` for a shape key when left out"},
            "index":{"type":"integer","minimum":0,"maximum":63,"description":"One part of a property with several. All of them when left out, each with its own column"},
            "bone":text(63),"constraint":text(63),"shape_key":text(63),
            "data":{"type":"boolean","description":"The property is of the data of the Object, such as the lens of a camera or the energy of a light"}
        }),
        &[],
    );
    let bones = json!({"type":"array","maxItems":1024,"uniqueItems":true,"items":text(63),"description":"All of them when left out. An empty list means the Object itself"});
    let heights = list(&number(), 1, 9000);
    let frames = json!({"type":"array","maxItems":9000,"items":{"type":"integer"}});
    vec![
        Row {
            name: "driver.blender.animation.write",
            description: "Write a whole movement in one call: many channels of bones, shape keys, constraints, the Object and its data, with a key in each frame given. It goes in an Action of its own; what the Object did before stays in the file",
            input: one_source(object(
                json!({
                    "object_ref":semantic_ref_schema(),
                    "action":{"type":"string","minLength":1,"maxLength":63,"description":"A new Action, or the one the Object plays now, whose channels named here are replaced"},
                    "channels":list(&channel, 1, 4096),
                    "frames":{"anyOf":[
                        {"type":"array","minItems":1,"maxItems":20_000,"items":{"type":"number","minimum":-1_000_000,"maximum":1_000_000}},
                        object(json!({"start":{"type":"number","minimum":-1_000_000,"maximum":1_000_000},"step":{"type":"number","minimum":0.001,"maximum":1_000_000}}), &[])
                    ],"description":"The frame of each row, or where the first is and how far apart they are"},
                    "path":array_path(),"values":inline_values("one row for each frame, with the numbers of the channels one after the other"),
                    "interpolation":{"enum":["CONSTANT","LINEAR","BEZIER"],"description":"LINEAR when left out"},
                    "keep_outside":{"type":"boolean","description":"Keep the keys that the channels have before and after these frames, and what else their curves are, such as a loop. Without it only the new keys remain"},
                    "allow_shared":allow_shared_schema()
                }),
                &["object_ref", "action", "channels", "frames"],
            )),
            output: movement(json!({}), &[]),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::Idempotent,
            seconds: 300,
            artifact: None,
        },
        Row {
            name: "driver.blender.animation.bake",
            description: "Play the scene and write what an Object or its bones really do, with constraints, inverse kinematics, parents and simulations, as plain keys in a new Action",
            input: object(
                json!({
                    "object_ref":semantic_ref_schema(),"action":text(63),"frame_start":frame(),"frame_end":frame(),"step":step(),"bones":bones,
                    "constraints":{"enum":["MUTE","KEEP"],"description":"Whether the constraints that are now in the keys go on acting. MUTE when left out"}
                }),
                &["object_ref", "action", "frame_start", "frame_end"],
            ),
            output: movement(json!({"muted":count()}), &["muted"]),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::NonIdempotent,
            seconds: 300,
            artifact: None,
        },
        Row {
            name: "driver.blender.animation.retarget",
            description: "Make one skeleton move like another, from a list of which bone follows which. Corrects other rest poses, rolls and sizes, and writes the movement as keys in a new Action",
            input: object(
                json!({
                    "source_ref":semantic_ref_schema(),"target_ref":semantic_ref_schema(),
                    "bones":list(&object(json!({"source":text(63),"target":text(63)}), &["source","target"]), 1, 1024),
                    "action":text(63),"frame_start":frame(),"frame_end":frame(),"step":step(),
                    "root":{"type":"string","minLength":1,"maxLength":63,"description":"The target bone that also travels. The topmost in the list when left out"},
                    "scale":{"type":"number","minimum":0.0001,"maximum":10000,"description":"How far it travels compared to the source. By the size of the skeletons when left out"},
                    "match_rest":{"type":"boolean","description":"Bring the rest pose of the target to that of the source first, such as an A pose to a T pose. true when left out"}
                }),
                &[
                    "source_ref",
                    "target_ref",
                    "bones",
                    "action",
                    "frame_start",
                    "frame_end",
                ],
            ),
            output: movement(
                json!({"root":label(),"scale":number(),"corrected":count()}),
                &["root", "scale", "corrected"],
            ),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::NonIdempotent,
            seconds: 300,
            artifact: None,
        },
        Row {
            name: "driver.blender.animation.measure",
            description: "Play some frames and say, for each one, where bones are in the world, how close two meshes come and whether they cross, and how high the lowest point of a mesh is over the floor",
            input: object(
                json!({
                    "frame_start":frame(),"frame_end":frame(),"step":step(),
                    "bones":list(&object(json!({"object_ref":semantic_ref_schema(),"bone":text(63),"end":{"enum":["HEAD","TAIL"]}}), &["object_ref","bone"]), 0, 64),
                    "pairs":list(&object(json!({"a_ref":semantic_ref_schema(),"b_ref":semantic_ref_schema()}), &["a_ref","b_ref"]), 0, 64),
                    "floor":object(
                        json!({"object_refs":refs(),"height":{"type":"number","minimum":-1_000_000,"maximum":1_000_000},"tolerance":{"type":"number","minimum":0,"maximum":1000,"description":"How far from the floor still touches it. 0.005 when left out"}}),
                        &["object_refs"],
                    )
                }),
                &["frame_start", "frame_end"],
            ),
            output: object(
                json!({
                    "frame_start":{"type":"integer"},"step":count(),"frames":count(),
                    "bones":list(&object(json!({"object":label(),"bone":label(),"places":list(&vector(), 1, 9000)}), &["object","bone","places"]), 0, 64),
                    "pairs":list(&object(json!({"a":label(),"b":label(),"gaps":heights,"smallest":number(),"smallest_frame":{"type":"integer"},"crossing_frames":frames}), &["a","b","gaps","smallest","smallest_frame","crossing_frames"]), 0, 64),
                    "floor":list(&object(json!({"object":label(),"heights":heights,"lowest":number(),"lowest_frame":{"type":"integer"},"touching_frames":frames,"below_frames":frames}), &["object","heights","lowest","lowest_frame","touching_frames","below_frames"]), 0, 64)
                }),
                &["frame_start", "step", "frames", "bones", "pairs", "floor"],
            ),
            risk: Risk::ReadOnly,
            idempotency: Idempotency::ReadOnly,
            seconds: 300,
            artifact: None,
        },
    ]
}

fn simulations() -> Vec<Row> {
    vec![
        Row {
            name: "driver.blender.simulation.bake",
            description: "Play the cloth, soft bodies and particles of some Objects once and keep the result in the file, so that every frame looks the same in any order",
            input: object(
                json!({"object_refs":refs(),"frame_start":frame(),"frame_end":frame()}),
                &["object_refs", "frame_start", "frame_end"],
            ),
            output: changed(
                json!({"simulations":count(),"frames":count(),"kept":{"const":true}}),
                &["simulations", "frames", "kept"],
            ),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::NonIdempotent,
            seconds: 300,
            artifact: None,
        },
        Row {
            name: "driver.blender.simulation.clear",
            description: "Forget the kept simulations of some Objects, so that they can be changed and played again",
            input: object(json!({"object_refs":refs()}), &["object_refs"]),
            output: changed(
                json!({"simulations":count(),"kept":{"const":false}}),
                &["simulations", "kept"],
            ),
            risk: Risk::MutatingReversible,
            idempotency: Idempotency::Idempotent,
            seconds: 30,
            artifact: None,
        },
    ]
}

fn films() -> Vec<Row> {
    let folder = json!({"type":"string","minLength":1,"maxLength":4000,"description":"A folder of the workspace for the pictures"});
    let stem = json!({"type":"string","pattern":"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$","description":"How the files of the pictures start. `frame` when left out"});
    let shot = json!({"type":"integer","minimum":0,"maximum":999_999});
    vec![
        Row {
            name: "driver.blender.render.animation",
            description: "Render frames of the scene as numbered .png pictures. When there is no time for all of them in one call, `complete` is false and `next_frame` says where to go on; the pictures that are done stay",
            input: object(
                json!({
                    "folder":folder,"frame_start":shot,"frame_end":shot,"step":step(),"name":stem,
                    "transparent":{"type":"boolean","description":"Leave out the background. As in the scene when left out"}
                }),
                &["folder", "frame_start", "frame_end"],
            ),
            output: object(
                json!({
                    "folder":text(4096),"pattern":label(),"frame_start":count(),"frame_end":count(),"step":count(),"pictures":count(),
                    "complete":flag(),"next_frame":{"type":["integer","null"],"minimum":0},"seconds_per_picture":number(),
                    "width":count(),"height":count(),"format":{"const":"png"},"changed":{"const":true}
                }),
                &[
                    "folder",
                    "pattern",
                    "frame_start",
                    "frame_end",
                    "step",
                    "pictures",
                    "complete",
                    "next_frame",
                    "seconds_per_picture",
                    "width",
                    "height",
                    "format",
                    "changed",
                ],
            ),
            risk: Risk::Mutating,
            idempotency: Idempotency::NonIdempotent,
            seconds: 300,
            artifact: Some("image/png-sequence"),
        },
        Row {
            name: "driver.blender.render.video",
            description: "Join pictures that render.animation made into a new .mp4 or .webm, with a sound of the workspace if wanted",
            input: object(
                json!({
                    "folder":folder,"path":text(4096),"frame_start":shot,"frame_end":shot,"step":step(),"name":stem,
                    "fps":{"type":"number","minimum":1,"maximum":240},
                    "quality":{"enum":["HIGH","MEDIUM","LOW","LOSSLESS"],"description":"HIGH when left out"},
                    "audio":{"type":"string","minLength":1,"maxLength":4096,"description":"A .wav, .flac, .ogg or .mp3 that starts with the first picture"}
                }),
                &["folder", "path", "frame_start", "frame_end", "fps"],
            ),
            output: object(
                json!({
                    "path":text(4096),"format":{"enum":["mp4","webm"]},"bytes":count(),"sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"},
                    "pictures":count(),"fps":number(),"seconds":number(),"width":count(),"height":count(),"audio":flag(),"changed":{"const":true}
                }),
                &[
                    "path", "format", "bytes", "sha256", "pictures", "fps", "seconds", "width",
                    "height", "audio", "changed",
                ],
            ),
            risk: Risk::Mutating,
            idempotency: Idempotency::NonIdempotent,
            seconds: 300,
            artifact: Some("video/clip"),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Answers each step from a list and remembers what was asked.
    struct Script {
        answers: Mutex<Vec<Value>>,
        asked: Mutex<Vec<(String, Value)>>,
        reported: Mutex<Vec<(u64, u64)>>,
        cancel_after: usize,
    }

    impl Script {
        fn new(answers: &[Value]) -> Self {
            Self {
                answers: Mutex::new(answers.iter().rev().cloned().collect()),
                asked: Mutex::default(),
                reported: Mutex::default(),
                cancel_after: usize::MAX,
            }
        }

        fn commands(&self) -> Vec<String> {
            let asked = self.asked.lock().unwrap();
            asked.iter().map(|(command, _)| command.clone()).collect()
        }
    }

    #[async_trait]
    impl Steps for Script {
        fn check_cancelled(&self) -> Result<()> {
            if self.reported.lock().unwrap().len() >= self.cancel_after {
                return Err(Error::new(ErrorCode::Cancelled, "cancelled"));
            }
            Ok(())
        }

        fn report(&self, done: u64, total: u64) {
            self.reported.lock().unwrap().push((done, total));
        }

        async fn ask(&self, command: &str, args: Value, limit: Duration) -> Result<Value> {
            assert!(!limit.is_zero());
            self.asked.lock().unwrap().push((command.to_owned(), args));
            Ok(self.answers.lock().unwrap().pop().unwrap())
        }
    }

    const COMMAND: &str = "driver.blender.animation.bake";

    fn soon(seconds: u64) -> Instant {
        Instant::now() + Duration::from_secs(seconds)
    }

    #[tokio::test]
    async fn a_long_command_reports_each_step_and_ends_with_its_result() {
        let script = Script::new(&[
            json!({"job":"a","done":1,"total":3}),
            json!({"job":"a","done":2,"total":3}),
            json!({"result":{"keys":9}}),
        ]);
        let result = run(&script, COMMAND, json!({"step":1}), soon(300)).await;
        assert_eq!(result.unwrap(), json!({"keys":9}));
        assert_eq!(*script.reported.lock().unwrap(), [(1, 3), (2, 3)]);
        assert_eq!(script.commands(), [JOB_START, JOB_STEP, JOB_STEP]);
        let asked = script.asked.lock().unwrap();
        assert_eq!(asked[0].1["command"], COMMAND);
        assert_eq!(asked[0].1["args"], json!({"step":1}));
        let seconds = asked[0].1["seconds"].as_f64().unwrap();
        assert!((280.0..=288.0).contains(&seconds), "{seconds}");
        assert_eq!(asked[1].1, json!({"job":"a"}));
    }

    #[tokio::test]
    async fn a_cancelled_command_asks_for_no_other_step() {
        let mut script = Script::new(&[json!({"job":"a","done":1,"total":3})]);
        script.cancel_after = 1;
        let error = run(&script, COMMAND, json!({}), soon(300)).await;
        assert_eq!(error.unwrap_err().code, ErrorCode::Cancelled);
        assert_eq!(script.commands(), [JOB_START]);
    }

    #[tokio::test]
    async fn a_command_without_time_left_is_stopped_and_says_what_to_do() {
        let script = Script::new(&[
            json!({"job":"a","done":1,"total":3}),
            json!({"stopped":true}),
        ]);
        let error = run(&script, COMMAND, json!({}), soon(5)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(error.message.contains("fewer frames"), "{}", error.message);
        assert_eq!(script.commands(), [JOB_START, JOB_STOP]);
    }

    #[tokio::test]
    async fn a_step_that_is_not_one_is_refused() {
        for reply in [json!({}), json!({"job":"a","done":1,"total":0}), json!(3)] {
            let script = Script::new(&[reply]);
            let error = run(&script, COMMAND, json!({}), soon(300)).await;
            assert_eq!(error.unwrap_err().code, ErrorCode::ProtocolMismatch);
        }
    }

    /// The names and the arguments are written twice, here and in the bridge.
    #[test]
    fn the_bridge_runs_each_command_with_the_arguments_of_its_schema() {
        let bridge = super::super::BRIDGE_PY;
        let table = |name: &str| {
            let start = bridge.find(&format!("\n{name} = {{\n")).unwrap();
            let rest = &bridge[start..];
            &rest[..rest.find("\n}\n").unwrap()]
        };
        let (plain, stepped) = (table("SCENE_COMMANDS"), table("STEPPED_COMMANDS"));
        let capabilities = capabilities().unwrap();
        let rows = plain.matches("\"driver.").count() + stepped.matches("\"driver.").count();
        assert_eq!(rows, capabilities.len());
        assert_eq!(stepped.matches("\"driver.").count(), STEPPED.len());
        for capability in &capabilities {
            let descriptor = &capability.descriptor;
            let name = format!("\"{}\": (", descriptor.name);
            let table = if is_stepped(&descriptor.name) {
                stepped
            } else {
                plain
            };
            let row = table.lines().find(|line| line.contains(&name)).unwrap();
            let arguments = |part: &str| {
                let mut names: Vec<String> = part
                    .split('"')
                    .skip(1)
                    .step_by(2)
                    .map(str::to_owned)
                    .collect();
                names.sort();
                names
            };
            let row = row.split_once(&name).unwrap().1;
            let (required, optional) = row.split_once('}').unwrap();
            let required = arguments(required);
            let mut all = arguments(optional);
            all.extend(required.iter().cloned());
            all.sort();
            let schema = &descriptor.input_schema;
            let mut needed: Vec<&str> = schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            needed.sort_unstable();
            let known: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
            assert_eq!(required, needed, "{}", descriptor.name);
            assert_eq!(all.iter().collect::<Vec<_>>(), known, "{}", descriptor.name);
            assert_eq!(schema["additionalProperties"], false);
        }
    }

    #[test]
    fn numbers_come_from_one_place() {
        let row = capabilities()
            .unwrap()
            .into_iter()
            .find(|row| row.descriptor.name == "driver.blender.shape_key.write")
            .unwrap();
        let schema = jsonschema::validator_for(&row.descriptor.input_schema).unwrap();
        let reference = "blender-rna/v1/objects/QQ@1";
        let call = |extra: Value| {
            let mut all = json!({"object_ref":reference,"names":["Smile"]});
            all.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            schema.is_valid(&all)
        };
        assert!(call(json!({"path":"face.npy"})));
        assert!(call(json!({"values":[[[0, 0, 1]]]})));
        assert!(!call(json!({})));
        assert!(!call(json!({"path":"face.npy","values":[[[0, 0, 1]]]})));
    }
}
