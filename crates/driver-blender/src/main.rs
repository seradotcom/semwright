//! Sandboxed first-party Blender driver.
//!
//! Curated operations reuse the existing allowlisted Blender command implementation. Runtime
//! introspection exposes bounded RNA/operator/add-on metadata but never arbitrary Python or generic
//! operator invocation.
use async_trait::async_trait;
use semwright_driver_sdk::{
    Capability, Driver, DriverExecutionContext, DriverInterfaces, MAX_TOOL_SESSION_IDLE,
    RuntimeToolArg, RuntimeToolCwd, RuntimeToolSession, descriptor_digest, serve,
};
use semwright_types::{CommandDescriptor, Error, ErrorCode, Idempotency, Result, Risk};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

mod authoring_runtime;
mod scene_work;

use semwright_driver_blender::{BLENDER_STARTUP_LIMIT, effect};

const DRIVER_ID: &str = "blender";
const DRIVER_SCOPE: &str = "driver:blender";
const WORKSPACE_MOUNT: &str = "workspace";
const BLENDER_RUNTIME_MOUNT: &str = "blender-runtime";
const SCRATCH_MOUNT: &str = "scratch";
const FONT_CONFIG_MOUNT: &str = "font-config";
const BLENDER_TOOL: &str = "blender";
const SESSION_RUNNER_TOOL: &str = "blender-session-runner";
/// Blender release series this sandboxed driver verifies end to end in CI. The driver runs on Linux
/// and Windows; `docs/blender/SEMANTIC_COMPLETENESS.md` says which evidence each system has.
const CERTIFIED_BLENDER_SERIES: [[u64; 2]; 2] = [[5, 3], [4, 5]];
/// Oldest Blender the driver starts against. Newer uncertified versions start too, with operation
/// families gated by the runtime feature probe instead of a fixed version list.
const MINIMUM_BLENDER_VERSION: [u64; 3] = [4, 2, 0];
/// What one call to the Blender session can hold.
const MAX_REQUEST_BYTES: usize = 256 * 1024;
/// Operation families and the probed Blender API each one needs (see `features()` in bridge.py).
const RUNTIME_FEATURES: [(&str, &str, &str); 10] = [
    (
        "driver.blender.action.",
        "layered_actions",
        "layered Actions with slots",
    ),
    (
        "driver.blender.animation.write",
        "layered_actions",
        "layered Actions with slots",
    ),
    (
        "driver.blender.animation.bake",
        "layered_actions",
        "layered Actions with slots",
    ),
    (
        "driver.blender.animation.retarget",
        "layered_actions",
        "layered Actions with slots",
    ),
    (
        "driver.blender.grease.",
        "modern_grease_pencil",
        "layered Grease Pencil data",
    ),
    (
        "driver.blender.sequence.",
        "sequencer_strips",
        "the strip-based Sequencer API",
    ),
    (
        "driver.blender.hair_curves.",
        "hair_curves",
        "hair Curves data",
    ),
    (
        "driver.blender.bone_collection.",
        "bone_collections",
        "bone collections",
    ),
    (
        "driver.blender.node.interface.",
        "node_interface",
        "node tree interfaces",
    ),
    (
        "driver.blender.export.glb",
        "gltf_export",
        "the bundled glTF exporter",
    ),
];
const LEGACY_DESCRIPTORS: &str = include_str!("../../../schemas/commands.json");
#[cfg(test)]
const SEMANTIC_PY: &str = include_str!("semantic.py");
#[cfg(test)]
const OPERATIONS_PY: &str = include_str!("operations.py");
#[cfg(test)]
const PARTS_PY: &str = include_str!("parts.py");
#[cfg(test)]
const INSPECTION_PY: &str = include_str!("inspection.py");
#[cfg(test)]
const BRIDGE_PY: &str = include_str!("bridge.py");

fn curated_capabilities() -> Result<Vec<Capability>> {
    let rows: Vec<CommandDescriptor> = serde_json::from_str(LEGACY_DESCRIPTORS)?;
    let mut out = Vec::new();
    for mut descriptor in rows
        .into_iter()
        .filter(|descriptor| descriptor.name.starts_with("blender."))
    {
        descriptor.name = format!("driver.{}", descriptor.name);
        descriptor.requires = vec![DRIVER_SCOPE.into()];
        descriptor.backends = vec![DRIVER_SCOPE.into()];
        // The add-on opens over the scene a person may be working on, and saves what they have not
        // saved in it. This Blender belongs to the session alone, so opening can only replace what
        // the session itself did not save, and saving only writes what the session did.
        if descriptor.name == "driver.blender.file.open" {
            descriptor.description = "Open a workspace .blend in this session's own Blender, without scripts. Unsaved changes of the session are discarded.".into();
        }
        if matches!(
            descriptor.name.as_str(),
            "driver.blender.file.open" | "driver.blender.file.save_current"
        ) {
            descriptor.risk = Risk::Mutating;
            descriptor.idempotency = Idempotency::Idempotent;
            descriptor.interactive_consent = false;
        }
        let object_type = descriptor
            .name
            .split('.')
            .nth(2)
            .filter(|name| {
                matches!(
                    *name,
                    "scene" | "object" | "collection" | "material" | "export" | "render" | "file"
                )
            })
            .map(|name| vec![name.into()])
            .unwrap_or_default();
        let mut tags = vec!["blender".into(), "native".into(), "curated".into()];
        match descriptor.name.as_str() {
            "driver.blender.file.save"
            | "driver.blender.file.save_current"
            | "driver.blender.export.glb" => {
                tags.push(semwright_driver_sdk::artifact_output_tag("model/3d")?)
            }
            "driver.blender.render" => {
                tags.push(semwright_driver_sdk::artifact_output_tag("image/raster")?)
            }
            "driver.blender.file.open" => {
                descriptor.output_schema["properties"]["recovery_copy"] = json!({
                    "type":"string","maxLength":4096,
                    "description":"A copy, newer than this file, of changes that an earlier session on a file with this name did not save. Tell the user about it."
                });
            }
            _ => {}
        }
        out.push(Capability {
            descriptor,
            aliases: vec![],
            tags,
            object_types: object_type,
        });
    }
    if out.is_empty() {
        return Err(Error::new(
            ErrorCode::Internal,
            "Built-in Blender descriptors are absent",
        ));
    }
    Ok(out)
}

fn descriptor(
    name: &str,
    description: &str,
    input_schema: Value,
    output_schema: Value,
    object_types: &[&str],
) -> Capability {
    Capability {
        descriptor: CommandDescriptor {
            name: name.into(),
            version: "1".into(),
            description: description.into(),
            input_schema,
            output_schema,
            requires: vec![DRIVER_SCOPE.into()],
            risk: Risk::ReadOnly,
            idempotency: Idempotency::ReadOnly,
            timeout_ms: 10_000,
            dry_run: true,
            interactive_consent: false,
            backends: vec![DRIVER_SCOPE.into()],
        },
        aliases: vec![],
        tags: vec!["blender".into(), "rna".into(), "introspection".into()],
        object_types: object_types.iter().map(|value| (*value).into()).collect(),
    }
}
fn query_schema() -> Value {
    json!({
        "type":"object",
        "properties":{
            "query":{"type":"string","maxLength":256},
            "limit":{"type":"integer","minimum":1,"maximum":256,"default":50}
        },
        "additionalProperties":false
    })
}

fn introspection_capabilities() -> Vec<Capability> {
    vec![
        descriptor(
            "driver.blender.introspect.summary",
            "Inspect Blender version, certification, probed features and bounded RNA/operator/add-on counts",
            json!({"type":"object","additionalProperties":false}),
            json!({
                "type":"object",
                "properties":{
                    "version":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"integer","minimum":0,"maximum":99}},
                    "version_string":{"type":"string","maxLength":128},
                    "rna_types":{"type":"integer","minimum":0,"maximum":100000},
                    "operator_categories":{"type":"integer","minimum":0,"maximum":4096},
                    "operators":{"type":"integer","minimum":0,"maximum":100000},
                    "available_addons":{"type":"integer","minimum":0,"maximum":10000},
                    "enabled_addons":{"type":"integer","minimum":0,"maximum":10000},
                    "features":{
                        "type":"object",
                        "properties":{
                            "layered_actions":{"type":"boolean"},
                            "modern_grease_pencil":{"type":"boolean"},
                            "sequencer_strips":{"type":"boolean"},
                            "hair_curves":{"type":"boolean"},
                            "bone_collections":{"type":"boolean"},
                            "node_interface":{"type":"boolean"},
                            "gltf_export":{"type":"boolean"}
                        },
                        "required":["layered_actions","modern_grease_pencil","sequencer_strips","hair_curves","bone_collections","node_interface","gltf_export"],
                        "additionalProperties":false
                    },
                    "support":{
                        "type":"object",
                        "properties":{
                            "certified":{"type":"boolean"},
                            "certified_versions":{"type":"array","maxItems":8,"items":{"type":"string","maxLength":16}},
                            "disabled_features":{"type":"array","maxItems":16,"items":{"type":"string","maxLength":64}}
                        },
                        "required":["certified","certified_versions","disabled_features"],
                        "additionalProperties":false
                    },
                    "recovery_copies":{
                        "type":"array","maxItems":5,"items":{"type":"string","maxLength":4096},
                        "description":"The newest copies of scenes that earlier sessions changed and did not save"
                    },
                    "recovery_full":{
                        "type":"boolean",
                        "description":"The folder with these copies is full, so no more work is kept there. Tell the user to remove some."
                    },
                    "arbitrary_python":{"const":false},
                    "generic_operator_invoke":{"const":false}
                },
                "required":["version","version_string","rna_types","operator_categories","operators","available_addons","enabled_addons","features","support","arbitrary_python","generic_operator_invoke"],
                "additionalProperties":false
            }),
            &["rna", "operator", "addon"],
        ),
        descriptor(
            "driver.blender.introspect.operators",
            "Search Blender operators and report context availability without invoking them",
            query_schema(),
            json!({
                "type":"object",
                "properties":{
                    "items":{"type":"array","maxItems":256,"items":{
                        "type":"object",
                        "properties":{
                            "id":{"type":"string","maxLength":256},
                            "name":{"type":"string","maxLength":512},
                            "description":{"type":"string","maxLength":2048},
                            "available":{"type":"boolean"},
                            "properties":{"type":"integer","minimum":0,"maximum":4096}
                        },
                        "required":["id","name","description","available","properties"],
                        "additionalProperties":false
                    }},
                    "truncated":{"type":"boolean"}
                },
                "required":["items","truncated"],
                "additionalProperties":false
            }),
            &["operator"],
        ),
        descriptor(
            "driver.blender.introspect.operator.describe",
            "Describe one Blender operator RNA schema without invoking it",
            json!({
                "type":"object",
                "properties":{"id":{"type":"string","minLength":3,"maxLength":256,"pattern":"^[a-z0-9_]+\\.[a-z0-9_]+$"}},
                "required":["id"],
                "additionalProperties":false
            }),
            json!({
                "type":"object",
                "properties":{
                    "id":{"type":"string","maxLength":256},
                    "name":{"type":"string","maxLength":512},
                    "description":{"type":"string","maxLength":2048},
                    "available":{"type":"boolean"},
                    "properties":{"type":"array","maxItems":128,"items":{"type":"object"}}
                },
                "required":["id","name","description","available","properties"],
                "additionalProperties":false
            }),
            &["operator"],
        ),
        descriptor(
            "driver.blender.introspect.types",
            "Search Blender RNA types and their bounded property counts",
            query_schema(),
            json!({
                "type":"object",
                "properties":{
                    "items":{"type":"array","maxItems":256,"items":{
                        "type":"object",
                        "properties":{
                            "identifier":{"type":"string","maxLength":256},
                            "name":{"type":"string","maxLength":512},
                            "description":{"type":"string","maxLength":2048},
                            "base":{"type":["string","null"],"maxLength":256},
                            "properties":{"type":"integer","minimum":0,"maximum":4096}
                        },
                        "required":["identifier","name","description","base","properties"],
                        "additionalProperties":false
                    }},
                    "truncated":{"type":"boolean"}
                },
                "required":["items","truncated"],
                "additionalProperties":false
            }),
            &["rna"],
        ),
        descriptor(
            "driver.blender.introspect.addons",
            "List bounded add-on modules visible to this sandboxed Blender runtime",
            query_schema(),
            json!({
                "type":"object",
                "properties":{
                    "items":{"type":"array","maxItems":256,"items":{
                        "type":"object",
                        "properties":{
                            "module":{"type":"string","maxLength":512},
                            "name":{"type":"string","maxLength":512},
                            "version":{"type":"string","maxLength":128},
                            "enabled":{"type":"boolean"}
                        },
                        "required":["module","name","version","enabled"],
                        "additionalProperties":false
                    }},
                    "truncated":{"type":"boolean"}
                },
                "required":["items","truncated"],
                "additionalProperties":false
            }),
            &["addon"],
        ),
    ]
}

fn semantic_ref_schema() -> Value {
    json!({"type":"string","minLength":16,"maxLength":1536,"pattern":"^blender-rna/v1/"})
}

fn semantic_root_schema() -> Value {
    json!({"type":"string","enum":["actions","annotations","armatures","brushes","cache_files","cameras","collections","curves","fonts","grease_pencils","grease_pencils_v3","hair_curves","images","lattices","lights","lightprobes","linestyles","masks","materials","meshes","metaballs","movieclips","node_groups","objects","paint_curves","palettes","particles","pointclouds","scenes","shape_keys","sounds","speakers","textures","volumes","worlds"]})
}

/// Roots a state snapshot reads: the semantic roots, plus roots it compares by content only.
fn state_root_schema() -> Value {
    let mut schema = semantic_root_schema();
    if let Some(roots) = schema["enum"].as_array_mut() {
        roots.push(json!("texts"));
    }
    schema
}

fn semantic_value_schema() -> Value {
    // JSON Schema integer is a subset of number (e.g. 1.0 validates as both).
    // Use anyOf so ordinary Blender float/vector values are not rejected by
    // strict output validation merely because they are mathematically integral.
    json!({"anyOf":[
        {"type":"boolean"},
        {"type":"integer"},
        {"type":"number"},
        {"type":"string","maxLength":2048},
        {"type":"array","maxItems":32,"items":{"anyOf":[{"type":"boolean"},{"type":"integer"},{"type":"number"},{"type":"string","maxLength":2048}]}}
    ]})
}

fn semantic_property_descriptor_schema() -> Value {
    json!({
        "type":"object",
        "properties":{
            "id":{"type":"string","maxLength":256},
            "name":{"type":"string","maxLength":512},
            "description":{"type":"string","maxLength":2048},
            "type":{"type":"string","maxLength":64},
            "subtype":{"type":"string","maxLength":64},
            "array_length":{"type":"integer","minimum":0,"maximum":4096},
            "animatable":{"type":"boolean"},
            "status":{"type":"string","enum":["managed","read_only","relation","runtime_owned","unsupported_by_design"]},
            "writable":{"type":"boolean"},
            "relation_kind":{"type":"string","enum":["pointer","collection"]},
            "relation_mutation":{"type":"string","enum":["pointer_set","domain_specific"]},
            "reason":{"type":"string","maxLength":2048},
            "minimum":{"type":"number"},
            "maximum":{"type":"number"},
            "enum":{"type":"array","maxItems":128,"items":{"type":"object","properties":{"id":{"type":"string","maxLength":256},"name":{"type":"string","maxLength":512}},"required":["id","name"],"additionalProperties":false}}
        },
        "required":["id","name","description","type","subtype","array_length","animatable","status","writable"],
        "additionalProperties":false
    })
}

fn semantic_descriptor(
    name: &str,
    description: &str,
    input_schema: Value,
    output_schema: Value,
    risk: Risk,
    idempotency: Idempotency,
) -> Capability {
    let mut capability = descriptor(name, description, input_schema, output_schema, &["rna"]);
    capability.descriptor.risk = risk;
    capability.descriptor.idempotency = idempotency;
    capability.descriptor.dry_run = matches!(risk, Risk::ReadOnly);
    capability.tags = vec!["blender".into(), "rna".into(), "semantic".into()];
    capability
}

/// The broker asks this before a task that was given a part of the file saves over it.
fn still_opens_capability() -> Capability {
    let mut capability = semantic_descriptor(
        "driver.blender.file.still_opens",
        "Say whether a .blend in the workspace would still open after a save over it, without saving: a second Blender with the same limits opens a copy and plays the scenes that can have changed. `no` means that it could not in 25 seconds, although it can do so with the file as it is now; `unknown` that it could not tell",
        json!({"type":"object","properties":{
            "path":{"type":"string","minLength":1,"maxLength":4096},
            "replace":{"type":"boolean","description":"As in file.save. Without it, a save that would be refused because the file changed on disk is refused here too"}
        },"required":["path"],"additionalProperties":false}),
        json!({"type":"object","properties":{
            "still_opens":{"enum":["yes","no","unknown"]}
        },"required":["still_opens"],"additionalProperties":false}),
        Risk::ReadOnly,
        Idempotency::ReadOnly,
    );
    // Two files, and a second Blender for each with its time to start and 25 seconds. The rest is
    // for the copy. When this time is over the save stops without a question.
    capability.descriptor.timeout_ms = 230_000;
    capability
}

/// Portable, effect-oriented snapshot of the open file. Entries carry root/name identities and
/// digests instead of refs so that two files can be compared; details are bounded per call.
fn semantic_state_capability(value: &Value) -> Capability {
    let digest = json!({"type":"string","pattern":"^[0-9a-f]{64}$"});
    let name = json!({"type":"string","minLength":1,"maxLength":256});
    let identity = json!({"type":"object","properties":{"root":state_root_schema(),"name":name.clone()},"required":["root","name"],"additionalProperties":false});
    let target = json!({"anyOf":[{"type":"null"},{"const":"external"},identity.clone()]});
    let property_id =
        json!({"type":"string","minLength":1,"maxLength":256,"pattern":"^[A-Za-z_][A-Za-z0-9_]*$"});
    let mut capability = semantic_descriptor(
        "driver.blender.semantic.state",
        "Read a portable digest snapshot of every persistent datablock in the open file, with typed values and ID relations for up to eight requested datablocks",
        json!({"type":"object","properties":{
            "detail":{"type":"array","maxItems":8,"items":identity.clone()}
        },"additionalProperties":false}),
        json!({"type":"object","properties":{
            "schema":{"const":"blender-semantic-state/v2"},
            "blender_version":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"integer","minimum":0,"maximum":99}},
            "generation":{"type":"integer","minimum":1},
            "complete":{"type":"boolean"},
            "ids":{"type":"array","maxItems":1024,"items":{"type":"object","properties":{
                "root":state_root_schema(),"name":name.clone(),"rna_type":{"type":"string","maxLength":256},
                "values":digest.clone(),"relations":digest.clone(),"content":digest.clone(),"complete":{"type":"boolean"}
            },"required":["root","name","rna_type","values","relations","content","complete"],"additionalProperties":false}},
            "details":{"type":"array","maxItems":8,"items":{"type":"object","properties":{
                "root":state_root_schema(),"name":name,
                "properties":{"type":"object","maxProperties":1024,"propertyNames":property_id.clone(),"additionalProperties":value.clone()},
                "pointers":{"type":"object","maxProperties":1024,"propertyNames":property_id.clone(),"additionalProperties":{"type":"object","properties":{"target":target,"writable":{"type":"boolean"}},"required":["target","writable"],"additionalProperties":false}},
                "collections":{"type":"object","maxProperties":1024,"propertyNames":property_id.clone(),"additionalProperties":{"type":"object","properties":{"members":{"type":"array","maxItems":4096,"items":{"anyOf":[{"const":"external"},identity]}},"linkable":{"type":"boolean"}},"required":["members","linkable"],"additionalProperties":false}},
                "content":{"type":"object","maxProperties":1028,"propertyNames":{"type":"string","minLength":1,"maxLength":256},"additionalProperties":digest}
            },"required":["root","name","properties","pointers","collections","content"],"additionalProperties":false}},
            "gaps":{"type":"array","maxItems":16,"items":{"type":"string","minLength":1,"maxLength":256}}
        },"required":["schema","blender_version","generation","complete","ids","details","gaps"],"additionalProperties":false}),
        Risk::ReadOnly,
        Idempotency::ReadOnly,
    );
    // Traversal is bounded by node and geometry budgets, not by wall time; large scenes need room.
    capability.descriptor.timeout_ms = 120_000;
    capability.tags.push("effect-snapshot".into());
    capability
}

/// Generic content writes refuse a datablock used by two or more Objects unless this is true.
fn allow_shared_schema() -> Value {
    json!({
        "type":"boolean",
        "default":false,
        "description":"Change a datablock even when two or more Objects use it, so all of them change. Without it the write is refused with a Conflict that names the affected Objects."
    })
}

fn semantic_capabilities() -> Vec<Capability> {
    let property = semantic_property_descriptor_schema();
    let value = semantic_value_schema();
    let property_id =
        json!({"type":"string","minLength":1,"maxLength":256,"pattern":"^[A-Za-z_][A-Za-z0-9_]*$"});
    let allow_shared = allow_shared_schema();
    vec![
        semantic_descriptor(
            "driver.blender.semantic.summary",
            "Describe the version-pinned bounded Blender RNA semantic substrate",
            json!({"type":"object","additionalProperties":false}),
            json!({"type":"object","properties":{
                "schema":{"const":"blender-rna-semantic/v1"},
                "blender_version":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"integer","minimum":0,"maximum":99}},
                "generation":{"type":"integer","minimum":1},
                "roots":{"type":"array","maxItems":64,"items":{"type":"object","properties":{"root":semantic_root_schema(),"rna_type":{"type":"string","maxLength":256}},"required":["root","rna_type"],"additionalProperties":false}},
                "generic_mutation":{"type":"array","maxItems":16,"items":{"type":"string","maxLength":128}},
                "arbitrary_python":{"const":false},
                "generic_operator_invoke":{"const":false}
            },"required":["schema","blender_version","generation","roots","generic_mutation","arbitrary_python","generic_operator_invoke"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_state_capability(&value),
        semantic_descriptor(
            "driver.blender.semantic.types",
            "Search allowlisted persistent Blender RNA root types",
            query_schema(),
            json!({"type":"object","properties":{
                "items":{"type":"array","maxItems":256,"items":{"type":"object","properties":{"root":semantic_root_schema(),"identifier":{"type":"string","maxLength":256},"name":{"type":"string","maxLength":512},"properties":{"type":"integer","minimum":0,"maximum":4096}},"required":["root","identifier","name","properties"],"additionalProperties":false}},
                "truncated":{"type":"boolean"}
            },"required":["items","truncated"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.type.describe",
            "Describe the complete bounded property classification for one Blender RNA root type",
            json!({"type":"object","properties":{"root":semantic_root_schema()},"required":["root"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "root":semantic_root_schema(),"identifier":{"type":"string","maxLength":256},"name":{"type":"string","maxLength":512},"description":{"type":"string","maxLength":2048},
                "properties":{"type":"array","maxItems":1024,"items":property.clone()},"truncated":{"type":"boolean"}
            },"required":["root","identifier","name","description","properties","truncated"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.outside",
            "Say what a change would reach outside some collections, without making it: the Objects, data and scene settings it would change that are not only in them and were not made in this session. `known` is false when Semwright cannot tell",
            json!({"type":"object","properties":{
                "command":{"type":"string","minLength":1,"maxLength":128,"pattern":"^driver\\.blender\\.[a-z_.]+$"},
                "args":{"type":"object"},
                "collections":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"string","minLength":1,"maxLength":256}}
            },"required":["command","args","collections"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "known":{"type":"boolean"},
                "outside":{"type":"array","maxItems":8,"items":{"type":"object","properties":{
                    "type":{"type":"string","maxLength":64},
                    "name":{"type":"string","maxLength":256},
                    "collections":{"type":"array","maxItems":4,"items":{"type":"string","maxLength":256}}
                },"required":["type","name","collections"],"additionalProperties":false}},
                "count":{"type":"integer","minimum":0}
            },"required":["known","outside","count"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        still_opens_capability(),
        semantic_descriptor(
            "driver.blender.semantic.objects",
            "List revision-bound refs for persistent Blender datablocks in an allowlisted RNA root",
            json!({"type":"object","properties":{"root":semantic_root_schema(),"query":{"type":"string","maxLength":256},"limit":{"type":"integer","minimum":1,"maximum":256,"default":50},"offset":{"type":"integer","minimum":0,"maximum":1000000,"default":0}},"required":["root"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "items":{"type":"array","maxItems":256,"items":{"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":256},"rna_type":{"type":"string","maxLength":256}},"required":["ref","name","rna_type"],"additionalProperties":false}},
                "truncated":{"type":"boolean"},"generation":{"type":"integer","minimum":1},"offset":{"type":"integer","minimum":0,"maximum":1000000}
            },"required":["items","truncated","generation","offset"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.object.describe",
            "Describe one revision-bound Blender RNA datablock and classify its properties",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"root":semantic_root_schema(),"name":{"type":"string","maxLength":256},"rna_type":{"type":"string","maxLength":256},"properties":{"type":"array","maxItems":1024,"items":property.clone()},"truncated":{"type":"boolean"}},"required":["ref","root","name","rna_type","properties","truncated"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.relations",
            "Traverse one RNA pointer/collection relation and return revision-bound child refs",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"limit":{"type":"integer","minimum":1,"maximum":256,"default":50},"offset":{"type":"integer","minimum":0,"maximum":1000000,"default":0}},"required":["ref","property"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "items":{"type":"array","maxItems":256,"items":{"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":256},"rna_type":{"type":"string","maxLength":256},"index":{"type":"integer","minimum":0,"maximum":1000000}},"required":["ref","name","rna_type","index"],"additionalProperties":false}},
                "truncated":{"type":"boolean"},"generation":{"type":"integer","minimum":1},"offset":{"type":"integer","minimum":0,"maximum":1000000},"relation":property_id.clone(),
                "mutation":{"type":"string","enum":["pointer_set","link_unlink","domain_specific"]}
            },"required":["items","truncated","generation","offset","relation","mutation"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.query",
            "Filter a persistent RNA root by one bounded scalar property and return semantic refs",
            json!({"type":"object","properties":{"root":semantic_root_schema(),"property":property_id.clone(),"operator":{"type":"string","enum":["eq","ne","lt","lte","gt","gte","contains"]},"value":{"anyOf":[{"type":"boolean"},{"type":"integer"},{"type":"number"},{"type":"string","maxLength":2048}]},"limit":{"type":"integer","minimum":1,"maximum":256,"default":50},"offset":{"type":"integer","minimum":0,"maximum":1000000,"default":0}},"required":["root","property","operator","value"],"additionalProperties":false}),
            json!({"type":"object","properties":{"items":{"type":"array","maxItems":256,"items":{"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":256},"value":{"anyOf":[{"type":"boolean"},{"type":"integer"},{"type":"number"},{"type":"string","maxLength":2048}]}},"required":["ref","name","value"],"additionalProperties":false}},"offset":{"type":"integer","minimum":0,"maximum":1000000},"truncated":{"type":"boolean"},"generation":{"type":"integer","minimum":1},"property":property_id.clone(),"operator":{"type":"string","enum":["eq","ne","lt","lte","gt","gte","contains"]}},"required":["items","offset","truncated","generation","property","operator"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.rna.describe",
            "Describe any concrete Blender RNA type using the bounded semantic property classifier",
            json!({"type":"object","properties":{"identifier":{"type":"string","minLength":1,"maxLength":256,"pattern":"^[A-Za-z_][A-Za-z0-9_]*$"}},"required":["identifier"],"additionalProperties":false}),
            json!({"type":"object","properties":{"identifier":{"type":"string","maxLength":256},"name":{"type":"string","maxLength":512},"description":{"type":"string","maxLength":2048},"base":{"type":["string","null"],"maxLength":256},"properties":{"type":"array","maxItems":1024,"items":property.clone()},"truncated":{"type":"boolean"}},"required":["identifier","name","description","base","properties","truncated"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.rename",
            "Rename one named RNA object while rotating revision-bound references safely",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"allow_shared":allow_shared.clone()},"required":["ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"type":"boolean"},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.custom.list",
            "List bounded Blender custom properties on one RNA object",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"limit":{"type":"integer","minimum":1,"maximum":256,"default":50},"offset":{"type":"integer","minimum":0,"maximum":1000000,"default":0}},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"items":{"type":"array","maxItems":256,"items":{"type":"object","properties":{"key":{"type":"string","maxLength":128},"status":{"type":"string","enum":["managed","unsupported_by_design"]},"value":{"oneOf":[semantic_value_schema(),{"type":"null"}]}},"required":["key","status","value"],"additionalProperties":false}},"offset":{"type":"integer","minimum":0,"maximum":1000000},"truncated":{"type":"boolean"},"generation":{"type":"integer","minimum":1}},"required":["ref","items","offset","truncated","generation"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.custom.get",
            "Read one bounded Blender custom property",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"key":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z_][A-Za-z0-9_.:-]*$"}},"required":["ref","key"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"key":{"type":"string","maxLength":128},"value":semantic_value_schema()},"required":["ref","key","value"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.custom.set",
            "Set one bounded JSON-compatible Blender custom property",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"key":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z_][A-Za-z0-9_.:-]*$"},"value":semantic_value_schema(),"allow_shared":allow_shared.clone()},"required":["ref","key","value"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"key":{"type":"string","maxLength":128},"value":semantic_value_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","key","value","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.custom.remove",
            "Remove one bounded Blender custom property",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"key":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z_][A-Za-z0-9_.:-]*$"},"allow_shared":allow_shared.clone()},"required":["ref","key"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"key":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","key","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.asset.load",
            "Load one allowlisted file-backed Blender asset from the owner-granted workspace",
            json!({"type":"object","properties":{
                "root":{"type":"string","enum":["cache_files","fonts","images","movieclips","sounds","volumes"]},
                "path":{"type":"string","minLength":1,"maxLength":4096,"pattern":"^[^/].*$"},
                "name":{"type":"string","minLength":1,"maxLength":128}
            },"required":["root","path","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "ref":semantic_ref_schema(),"root":{"type":"string","enum":["cache_files","fonts","images","movieclips","sounds","volumes"]},
                "name":{"type":"string","maxLength":128},"bytes":{"type":"integer","minimum":0,"maximum":536870912},
                "path":{"type":"string","maxLength":4096},"changed":{"const":true},"generation":{"type":"integer","minimum":1}
            },"required":["ref","root","name","bytes","path","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.image.pack",
            "Keep the file of an Image inside the .blend, so that the scene still has it when the file is moved or shared. The file must be in the owner-granted workspace and is read again. Blender does not save an Image with 0 users",
            json!({"type":"object","properties":{"image_ref":semantic_ref_schema(),"allow_shared":allow_shared.clone()},"required":["image_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "ref":semantic_ref_schema(),"bytes":{"type":"integer","minimum":1,"maximum":67108864},
                "sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"},"users":{"type":"integer","minimum":0},
                "changed":{"const":true},"generation":{"type":"integer","minimum":1}
            },"required":["ref","bytes","sha256","users","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.object.create",
            "Create one Blender Object with optional typed data and Collection refs at construction time",
            json!({"type":"object","properties":{
                "name":{"type":"string","minLength":1,"maxLength":128},
                "data_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]},
                "collection_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]}
            },"required":["name"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "ref":semantic_ref_schema(),
                "name":{"type":"string","maxLength":128},
                "object_type":{"type":"string","maxLength":64},
                "data_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]},
                "changed":{"const":true},
                "generation":{"type":"integer","minimum":1}
            },"required":["ref","name","object_type","data_ref","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.datablock.create",
            "Create one bounded persistent Blender datablock in a supported semantic root",
            json!({"type":"object","properties":{"root":semantic_root_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"kind":{"type":"string","minLength":1,"maxLength":128}},"required":["root","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"root":semantic_root_schema(),"name":{"type":"string","maxLength":128},"rna_type":{"type":"string","maxLength":256},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","root","name","rna_type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.datablock.copy",
            "Copy one local root Blender datablock under a new exact name; the copy starts unassigned, so a change to it affects no other user",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128}},"required":["ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"root":semantic_root_schema(),"name":{"type":"string","maxLength":128},"rna_type":{"type":"string","maxLength":256},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","root","name","rna_type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.datablock.remove",
            "Remove one root Blender datablock through its revision-bound semantic ref",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"root":semantic_root_schema(),"name":{"type":"string","maxLength":256},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["root","name","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.semantic.relation.link",
            "Link one referenced datablock into an RNA collection relation exposing Blender link semantics",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"target_ref":semantic_ref_schema(),"allow_shared":allow_shared.clone()},"required":["ref","property","target_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"target_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","property","target_ref","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.relation.unlink",
            "Unlink one referenced datablock from an RNA collection relation exposing Blender unlink semantics",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"target_ref":semantic_ref_schema(),"allow_shared":allow_shared.clone()},"required":["ref","property","target_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"target_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","property","target_ref","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.relation.set",
            "Set one safe RNA pointer relation to another revision-bound semantic ref or null",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"target_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]},"allow_shared":allow_shared.clone()},"required":["ref","property","target_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"target_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","property","target_ref","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.relation.single_user",
            "Give one user its own copy of the shared datablock it points to, leaving the other users on the original: an Object (property data), a material slot (material), a group node (node_tree) or animation data (action)",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"name":{"type":"string","minLength":1,"maxLength":128,"description":"New exact name for the copy"},"allow_shared":allow_shared.clone()},"required":["ref","property","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"root":semantic_root_schema(),"name":{"type":"string","maxLength":256},"rna_type":{"type":"string","maxLength":256},"copied":{"type":"boolean","description":"False when it already had only this user"},"generation":{"type":"integer","minimum":1}},"required":["ref","root","name","rna_type","copied","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.armature.bone.add",
            "Create one persistent Armature bone through a controlled Edit Mode transaction",
            json!({"type":"object","properties":{
                "object_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},
                "head":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"number","minimum":-1000000,"maximum":1000000}},
                "tail":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"number","minimum":-1000000,"maximum":1000000}},
                "parent_name":{"type":["string","null"],"maxLength":128},"connected":{"type":"boolean","default":false}
            },"required":["object_ref","name","head","tail"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.armature.bone.remove",
            "Remove one revision-bound persistent Armature bone",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["object_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.armature.bone.parent.set",
            "Set or clear one persistent Armature bone parent using refs from the same armature",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"parent_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]},"connected":{"type":"boolean","default":false}},"required":["ref","parent_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"parent_name":{"type":["string","null"],"maxLength":128},"connected":{"type":"boolean"},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","parent_name","connected","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.mesh.summary",
            "Inspect bounded mesh topology counts through a semantic Mesh ref",
            json!({"type":"object","properties":{"mesh_ref":semantic_ref_schema()},"required":["mesh_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"vertices":{"type":"integer","minimum":0},"edges":{"type":"integer","minimum":0},"faces":{"type":"integer","minimum":0},"shape_keys":{"type":"integer","minimum":0}},"required":["ref","vertices","edges","faces","shape_keys"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.mesh.geometry.initialize",
            "Initialize bounded topology on one fresh, unlinked, empty Mesh without overwriting existing geometry",
            json!({"type":"object","properties":{
                "mesh_ref":semantic_ref_schema(),
                "vertices":{"type":"array","maxItems":10000,"items":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"number","minimum":-1000000,"maximum":1000000}}},
                "edges":{"type":"array","maxItems":30000,"items":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"integer","minimum":0,"maximum":9999}}},
                "faces":{"type":"array","maxItems":10000,"items":{"type":"array","minItems":3,"maxItems":64,"items":{"type":"integer","minimum":0,"maximum":9999}}}
            },"required":["mesh_ref","vertices","edges","faces"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"vertices":{"type":"integer","minimum":0},"edges":{"type":"integer","minimum":0},"faces":{"type":"integer","minimum":0},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","vertices","edges","faces","changed","generation"],"additionalProperties":false}),
            Risk::Mutating,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.mesh.geometry.replace",
            "Replace one bounded Mesh topology with validated vertex/edge/face data",
            json!({"type":"object","properties":{
                "mesh_ref":semantic_ref_schema(),
                "vertices":{"type":"array","maxItems":10000,"items":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"number","minimum":-1000000,"maximum":1000000}}},
                "edges":{"type":"array","maxItems":30000,"items":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"integer","minimum":0,"maximum":9999}}},
                "faces":{"type":"array","maxItems":10000,"items":{"type":"array","minItems":3,"maxItems":64,"items":{"type":"integer","minimum":0,"maximum":9999}}}
            },"required":["mesh_ref","vertices","edges","faces"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"vertices":{"type":"integer","minimum":0},"edges":{"type":"integer","minimum":0},"faces":{"type":"integer","minimum":0},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","vertices","edges","faces","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.mesh.attribute.add",
            "Create one typed mesh attribute whose data elements remain reachable through RNA refs",
            json!({"type":"object","properties":{"mesh_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"data_type":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Z][A-Z0-9_]*$"},"domain":{"type":"string","enum":["POINT","EDGE","FACE","CORNER"]}},"required":["mesh_ref","name","data_type","domain"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"data_type":{"type":"string","maxLength":64},"domain":{"type":"string","maxLength":32},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","data_type","domain","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.mesh.attribute.remove",
            "Remove one revision-bound mesh attribute",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"mesh_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["mesh_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.mesh.uv_layer.add",
            "Create one named UV layer on a referenced Mesh",
            json!({"type":"object","properties":{"mesh_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"do_init":{"type":"boolean","default":true}},"required":["mesh_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.mesh.uv_layer.remove",
            "Remove one revision-bound UV layer",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"mesh_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["mesh_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.vertex_group.add",
            "Create one named vertex group on a mesh Object",
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128}},"required":["object_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.vertex_group.remove",
            "Remove one revision-bound vertex group",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["object_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.vertex_group.weights.set",
            "Set bounded vertex weights on one referenced mesh Object vertex group",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"indices":{"type":"array","maxItems":10000,"items":{"type":"integer","minimum":0,"maximum":99999999}},"weight":{"type":"number","minimum":0.0,"maximum":1.0},"mode":{"type":"string","enum":["REPLACE","ADD","SUBTRACT"],"default":"REPLACE"}},"required":["ref","indices","weight"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"vertices":{"type":"integer","minimum":0,"maximum":10000},"weight":{"type":"number","minimum":0.0,"maximum":1.0},"mode":{"type":"string","enum":["REPLACE","ADD","SUBTRACT"]},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","vertices","weight","mode","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.vertex_group.weights.remove",
            "Remove bounded vertex memberships from one referenced vertex group",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"indices":{"type":"array","maxItems":10000,"items":{"type":"integer","minimum":0,"maximum":99999999}}},"required":["ref","indices"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"vertices":{"type":"integer","minimum":0,"maximum":10000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","vertices","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.shape_key.add",
            "Add one named shape key to a referenced Object with supported geometry data",
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"from_mix":{"type":"boolean","default":false}},"required":["object_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.shape_key.remove",
            "Remove one revision-bound shape key",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["object_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.grease.layer.add",
            "Create one named Grease Pencil layer",
            json!({"type":"object","properties":{"grease_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"set_active":{"type":"boolean","default":true}},"required":["grease_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.grease.layer.remove",
            "Remove one revision-bound Grease Pencil layer",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"grease_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["grease_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.grease.frame.add",
            "Create one frame in a referenced Grease Pencil layer",
            json!({"type":"object","properties":{"layer_ref":semantic_ref_schema(),"frame":{"type":"integer","minimum":-1048574,"maximum":1048574}},"required":["layer_ref","frame"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"frame":{"type":"integer","minimum":-1048574,"maximum":1048574},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","frame","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.grease.frame.remove",
            "Remove one revision-bound Grease Pencil frame",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"layer_ref":semantic_ref_schema(),"frame":{"type":"integer","minimum":-1048574,"maximum":1048574},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["layer_ref","frame","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.grease.strokes.add",
            "Append bounded Grease Pencil strokes to one drawing",
            json!({"type":"object","properties":{"drawing_ref":semantic_ref_schema(),"sizes":{"type":"array","minItems":1,"maxItems":10000,"items":{"type":"integer","minimum":1,"maximum":1000000}}},"required":["drawing_ref","sizes"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"strokes_added":{"type":"integer","minimum":0,"maximum":10000},"points_added":{"type":"integer","minimum":1,"maximum":1000000},"stroke_count":{"type":"integer","minimum":0,"maximum":1000000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","strokes_added","points_added","stroke_count","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.grease.strokes.remove",
            "Remove bounded Grease Pencil strokes by index",
            json!({"type":"object","properties":{"drawing_ref":semantic_ref_schema(),"indices":{"type":"array","minItems":1,"maxItems":10000,"items":{"type":"integer","minimum":0,"maximum":999999}}},"required":["drawing_ref","indices"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"strokes_removed":{"type":"integer","minimum":1,"maximum":10000},"stroke_count":{"type":"integer","minimum":0,"maximum":1000000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","strokes_removed","stroke_count","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.grease.strokes.resize",
            "Resize bounded Grease Pencil strokes by index",
            json!({"type":"object","properties":{"drawing_ref":semantic_ref_schema(),"sizes":{"type":"array","minItems":1,"maxItems":10000,"items":{"type":"integer","minimum":1,"maximum":1000000}},"indices":{"type":"array","minItems":1,"maxItems":10000,"items":{"type":"integer","minimum":0,"maximum":999999}}},"required":["drawing_ref","sizes","indices"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"strokes_resized":{"type":"integer","minimum":1,"maximum":10000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","strokes_resized","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.hair_curves.add",
            "Append bounded curves to a Curves datablock",
            json!({"type":"object","properties":{"curves_ref":semantic_ref_schema(),"sizes":{"type":"array","minItems":1,"maxItems":10000,"items":{"type":"integer","minimum":1,"maximum":1000000}}},"required":["curves_ref","sizes"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"curves_added":{"type":"integer","minimum":0,"maximum":10000},"points_added":{"type":"integer","minimum":1,"maximum":1000000},"curve_count":{"type":"integer","minimum":0,"maximum":1000000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","curves_added","points_added","curve_count","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.hair_curves.remove",
            "Remove bounded curves by index",
            json!({"type":"object","properties":{"curves_ref":semantic_ref_schema(),"indices":{"type":"array","minItems":1,"maxItems":10000,"items":{"type":"integer","minimum":0,"maximum":999999}}},"required":["curves_ref","indices"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"curves_removed":{"type":"integer","minimum":1,"maximum":10000},"curve_count":{"type":"integer","minimum":0,"maximum":1000000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","curves_removed","curve_count","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.hair_curves.resize",
            "Resize bounded curves by index",
            json!({"type":"object","properties":{"curves_ref":semantic_ref_schema(),"sizes":{"type":"array","minItems":1,"maxItems":10000,"items":{"type":"integer","minimum":1,"maximum":1000000}},"indices":{"type":"array","minItems":1,"maxItems":10000,"items":{"type":"integer","minimum":0,"maximum":999999}}},"required":["curves_ref","sizes","indices"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"curves_resized":{"type":"integer","minimum":1,"maximum":10000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","curves_resized","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.hair_curves.reorder",
            "Reorder all curves with a complete bounded permutation",
            json!({"type":"object","properties":{"curves_ref":semantic_ref_schema(),"new_indices":{"type":"array","maxItems":10000,"items":{"type":"integer","minimum":0,"maximum":999999}}},"required":["curves_ref","new_indices"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"curve_count":{"type":"integer","minimum":0,"maximum":10000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","curve_count","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.hair_curves.types.set",
            "Set curve interpolation type on bounded Curves indices",
            json!({"type":"object","properties":{"curves_ref":semantic_ref_schema(),"type":{"type":"string","enum":["CATMULL_ROM","POLY","BEZIER","NURBS"]},"indices":{"type":"array","minItems":1,"maxItems":10000,"items":{"type":"integer","minimum":0,"maximum":999999}}},"required":["curves_ref","type","indices"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"type":{"type":"string","enum":["CATMULL_ROM","POLY","BEZIER","NURBS"]},"curves_changed":{"type":"integer","minimum":1,"maximum":10000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","type","curves_changed","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.metaball.element.add",
            "Create one bounded MetaBall element",
            json!({"type":"object","properties":{"metaball_ref":semantic_ref_schema(),"type":{"type":"string","enum":["BALL","CAPSULE","PLANE","ELLIPSOID","CUBE"],"default":"BALL"}},"required":["metaball_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"type":{"type":"string","enum":["BALL","CAPSULE","PLANE","ELLIPSOID","CUBE"]},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.metaball.element.remove",
            "Remove one revision-bound MetaBall element",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"metaball_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["metaball_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.curve.spline.add",
            "Add one bounded POLY, BEZIER or NURBS spline to a Curve datablock",
            json!({"type":"object","properties":{"curve_ref":semantic_ref_schema(),"type":{"type":"string","enum":["POLY","BEZIER","NURBS"]},"points":{"type":"integer","minimum":1,"maximum":10000,"default":1}},"required":["curve_ref","type"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"type":{"type":"string","enum":["POLY","BEZIER","NURBS"]},"points":{"type":"integer","minimum":1,"maximum":10000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","type","points","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.curve.spline.remove",
            "Remove one revision-bound spline from a Curve datablock",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"curve_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["curve_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.pose_constraint.add",
            "Create one typed constraint on a referenced PoseBone",
            json!({"type":"object","properties":{"pose_bone_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"type":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Z][A-Z0-9_]*$"}},"required":["pose_bone_ref","name","type"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"type":{"type":"string","maxLength":64},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.pose_constraint.remove",
            "Remove one revision-bound PoseBone constraint",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"pose_bone_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["pose_bone_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.bone_collection.add",
            "Create one BoneCollection inside a referenced Armature",
            json!({"type":"object","properties":{"armature_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"parent_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]}},"required":["armature_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.bone_collection.remove",
            "Remove one revision-bound BoneCollection",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"armature_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["armature_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.bone_collection.assign",
            "Assign one referenced Bone to a BoneCollection in the same Armature",
            json!({"type":"object","properties":{"collection_ref":semantic_ref_schema(),"bone_ref":semantic_ref_schema()},"required":["collection_ref","bone_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"collection_ref":semantic_ref_schema(),"bone_ref":semantic_ref_schema(),"assigned":{"const":true},"changed":{"type":"boolean"},"generation":{"type":"integer","minimum":1}},"required":["collection_ref","bone_ref","assigned","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.bone_collection.unassign",
            "Remove one referenced Bone from a BoneCollection in the same Armature",
            json!({"type":"object","properties":{"collection_ref":semantic_ref_schema(),"bone_ref":semantic_ref_schema()},"required":["collection_ref","bone_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"collection_ref":semantic_ref_schema(),"bone_ref":semantic_ref_schema(),"assigned":{"const":false},"changed":{"type":"boolean"},"generation":{"type":"integer","minimum":1}},"required":["collection_ref","bone_ref","assigned","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.action.slot.add",
            "Create one typed Blender 4.5 Action slot",
            json!({"type":"object","properties":{"action_ref":semantic_ref_schema(),"id_type":{"type":"string","enum":["OBJECT","MESH","CURVE","SURFACE","FONT","META","ARMATURE","LATTICE","CAMERA","LIGHT","SPEAKER","MATERIAL","WORLD","SCENE","KEY","POINTCLOUD","CURVES","GREASEPENCIL","VOLUME"]},"name":{"type":"string","minLength":1,"maxLength":128}},"required":["action_ref","id_type","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"id_type":{"type":"string","maxLength":64},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","id_type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.action.slot.remove",
            "Remove one revision-bound Action slot and its associated animation",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"action_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["action_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.action.layer.add",
            "Create one named Action animation layer",
            json!({"type":"object","properties":{"action_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128}},"required":["action_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.action.layer.remove",
            "Remove one revision-bound Action layer",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"action_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["action_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.action.strip.add",
            "Create the bounded KEYFRAME strip in a referenced ActionLayer",
            json!({"type":"object","properties":{"layer_ref":semantic_ref_schema()},"required":["layer_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"type":{"const":"KEYFRAME"},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.action.strip.remove",
            "Remove one revision-bound Action keyframe strip",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"layer_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["layer_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.action.channelbag.ensure",
            "Ensure one ActionChannelbag for a referenced keyframe strip and Action slot",
            json!({"type":"object","properties":{"strip_ref":semantic_ref_schema(),"slot_ref":semantic_ref_schema()},"required":["strip_ref","slot_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"created":{"type":"boolean"},"generation":{"type":"integer","minimum":1}},"required":["ref","created","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.action.fcurve.ensure",
            "Ensure one bounded FCurve inside an ActionChannelbag",
            json!({"type":"object","properties":{"channelbag_ref":semantic_ref_schema(),"data_path":{"type":"string","minLength":1,"maxLength":512},"index":{"type":"integer","minimum":0,"maximum":31,"default":0},"group_name":{"type":"string","maxLength":128,"default":""}},"required":["channelbag_ref","data_path"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"data_path":{"type":"string","maxLength":512},"index":{"type":"integer","minimum":0,"maximum":31},"created":{"type":"boolean"},"generation":{"type":"integer","minimum":1}},"required":["ref","data_path","index","created","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.action.fcurve.remove",
            "Remove one revision-bound FCurve from its ActionChannelbag",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"channelbag_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["channelbag_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.nla.track.add",
            "Create one named NLA track for a persistent animation-data owner",
            json!({"type":"object","properties":{"owner_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"previous_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]}},"required":["owner_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.nla.track.remove",
            "Remove one revision-bound NLA track",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"owner_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["owner_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.nla.strip.add",
            "Create one Action-backed NLA strip on a referenced track",
            json!({"type":"object","properties":{"track_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"start":{"type":"integer","minimum":-1000000,"maximum":1000000},"action_ref":semantic_ref_schema()},"required":["track_ref","name","start","action_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"start":{"type":"integer","minimum":-1000000,"maximum":1000000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","start","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.nla.strip.remove",
            "Remove one revision-bound NLA strip",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"track_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["track_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.fcurve.keyframe.add",
            "Insert or replace one bounded keyframe point on a referenced FCurve",
            json!({"type":"object","properties":{"fcurve_ref":semantic_ref_schema(),"frame":{"type":"number","minimum":-1000000.0,"maximum":1000000.0},"value":{"type":"number","minimum":-1000000000.0,"maximum":1000000000.0},"keyframe_type":{"type":"string","enum":["KEYFRAME","BREAKDOWN","MOVING_HOLD","EXTREME","JITTER","GENERATED"],"default":"KEYFRAME"}},"required":["fcurve_ref","frame","value"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"frame":{"type":"number"},"value":{"type":"number"},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","frame","value","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.fcurve.keyframe.remove",
            "Remove one revision-bound FCurve keyframe point",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"fcurve_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["fcurve_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.fcurve.modifier.add",
            "Create one built-in modifier on a referenced FCurve",
            json!({"type":"object","properties":{"fcurve_ref":semantic_ref_schema(),"type":{"type":"string","enum":["GENERATOR","FNGENERATOR","ENVELOPE","CYCLES","NOISE","LIMITS","STEPPED"]}},"required":["fcurve_ref","type"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"type":{"type":"string","maxLength":64},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.fcurve.modifier.remove",
            "Remove one revision-bound FCurve modifier",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"fcurve_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["fcurve_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.scene.view_layer.add",
            "Create one named ViewLayer inside a referenced Scene",
            json!({"type":"object","properties":{"scene_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128}},"required":["scene_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.scene.view_layer.remove",
            "Remove one revision-bound ViewLayer while retaining at least one layer",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"scene_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["scene_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.scene.view_layer.move",
            "Move one referenced ViewLayer to a bounded index",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"to_index":{"type":"integer","minimum":0,"maximum":4096}},"required":["ref","to_index"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"index":{"type":"integer","minimum":0,"maximum":4096},"changed":{"type":"boolean"},"generation":{"type":"integer","minimum":1}},"required":["ref","index","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.scene.marker.add",
            "Create one uniquely named timeline marker in a referenced Scene",
            json!({"type":"object","properties":{"scene_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"frame":{"type":"integer","minimum":-1048574,"maximum":1048574}},"required":["scene_ref","name","frame"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"frame":{"type":"integer","minimum":-1048574,"maximum":1048574},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","frame","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.scene.marker.remove",
            "Remove one revision-bound timeline marker",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"scene_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["scene_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.sequence.ensure",
            "Ensure a referenced Scene owns a Sequence Editor and return its semantic ref",
            json!({"type":"object","properties":{"scene_ref":semantic_ref_schema()},"required":["scene_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"created":{"type":"boolean"},"generation":{"type":"integer","minimum":1}},"required":["ref","created","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.sequence.media.add",
            "Create one scoped image, movie or sound strip from a workspace-relative file",
            json!({"type":"object","properties":{
                "scene_ref":semantic_ref_schema(),
                "kind":{"type":"string","enum":["IMAGE","MOVIE","SOUND"]},
                "name":{"type":"string","minLength":1,"maxLength":128},
                "path":{"type":"string","minLength":1,"maxLength":4096},
                "channel":{"type":"integer","minimum":1,"maximum":128},
                "frame_start":{"type":"integer","minimum":-1048574,"maximum":1048574},
                "fit_method":{"type":"string","enum":["FIT","FILL","STRETCH","ORIGINAL"],"default":"ORIGINAL"}
            },"required":["scene_ref","kind","name","path","channel","frame_start"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"kind":{"type":"string","enum":["IMAGE","MOVIE","SOUND"]},"name":{"type":"string","maxLength":128},"channel":{"type":"integer","minimum":1,"maximum":128},"frame_start":{"type":"integer","minimum":-1048574,"maximum":1048574},"path":{"type":"string","maxLength":4096},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","kind","name","channel","frame_start","path","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.sequence.datablock.add",
            "Create one Scene, MovieClip or Mask strip from a referenced persistent datablock",
            json!({"type":"object","properties":{"scene_ref":semantic_ref_schema(),"kind":{"type":"string","enum":["SCENE","CLIP","MASK"]},"name":{"type":"string","minLength":1,"maxLength":128},"source_ref":semantic_ref_schema(),"channel":{"type":"integer","minimum":1,"maximum":128},"frame_start":{"type":"integer","minimum":-1048574,"maximum":1048574}},"required":["scene_ref","kind","name","source_ref","channel","frame_start"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"kind":{"type":"string","enum":["SCENE","CLIP","MASK"]},"name":{"type":"string","maxLength":128},"channel":{"type":"integer","minimum":1,"maximum":128},"frame_start":{"type":"integer","minimum":-1048574,"maximum":1048574},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","kind","name","channel","frame_start","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.sequence.meta.add",
            "Create one empty meta strip in a referenced Scene Sequence Editor",
            json!({"type":"object","properties":{"scene_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"channel":{"type":"integer","minimum":1,"maximum":128},"frame_start":{"type":"integer","minimum":-1048574,"maximum":1048574}},"required":["scene_ref","name","channel","frame_start"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"channel":{"type":"integer","minimum":1,"maximum":128},"frame_start":{"type":"integer","minimum":-1048574,"maximum":1048574},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","channel","frame_start","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.sequence.effect.add",
            "Create one bounded built-in effect strip with optional same-Scene input strip refs",
            json!({"type":"object","properties":{
                "scene_ref":semantic_ref_schema(),
                "name":{"type":"string","minLength":1,"maxLength":128},
                "type":{"type":"string","enum":["CROSS","ADD","SUBTRACT","ALPHA_OVER","ALPHA_UNDER","GAMMA_CROSS","MULTIPLY","WIPE","GLOW","TRANSFORM","COLOR","SPEED","MULTICAM","ADJUSTMENT","GAUSSIAN_BLUR","TEXT","COLORMIX"]},
                "channel":{"type":"integer","minimum":1,"maximum":128},
                "frame_start":{"type":"integer","minimum":-1048574,"maximum":1048574},
                "frame_end":{"type":"integer","minimum":0,"maximum":1048574,"default":0},
                "input1_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]},
                "input2_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]}
            },"required":["scene_ref","name","type","channel","frame_start"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"effect_type":{"type":"string","maxLength":64},"channel":{"type":"integer","minimum":1,"maximum":128},"frame_start":{"type":"integer","minimum":-1048574,"maximum":1048574},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","effect_type","channel","frame_start","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.sequence.strip.remove",
            "Remove one revision-bound Sequence strip",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"editor_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["editor_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.sequence.modifier.add",
            "Create one typed modifier on a referenced Sequence strip",
            json!({"type":"object","properties":{"strip_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"type":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Z][A-Z0-9_]*$"}},"required":["strip_ref","name","type"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"type":{"type":"string","maxLength":64},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.sequence.modifier.remove",
            "Remove one revision-bound Sequence strip modifier",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"strip_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["strip_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.mask.layer.add",
            "Create one named layer in a referenced Mask datablock",
            json!({"type":"object","properties":{"mask_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128}},"required":["mask_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.mask.layer.remove",
            "Remove one revision-bound Mask layer",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"mask_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["mask_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.mask.spline.add",
            "Create one Mask spline with a bounded initial point count",
            json!({"type":"object","properties":{"layer_ref":semantic_ref_schema(),"points":{"type":"integer","minimum":1,"maximum":10000,"default":1}},"required":["layer_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"points":{"type":"integer","minimum":1,"maximum":10000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","points","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.mask.spline.remove",
            "Remove one revision-bound Mask spline",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"layer_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["layer_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.mask.points.add",
            "Append bounded points to a referenced Mask spline",
            json!({"type":"object","properties":{"spline_ref":semantic_ref_schema(),"count":{"type":"integer","minimum":1,"maximum":10000}},"required":["spline_ref","count"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"points_added":{"type":"integer","minimum":1,"maximum":10000},"point_count":{"type":"integer","minimum":1,"maximum":10000},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","points_added","point_count","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.mask.point.remove",
            "Remove one revision-bound Mask spline point while retaining at least one point",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"spline_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["spline_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.tracking.object.add",
            "Create one named tracking object in referenced MovieTracking data",
            json!({"type":"object","properties":{"tracking_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128}},"required":["tracking_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.tracking.object.remove",
            "Remove one revision-bound tracking object and its contained tracks",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"tracking_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["tracking_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.tracking.track.add",
            "Create one named point track with an initial normalized marker",
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"frame":{"type":"integer","minimum":0,"maximum":1048574,"default":1},"co":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number","minimum":-1.0,"maximum":1.0}}},"required":["object_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"frame":{"type":"integer","minimum":0,"maximum":1048574},"co":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number","minimum":-1.0,"maximum":1.0}},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","frame","co","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.tracking.marker.add",
            "Insert one normalized marker on a referenced MovieTrackingTrack",
            json!({"type":"object","properties":{"track_ref":semantic_ref_schema(),"frame":{"type":"integer","minimum":0,"maximum":1048574},"co":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number","minimum":-1.0,"maximum":1.0}}},"required":["track_ref","frame","co"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"frame":{"type":"integer","minimum":0,"maximum":1048574},"co":{"type":"array","minItems":2,"maxItems":2,"items":{"type":"number","minimum":-1.0,"maximum":1.0}},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","frame","co","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.tracking.marker.remove",
            "Delete one revision-bound tracking marker by its exact frame",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"track_ref":semantic_ref_schema(),"frame":{"type":"integer","minimum":0,"maximum":1048574},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["track_ref","frame","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.modifier.add",
            "Create one typed Blender modifier on an Object without generic operator invocation",
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"type":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Z][A-Z0-9_]*$"}},"required":["object_ref","name","type"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"type":{"type":"string","maxLength":64},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.modifier.remove",
            "Remove one revision-bound Blender modifier",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["object_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.constraint.add",
            "Create one typed Blender constraint on an Object without generic operator invocation",
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"name":{"type":"string","minLength":1,"maxLength":128},"type":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Z][A-Z0-9_]*$"}},"required":["object_ref","name","type"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"type":{"type":"string","maxLength":64},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.constraint.remove",
            "Remove one revision-bound Blender constraint",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"object_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["object_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.animation.keyframe.insert",
            "Insert a keyframe only for a generically managed animatable RNA property",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"frame":{"type":"number","minimum":-1000000,"maximum":1000000},"index":{"type":"integer","minimum":-1,"maximum":31,"default":-1}},"required":["ref","property","frame"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"frame":{"type":"number"},"index":{"type":"integer","minimum":-1,"maximum":31},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","property","frame","index","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.animation.keyframe.delete",
            "Delete one keyframe from a managed animatable RNA property",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"frame":{"type":"number","minimum":-1000000,"maximum":1000000},"index":{"type":"integer","minimum":-1,"maximum":31,"default":-1}},"required":["ref","property","frame"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"frame":{"type":"number"},"index":{"type":"integer","minimum":-1,"maximum":31},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","property","frame","index","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.node.types",
            "Discover bounded built-in Blender node classes and explicit executable-code exclusions",
            query_schema(),
            json!({"type":"object","properties":{"items":{"type":"array","maxItems":256,"items":{"type":"object","properties":{"id":{"type":"string","maxLength":256},"name":{"type":"string","maxLength":512},"status":{"type":"string","enum":["managed","unsupported_by_design"]},"reason":{"type":["string","null"],"maxLength":2048}},"required":["id","name","status","reason"],"additionalProperties":false}},"truncated":{"type":"boolean"}},"required":["items","truncated"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.node.interface.socket.add",
            "Create one input or output socket in a referenced NodeTreeInterface",
            json!({"type":"object","properties":{
                "interface_ref":semantic_ref_schema(),
                "name":{"type":"string","minLength":1,"maxLength":128},
                "in_out":{"type":"string","enum":["INPUT","OUTPUT"],"default":"INPUT"},
                "socket_type":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z][A-Za-z0-9_]*$","default":"DEFAULT"},
                "description":{"type":"string","maxLength":2048,"default":""},
                "parent_ref":{"oneOf":[semantic_ref_schema(),{"type":"null"}]}
            },"required":["interface_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"item_type":{"const":"SOCKET"},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","item_type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.node.interface.panel.add",
            "Create one panel in a referenced NodeTreeInterface",
            json!({"type":"object","properties":{
                "interface_ref":semantic_ref_schema(),
                "name":{"type":"string","minLength":1,"maxLength":128},
                "description":{"type":"string","maxLength":2048,"default":""},
                "default_closed":{"type":"boolean","default":false}
            },"required":["interface_ref","name"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"item_type":{"const":"PANEL"},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","item_type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.node.interface.item.remove",
            "Remove one revision-bound NodeTree interface item",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"move_content_to_parent":{"type":"boolean","default":true}},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"interface_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["interface_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.node.interface.item.move",
            "Move one NodeTree interface item within its current parent",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"to_position":{"type":"integer","minimum":0,"maximum":4096}},"required":["ref","to_position"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"position":{"type":"integer","minimum":0,"maximum":4096},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","position","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.node.interface.item.move_to_parent",
            "Move one NodeTree interface item into a referenced panel",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"parent_ref":semantic_ref_schema(),"to_position":{"type":"integer","minimum":0,"maximum":4096}},"required":["ref","parent_ref","to_position"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"position":{"type":"integer","minimum":0,"maximum":4096},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","position","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.node.add",
            "Create one bounded non-script node inside a referenced Blender NodeTree",
            json!({"type":"object","properties":{"tree_ref":semantic_ref_schema(),"type":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z][A-Za-z0-9_]*$"},"name":{"type":"string","minLength":1,"maxLength":128},"allow_shared":allow_shared.clone()},"required":["tree_ref","type"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"name":{"type":"string","maxLength":128},"node_type":{"type":"string","maxLength":256},"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","name","node_type","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.node.remove",
            "Remove one revision-bound node from its Blender NodeTree",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"allow_shared":allow_shared.clone()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"tree_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["tree_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.node.link",
            "Create one typed link between two NodeSocket refs in the same NodeTree",
            json!({"type":"object","properties":{"tree_ref":semantic_ref_schema(),"from_socket_ref":semantic_ref_schema(),"to_socket_ref":semantic_ref_schema(),"allow_shared":allow_shared.clone()},"required":["tree_ref","from_socket_ref","to_socket_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::NonIdempotent,
        ),
        semantic_descriptor(
            "driver.blender.node.unlink",
            "Remove one revision-bound NodeLink",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"allow_shared":allow_shared.clone()},"required":["ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{"tree_ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["tree_ref","changed","generation"],"additionalProperties":false}),
            Risk::Destructive,
            Idempotency::Destructive,
        ),
        semantic_descriptor(
            "driver.blender.semantic.property.get",
            "Read one bounded scalar/enum/array RNA property from a revision-bound datablock",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone()},"required":["ref","property"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"value":value.clone(),"descriptor":property.clone()},"required":["ref","property","value","descriptor"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.semantic.property.set",
            "Set one RNA property through the bounded typed semantic codec and rotate generation",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"value":value.clone(),"allow_shared":allow_shared.clone()},"required":["ref","property","value"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"value":value.clone(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","property","value","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
        semantic_descriptor(
            "driver.blender.semantic.property.reset",
            "Reset one generically managed RNA property to its Blender default and rotate generation",
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id.clone(),"allow_shared":allow_shared},"required":["ref","property"],"additionalProperties":false}),
            json!({"type":"object","properties":{"ref":semantic_ref_schema(),"property":property_id,"value":value,"changed":{"const":true},"generation":{"type":"integer","minimum":1}},"required":["ref","property","value","changed","generation"],"additionalProperties":false}),
            Risk::MutatingReversible,
            Idempotency::Idempotent,
        ),
    ]
}

fn effect_path_schema() -> Value {
    // The bridge enforces clean relative workspace paths; this keeps obviously absolute or
    // non-.blend values out of the replay before any file is opened.
    json!({"type":"string","minLength":7,"maxLength":4096,"pattern":"^[A-Za-z0-9_][A-Za-z0-9_./ -]*[.]blend$"})
}

/// Effect replay and verified apply. Both drive typed semantic mutations inside the sandboxed
/// bridge; neither accepts code. `plan` replaces the session's open document but never writes a
/// file; `apply` overwrites its target only after the in-memory result matches the plan.
fn effect_capabilities() -> Vec<Capability> {
    let schema =
        |value: schemars::Schema| serde_json::to_value(value).unwrap_or(Value::Bool(false));
    let mut plan_input = schema(schemars::schema_for!(effect::EffectPlanInput));
    plan_input["properties"]["base"] = effect_path_schema();
    plan_input["properties"]["target"] = effect_path_schema();
    let mut apply_input = schema(schemars::schema_for!(effect::EffectApplyInput));
    apply_input["properties"]["path"] = effect_path_schema();
    apply_input["properties"]["typed"]["maxItems"] = json!(effect::MAX_TYPED_CHANGES);
    for digest in ["expected_base", "expected_state"] {
        apply_input["properties"][digest] = json!({"type":"string","pattern":"^[0-9a-f]{64}$"});
    }
    let mut plan = semantic_descriptor(
        "driver.blender.effect.plan",
        "Replay the difference between two workspace .blend files as typed semantic changes and report what remains opaque; replaces the open document without saving",
        plan_input,
        schema(schemars::schema_for!(effect::EffectPlanReport)),
        Risk::Mutating,
        Idempotency::Idempotent,
    );
    plan.descriptor.timeout_ms = 300_000;
    plan.tags.push("effect-replay".into());
    let mut apply = semantic_descriptor(
        "driver.blender.effect.apply",
        "Apply a replayed typed plan to a workspace .blend file, verify the result before saving, and confirm it after reopening; replaces the open document, and refuses files larger than the snapshot budget",
        apply_input,
        schema(schemars::schema_for!(effect::EffectApplyReport)),
        Risk::Destructive,
        Idempotency::NonIdempotent,
    );
    apply.descriptor.timeout_ms = 300_000;
    apply.tags.push("effect-replay".into());
    vec![plan, apply]
}

/// Read-only coverage map of the open file for teams adopting Semwright on an existing project.
fn adoption_capability() -> Capability {
    let text = json!({"type":"string","maxLength":1024});
    let scalar = json!({"anyOf":[
        {"type":["boolean","number","string","null"]},
        {"type":"array","maxItems":16,"items":{"type":["boolean","number","string"]}}
    ]});
    let control = json!({"type":"object","properties":{
        "name":{"type":"string","maxLength":256},
        "source":{"enum":["custom_property","group_input","modifier_input"]},
        "type":{"type":"string","maxLength":256},
        "default":scalar.clone(),"min":scalar.clone(),"max":scalar,
        "group":{"type":"string","maxLength":256}
    },"required":["name","source","type"],"additionalProperties":false});
    let count = json!({"type":"integer","minimum":0});
    let mut capability = semantic_descriptor(
        "driver.blender.adoption.scan",
        "Map the open .blend file for adoption without changing it: typed datablocks, datablocks that also hold add-on data, drivers or script nodes, Python texts, and protected linked data",
        json!({"type":"object","properties":{
            "offset":{"type":"integer","minimum":0,"maximum":1000000},
            "max_entries":{"type":"integer","minimum":1,"maximum":4096}
        },"additionalProperties":false}),
        json!({"type":"object","properties":{
            "schema":{"const":"semwright-adoption-map/v1"},
            "app":{"const":"blender"},
            "blender_version":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"integer","minimum":0,"maximum":99}},
            "file":{"type":"string","maxLength":256},
            "complete":{"type":"boolean"},
            "enabled_addons":{"type":"array","maxItems":64,"items":{"type":"string","maxLength":256}},
            "summary":{"type":"object","properties":{
                "entries":count.clone(),"semantic":count.clone(),"partial":count.clone(),
                "code":count.clone(),"opaque":count.clone(),"protected":count.clone()
            },"required":["entries","semantic","partial","code","opaque","protected"],"additionalProperties":false},
            "omitted":count,
            "next_offset":{"type":["integer","null"],"minimum":1},
            "entries":{"type":"array","maxItems":4096,"items":{"type":"object","properties":{
                "path":{"type":"string","maxLength":600},
                "kind":{"type":"string","maxLength":64},
                "coverage":{"enum":["semantic","partial","code","opaque"]},
                "protected":{"type":"boolean"},
                "reason":text.clone(),
                "ops":{"type":"array","maxItems":32,"items":{"type":"string","pattern":"^(driver|governed)\\.blender\\."}},
                "controls":{"type":"array","maxItems":128,"items":control},
                "details":{"type":"object"}
            },"required":["path","kind","coverage","protected","reason","ops","controls","details"],"additionalProperties":false}},
            "rules":{"type":"array","maxItems":16,"items":text}
        },"required":["schema","app","blender_version","file","complete","enabled_addons","summary","omitted","next_offset","entries","rules"],"additionalProperties":false}),
        Risk::ReadOnly,
        Idempotency::ReadOnly,
    );
    capability.descriptor.timeout_ms = 120_000;
    capability.tags.push("adoption".into());
    capability
}

/// Read-only geometry questions, answered in `inspection.py` with bounded work.
fn inspection_capabilities() -> Vec<Capability> {
    const TIMEOUT_MS: u64 = 120_000;
    let count = || json!({"type":"integer","minimum":0});
    let point = || json!({"anyOf":[{"type":"array","minItems":3,"maxItems":3,"items":{"type":"number"}},{"type":"null"}]});
    let mut values = vec![
        semantic_descriptor(
            "driver.blender.mesh.audit",
            "Check a mesh for modeling faults: open edges, faces turned the wrong way, repeated or empty faces, vertices in the same place, loose parts, and UV layers that are empty or stretched. Measures the base mesh in its own units, without modifiers or Object scale",
            json!({"type":"object","properties":{
                "mesh_ref":semantic_ref_schema(),
                "tolerance":{"type":"number","minimum":0.0000001,"maximum":1000,"default":0.0001,"description":"Points nearer than this count as the same place, and faces thinner than this as having no area"}
            },"required":["mesh_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "ref":semantic_ref_schema(),"tolerance":{"type":"number"},
                "vertices":count(),"edges":count(),"faces":count(),"triangles":count(),"ngons":count(),"pieces":count(),
                "closed":{"type":"boolean","description":"Every edge that a face uses joins exactly two faces"},
                "findings":{"type":"array","maxItems":16,"items":{"type":"object","properties":{
                    "code":{"type":"string","maxLength":64},
                    "severity":{"enum":["warning","info"]},
                    "element":{"enum":["vertex","edge","face"]},
                    "count":count(),
                    "first":{"type":"array","maxItems":8,"items":count()},
                    "note":{"type":"string","maxLength":256}
                },"required":["code","severity","element","count","first","note"],"additionalProperties":false}},
                "uv_layers":{"type":"array","maxItems":8,"items":{"type":"object","properties":{
                    "name":{"type":"string","maxLength":256},
                    "faces_without_area":count(),"broken_corners":count(),"corners_outside_the_unit_square":count(),
                    "stretched_triangles":{"type":"integer","minimum":0,"description":"Triangles where the texture is drawn over 4 times longer in one direction than in the other"},
                    "worst_stretch":{"type":["number","null"]}
                },"required":["name","faces_without_area","broken_corners","corners_outside_the_unit_square","stretched_triangles","worst_stretch"],"additionalProperties":false}}
            },"required":["ref","tolerance","vertices","edges","faces","triangles","ngons","pieces","closed","findings","uv_layers"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.mesh.geometry.read",
            "Read the vertices, edges or faces of a base mesh, one page at a time, in the form that mesh.geometry.replace accepts",
            json!({"type":"object","properties":{
                "mesh_ref":semantic_ref_schema(),
                "domain":{"enum":["vertices","edges","faces"]},
                "offset":{"type":"integer","minimum":0,"maximum":2147483647,"default":0},
                "limit":{"type":"integer","minimum":1,"maximum":1000,"default":1000}
            },"required":["mesh_ref","domain"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "ref":semantic_ref_schema(),"domain":{"enum":["vertices","edges","faces"]},
                "offset":count(),"total":count(),
                "items":{"type":"array","maxItems":1000,"items":{"type":"array","minItems":2,"maxItems":8000,"items":{"type":"number"}}},
                "next_offset":{"type":["integer","null"],"minimum":0}
            },"required":["ref","domain","offset","total","items","next_offset"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
        semantic_descriptor(
            "driver.blender.object.distance",
            "Measure how far apart the surfaces of two Objects are, and say if they touch, cross or one holds the other. Uses mesh Objects where they are placed, with parents and scale, in Blender units. Refuses an Object with visible modifiers or shape keys unless base_shape is true, and one placed by a constraint, animation, driver or simulation",
            json!({"type":"object","properties":{
                "a_ref":semantic_ref_schema(),"b_ref":semantic_ref_schema(),
                "tolerance":{"type":"number","minimum":0.000001,"maximum":1000,"default":0.0001,"description":"Surfaces nearer than this touch, and crossings shallower than this count as touching"},
                "base_shape":{"type":"boolean","default":false,"description":"Measure the meshes without their modifiers and shape keys"}
            },"required":["a_ref","b_ref"],"additionalProperties":false}),
            json!({"type":"object","properties":{
                "a_ref":semantic_ref_schema(),"b_ref":semantic_ref_schema(),
                "relation":{"enum":["apart","touching","crossing","inside","unknown"],"description":"Crossing also covers solids that share space with flush sides. Inside means that one is within the other, flush sides included"},
                "settled":{"type":"boolean","description":"False when the work limit was reached before the relation was certain"},
                "tolerance":{"type":"number"},
                "precision":{"type":"number","description":"Rounding error of the measurement at this scale"},
                "distance":{"type":"number","minimum":0},
                "distance_at_least":{"type":"number","minimum":0,"description":"Equal to distance unless the work limit was reached"},
                "inside":{"enum":["a_in_b","b_in_a",null],"description":"A whole separate part of one is within the closed surface of the other"},
                "inside_checked":{"type":"boolean","description":"False when it is not known whether one holds the other"},
                "point_a":point(),"point_b":point()
            },"required":["a_ref","b_ref","relation","settled","tolerance","precision","distance","distance_at_least","inside","inside_checked","point_a","point_b"],"additionalProperties":false}),
            Risk::ReadOnly,
            Idempotency::ReadOnly,
        ),
    ];
    for value in &mut values {
        value.descriptor.timeout_ms = TIMEOUT_MS;
    }
    values
}

/// One fixed professional operation. The operator, its context and every argument outside the
/// typed schema are fixed inside the Blender runtime (`operations.py`); nothing here selects an
/// operator by name.
fn operation_descriptor(
    name: &str,
    description: &str,
    input_schema: Value,
    output_schema: Value,
    risk: Risk,
    timeout_ms: u64,
) -> Capability {
    let idempotency = if risk == Risk::Destructive {
        Idempotency::Destructive
    } else {
        Idempotency::NonIdempotent
    };
    let mut capability = semantic_descriptor(
        name,
        description,
        input_schema,
        output_schema,
        risk,
        idempotency,
    );
    capability.descriptor.timeout_ms = timeout_ms;
    capability.tags.push("operation".into());
    capability
}

fn operation_object_input(properties: Value, required: &[&str]) -> Value {
    let mut all = json!({"object_ref":semantic_ref_schema()});
    if let (Some(all), Some(extra)) = (all.as_object_mut(), properties.as_object()) {
        all.extend(extra.clone());
    }
    let mut needed = vec!["object_ref"];
    needed.extend_from_slice(required);
    json!({"type":"object","properties":all,"required":needed,"additionalProperties":false})
}

fn operation_output(properties: Value, required: &[&str]) -> Value {
    let mut all = json!({"ref":semantic_ref_schema(),"changed":{"const":true},"generation":{"type":"integer","minimum":1}});
    if let (Some(all), Some(extra)) = (all.as_object_mut(), properties.as_object()) {
        all.extend(extra.clone());
    }
    let mut needed = vec!["ref", "changed", "generation"];
    needed.extend_from_slice(required);
    json!({"type":"object","properties":all,"required":needed,"additionalProperties":false})
}

fn operation_capabilities() -> Vec<Capability> {
    const GEOMETRY_TIMEOUT_MS: u64 = 120_000;
    const BAKE_TIMEOUT_MS: u64 = 300_000;
    let counts = json!({"type":"object","properties":{
        "vertices":{"type":"integer","minimum":0},"edges":{"type":"integer","minimum":0},"faces":{"type":"integer","minimum":0}
    },"required":["vertices","edges","faces"],"additionalProperties":false});
    let name = json!({"type":"string","maxLength":128});
    let layer = json!({"type":"string","minLength":1,"maxLength":128});
    let vector = json!({"type":"array","minItems":3,"maxItems":3,"items":{"type":"number"}});
    let geometry = |extra: Value, required: &[&str]| {
        let mut properties = json!({"before":counts.clone(),"after":counts.clone()});
        if let (Some(all), Some(extra)) = (properties.as_object_mut(), extra.as_object()) {
            all.extend(extra.clone());
        }
        let mut needed = vec!["before", "after"];
        needed.extend_from_slice(required);
        operation_output(properties, &needed)
    };
    let refs = json!({"type":"array","minItems":1,"maxItems":64,"items":semantic_ref_schema()});
    vec![
        operation_descriptor(
            "driver.blender.modifier.apply",
            "Apply one Object modifier to its single-user Mesh data, making the result permanent",
            json!({"type":"object","properties":{"ref":semantic_ref_schema()},"required":["ref"],"additionalProperties":false}),
            geometry(
                json!({"modifier":name.clone(),"type":{"type":"string","maxLength":64},"was_first":{"type":"boolean"}}),
                &["modifier", "type", "was_first"],
            ),
            Risk::Destructive,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.mesh.boolean",
            "Cut, merge or intersect a Mesh Object with another Mesh Object and keep the result as geometry",
            operation_object_input(
                json!({
                    "operand_ref":semantic_ref_schema(),
                    "operation":{"type":"string","enum":["UNION","DIFFERENCE","INTERSECT"]},
                    "solver":{"type":"string","enum":["EXACT","FAST","MANIFOLD"],"default":"EXACT"},
                    "operand_action":{"type":"string","enum":["KEEP","HIDE"],"default":"KEEP"}
                }),
                &["operand_ref", "operation"],
            ),
            geometry(
                json!({"operand_ref":semantic_ref_schema(),"operation":{"type":"string","maxLength":16},"solver":{"type":"string","maxLength":16},"operand_hidden":{"type":"boolean"}}),
                &["operand_ref", "operation", "solver", "operand_hidden"],
            ),
            Risk::Destructive,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.mesh.remesh",
            "Rebuild a Mesh Object's topology with voxel or octree remeshing within a bounded grid",
            operation_object_input(
                json!({
                    "mode":{"type":"string","enum":["VOXEL","SHARP","SMOOTH","BLOCKS"],"default":"VOXEL"},
                    "voxel_size":{"type":"number","minimum":0.0001,"maximum":1000,"default":0.1},
                    "adaptivity":{"type":"number","minimum":0,"maximum":1,"default":0},
                    "octree_depth":{"type":"integer","minimum":1,"maximum":10,"default":4},
                    "scale":{"type":"number","minimum":0,"maximum":0.99,"default":0.9},
                    "sharpness":{"type":"number","minimum":0,"maximum":10,"default":1},
                    "remove_disconnected":{"type":"boolean","default":false},
                    "smooth_shading":{"type":"boolean","default":false}
                }),
                &[],
            ),
            geometry(json!({"mode":{"type":"string","maxLength":16}}), &["mode"]),
            Risk::Destructive,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.mesh.decimate",
            "Reduce a Mesh Object's polygon count by collapse ratio, un-subdivision or planar dissolve",
            operation_object_input(
                json!({
                    "mode":{"type":"string","enum":["COLLAPSE","UNSUBDIV","DISSOLVE"],"default":"COLLAPSE"},
                    "ratio":{"type":"number","minimum":0,"maximum":1,"default":0.5},
                    "iterations":{"type":"integer","minimum":1,"maximum":32,"default":1},
                    "angle_limit":{"type":"number","minimum":0,"maximum":std::f64::consts::PI,"default":0.0872665},
                    "use_symmetry":{"type":"boolean","default":false},
                    "symmetry_axis":{"type":"string","enum":["X","Y","Z"],"default":"X"},
                    "triangulate":{"type":"boolean","default":false}
                }),
                &[],
            ),
            geometry(json!({"mode":{"type":"string","maxLength":16}}), &["mode"]),
            Risk::Destructive,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.mesh.normals.recalculate",
            "Make a Mesh Object's face normals consistent, pointing outside or inside",
            operation_object_input(json!({"inside":{"type":"boolean","default":false}}), &[]),
            operation_output(
                json!({"inside":{"type":"boolean"},"faces":{"type":"integer","minimum":0}}),
                &["inside", "faces"],
            ),
            Risk::Mutating,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.mesh.shade.set",
            "Shade a Mesh Object smooth, flat or smooth by angle",
            operation_object_input(
                json!({
                    "mode":{"type":"string","enum":["SMOOTH","FLAT","SMOOTH_BY_ANGLE"]},
                    "angle":{"type":"number","minimum":0,"maximum":std::f64::consts::PI,"default":std::f64::consts::FRAC_PI_6},
                    "keep_sharp_edges":{"type":"boolean","default":true}
                }),
                &["mode"],
            ),
            operation_output(json!({"mode":{"type":"string","maxLength":16}}), &["mode"]),
            Risk::Mutating,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.mesh.merge_by_distance",
            "Merge a Mesh Object's vertices that lie within a distance of each other",
            operation_object_input(
                json!({"distance":{"type":"number","minimum":0,"maximum":10,"default":0.0001}}),
                &[],
            ),
            geometry(
                json!({"removed_vertices":{"type":"integer","minimum":0}}),
                &["removed_vertices"],
            ),
            Risk::Destructive,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.mesh.triangulate",
            "Convert every quad and n-gon of a Mesh Object into triangles",
            operation_object_input(
                json!({
                    "quad_method":{"type":"string","enum":["BEAUTY","FIXED","ALTERNATE","SHORT_EDGE","LONG_EDGE"],"default":"BEAUTY"},
                    "ngon_method":{"type":"string","enum":["BEAUTY","EAR_CLIP"],"default":"BEAUTY"}
                }),
                &[],
            ),
            geometry(json!({}), &[]),
            Risk::Destructive,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.mesh.separate",
            "Split a Mesh Object into new Objects by loose parts or by material",
            operation_object_input(
                json!({"mode":{"type":"string","enum":["LOOSE","MATERIAL"],"default":"LOOSE"}}),
                &[],
            ),
            operation_output(
                json!({"created":{"type":"array","maxItems":1024,"items":{"type":"object","properties":{"ref":semantic_ref_schema(),"name":name.clone()},"required":["ref","name"],"additionalProperties":false}}}),
                &["created"],
            ),
            Risk::Destructive,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.object.join",
            "Join Mesh Objects into a target Mesh Object; the source Objects are removed",
            operation_object_input(json!({"source_refs":refs}), &["source_refs"]),
            geometry(
                json!({"joined":{"type":"array","maxItems":64,"items":name.clone()}}),
                &["joined"],
            ),
            Risk::Destructive,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.object.origin.set",
            "Move an Object's origin to its geometry median, bounds center or a world point without moving the geometry",
            operation_object_input(
                json!({
                    "mode":{"type":"string","enum":["GEOMETRY_MEDIAN","GEOMETRY_BOUNDS","POINT"]},
                    "point":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"number","minimum":-1000000,"maximum":1000000}}
                }),
                &["mode"],
            ),
            operation_output(
                json!({"mode":{"type":"string","maxLength":32},"location":vector.clone()}),
                &["mode", "location"],
            ),
            Risk::Mutating,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.object.transform.apply",
            "Bake an Object's location, rotation and/or scale into its data and reset them",
            operation_object_input(
                json!({
                    "location":{"type":"boolean","default":false},
                    "rotation":{"type":"boolean","default":true},
                    "scale":{"type":"boolean","default":true}
                }),
                &[],
            ),
            operation_output(
                json!({"location":vector.clone(),"rotation_euler":vector.clone(),"scale":vector}),
                &["location", "rotation_euler", "scale"],
            ),
            Risk::Mutating,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.object.convert.mesh",
            "Convert a Curve, Text, Surface or modified Mesh Object into plain Mesh geometry",
            operation_object_input(json!({}), &[]),
            operation_output(
                json!({"source_type":{"type":"string","maxLength":32},"after":counts.clone()}),
                &["source_type", "after"],
            ),
            Risk::Destructive,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.uv.unwrap",
            "Unwrap every face of a Mesh Object into an existing UV layer (angle based, conformal, minimum stretch or smart project)",
            operation_object_input(
                json!({
                    "method":{"type":"string","enum":["ANGLE_BASED","CONFORMAL","MINIMUM_STRETCH","SMART_PROJECT"],"default":"ANGLE_BASED"},
                    "uv_layer":layer.clone(),
                    "margin":{"type":"number","minimum":0,"maximum":1,"default":0.001},
                    "angle_limit":{"type":"number","minimum":0,"maximum":std::f64::consts::FRAC_PI_2,"default":1.15192},
                    "correct_aspect":{"type":"boolean","default":true},
                    "fill_holes":{"type":"boolean","default":true}
                }),
                &[],
            ),
            operation_output(
                json!({"uv_layer_ref":semantic_ref_schema(),"uv_layer":name.clone(),"method":{"type":"string","maxLength":32}}),
                &["uv_layer_ref", "uv_layer", "method"],
            ),
            Risk::Mutating,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.uv.pack",
            "Pack the UV islands of a Mesh Object's UV layer into the unit square",
            operation_object_input(
                json!({
                    "uv_layer":layer.clone(),
                    "margin":{"type":"number","minimum":0,"maximum":1,"default":0.001},
                    "rotate":{"type":"boolean","default":true}
                }),
                &[],
            ),
            operation_output(
                json!({"uv_layer_ref":semantic_ref_schema(),"uv_layer":name}),
                &["uv_layer_ref", "uv_layer"],
            ),
            Risk::Mutating,
            GEOMETRY_TIMEOUT_MS,
        ),
        operation_descriptor(
            "driver.blender.bake.texture",
            "Bake one Cycles pass of a Mesh Object (optionally from high-poly sources) into an Image datablock and pack it into the file",
            operation_object_input(
                json!({
                    "image_ref":semantic_ref_schema(),
                    "type":{"type":"string","enum":["COMBINED","AO","SHADOW","POSITION","NORMAL","UV","ROUGHNESS","EMIT","ENVIRONMENT","DIFFUSE","GLOSSY","TRANSMISSION"]},
                    "samples":{"type":"integer","minimum":1,"maximum":4096,"default":16},
                    "margin":{"type":"integer","minimum":0,"maximum":64,"default":16},
                    "uv_layer":layer,
                    "source_refs":{"type":"array","maxItems":16,"items":semantic_ref_schema()},
                    "cage_extrusion":{"type":"number","minimum":0,"maximum":10,"default":0},
                    "max_ray_distance":{"type":"number","minimum":0,"maximum":1000,"default":0},
                    "normal_space":{"type":"string","enum":["TANGENT","OBJECT"],"default":"TANGENT"},
                    "pass_filter":{"type":"array","maxItems":7,"uniqueItems":true,"items":{"type":"string","enum":["EMIT","DIRECT","INDIRECT","COLOR","DIFFUSE","GLOSSY","TRANSMISSION"]}}
                }),
                &["image_ref", "type"],
            ),
            operation_output(
                json!({
                    "image_ref":semantic_ref_schema(),"type":{"type":"string","maxLength":32},
                    "width":{"type":"integer","minimum":1,"maximum":65536},"height":{"type":"integer","minimum":1,"maximum":65536},
                    "packed":{"type":"boolean"}
                }),
                &["image_ref", "type", "width", "height", "packed"],
            ),
            Risk::Destructive,
            BAKE_TIMEOUT_MS,
        ),
    ]
}

fn capabilities() -> Result<Vec<Capability>> {
    let mut values = curated_capabilities()?;
    values.extend(introspection_capabilities());
    values.extend(semantic_capabilities());
    values.extend(inspection_capabilities());
    values.extend(operation_capabilities());
    values.extend(scene_work::capabilities()?);
    values.extend(authoring_runtime::capabilities());
    values.extend(effect_capabilities());
    values.push(adoption_capability());
    for value in &mut values {
        allow_session_start(&mut value.descriptor);
    }
    Ok(values)
}

/// The first command of a session also waits for Blender to start. The runner gives Blender up to
/// `BLENDER_STARTUP_LIMIT`; the seconds on top let its answer, or its reason, arrive.
const SESSION_START_MS: u64 = BLENDER_STARTUP_LIMIT.as_millis() as u64 + 5_000;
/// The longest a driver command may run.
const MAX_COMMAND_MS: u64 = 300_000;

/// The Broker and the Host stop a command when its descriptor says so, whichever part of it is
/// slow, so the descriptor has to include the start of Blender. Managed authoring keeps the
/// single budget that its plan is bound to.
fn allow_session_start(descriptor: &mut CommandDescriptor) {
    if !authoring_runtime::handles(&descriptor.name) {
        descriptor.timeout_ms = (descriptor.timeout_ms + SESSION_START_MS).min(MAX_COMMAND_MS);
    }
}

/// The time a command has once Blender is running, without the start it may have waited for.
fn work_ms(descriptor: &CommandDescriptor) -> u64 {
    if descriptor.timeout_ms < MAX_COMMAND_MS {
        descriptor.timeout_ms - SESSION_START_MS
    } else {
        MAX_COMMAND_MS
    }
}

fn capability(command: &str) -> Result<Capability> {
    capabilities()?
        .into_iter()
        .find(|capability| capability.descriptor.name == command)
        .ok_or_else(|| Error::new(ErrorCode::NotFound, "Blender capability is not registered"))
}
/// A write refused because the datablock it changes is used by several Objects. Names are
/// untrusted file content; the refusal bounds them and words the message.
fn shared_data_conflict(value: &Value) -> Result<Error> {
    serde_json::from_value::<semwright_types::SharedDataRefusal>(value.clone())
        .ok()
        .and_then(semwright_types::SharedDataRefusal::into_error)
        .ok_or_else(|| {
            Error::new(
                ErrorCode::ProtocolMismatch,
                "Blender shared-data refusal exceeds its fixed schema",
            )
        })
}

/// Fixed text for a refused call. The bridge sends only a code, so nothing from the file is quoted.
const REJECTED_MESSAGE: &str = "Blender rejected the typed operation";
const STALE_REFERENCE_MESSAGE: &str = "A reference or plan in this call is out of date because the Blender file changed after it was read. Look it up again and use the new one";

fn bridge_error(code: &str) -> Error {
    let code = bridge_error_code(code);
    let message = if code == ErrorCode::StaleReference {
        STALE_REFERENCE_MESSAGE
    } else {
        REJECTED_MESSAGE
    };
    Error::new(code, message)
}

/// A save refused because the file on disk is not the one this session last read.
fn file_refusal(value: &Value) -> Result<Error> {
    serde_json::from_value::<semwright_types::FileRefusal>(value.clone())
        .map(semwright_types::FileRefusal::into_error)
        .map_err(|_| {
            Error::new(
                ErrorCode::ProtocolMismatch,
                "Blender file refusal exceeds its fixed schema",
            )
        })
}

fn bridge_error_code(value: &str) -> ErrorCode {
    match value {
        "NotFound" => ErrorCode::NotFound,
        "Conflict" => ErrorCode::Conflict,
        "InvalidArgument" => ErrorCode::InvalidArgument,
        "PolicyDenied" => ErrorCode::PolicyDenied,
        "Unsupported" => ErrorCode::Unsupported,
        "Timeout" => ErrorCode::Timeout,
        "StaleReference" => ErrorCode::StaleReference,
        "Unavailable" => ErrorCode::Unavailable,
        _ => ErrorCode::BackendFailed,
    }
}

/// The host no longer knows the session. Blender also answers `NotFound`, for a name that does not
/// exist, so the two must not share a code: one ends the session and the other must not.
fn session_gone(mut error: Error) -> Error {
    if error.code == ErrorCode::NotFound {
        error.code = ErrorCode::Unavailable;
    }
    error
}

/// Whether this failure means the Blender process can no longer be used. Closing it discards every
/// change the person or the agent has not saved, so an ordinary refusal never does, and neither does
/// a command that was cancelled or took too long: the Host lets Blender finish it.
fn ends_session(code: ErrorCode) -> bool {
    matches!(code, ErrorCode::Unavailable | ErrorCode::ProtocolMismatch)
}

fn session_arguments() -> Vec<RuntimeToolArg> {
    vec![
        RuntimeToolArg::Literal {
            value: "--blender".into(),
        },
        RuntimeToolArg::ToolPath {
            tool: BLENDER_TOOL.into(),
        },
        RuntimeToolArg::Literal {
            value: "--workspace".into(),
        },
        RuntimeToolArg::MountPath {
            mount: WORKSPACE_MOUNT.into(),
            relative: String::new(),
        },
        RuntimeToolArg::Literal {
            value: "--runtime".into(),
        },
        RuntimeToolArg::MountPath {
            mount: BLENDER_RUNTIME_MOUNT.into(),
            relative: String::new(),
        },
        RuntimeToolArg::Literal {
            value: "--scratch".into(),
        },
        RuntimeToolArg::MountPath {
            mount: SCRATCH_MOUNT.into(),
            relative: String::new(),
        },
        RuntimeToolArg::Literal {
            value: "--fontconfig".into(),
        },
        RuntimeToolArg::MountPath {
            mount: FONT_CONFIG_MOUNT.into(),
            relative: String::new(),
        },
    ]
}

fn session_request(command: &str, args: &Value) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(&json!({"command":command,"args":args}))?;
    if payload.len() > MAX_REQUEST_BYTES {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "The call is larger than 256 KiB. Commands that take many numbers also read them from a .npy file",
        ));
    }
    Ok(payload)
}

fn decode_bridge_response(bytes: &[u8]) -> Result<Value> {
    if bytes.is_empty() || bytes.len() > 256 * 1024 {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Blender session response exceeds its bounded contract",
        ));
    }
    let response: Value = serde_json::from_slice(bytes).map_err(|_| {
        Error::new(
            ErrorCode::ProtocolMismatch,
            "Blender session response is not valid JSON",
        )
    })?;
    let object = response.as_object().ok_or_else(|| {
        Error::new(
            ErrorCode::ProtocolMismatch,
            "Blender session response must be an object",
        )
    })?;
    match object.get("ok").and_then(Value::as_bool) {
        Some(true) if object.len() == 2 && object.contains_key("data") => object
            .get("data")
            .cloned()
            .filter(Value::is_object)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Blender driver result must be an object",
                )
            }),
        Some(false) if object.len() == 2 && object.contains_key("error") => {
            let error = object
                .get("error")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Blender error response is malformed",
                    )
                })?;
            if error.get("code").and_then(Value::as_str) == Some("NativeTransportFailed") {
                if error.len() == 1 {
                    return Err(Error::new(
                        ErrorCode::BackendFailed,
                        "Native Blender transport failed; local diagnostics unavailable",
                    )
                    .uncertain());
                }
                let diagnostic = if error.len() == 2 {
                    error.get("diagnostic").cloned().and_then(|v| {
                        serde_json::from_value::<semwright_types::NativeDiagnostic>(v).ok()
                    })
                } else {
                    None
                };
                let diagnostic = diagnostic.filter(|d| d.is_valid()).ok_or_else(|| {
                    Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Invalid native failure diagnostic",
                    )
                    .uncertain()
                })?;
                let mut failure = Error::new(
                    ErrorCode::BackendFailed,
                    "Native Blender transport failed; bounded diagnostic retained",
                )
                .uncertain();
                failure.native_diagnostic = Some(Box::new(diagnostic));
                return Err(failure);
            }
            let code = error.get("code").and_then(Value::as_str).ok_or_else(|| {
                Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Blender error response lacks a code",
                )
            })?;
            if code == "Conflict"
                && error.len() == 2
                && let Some(shared) = error.get("shared")
            {
                return Err(shared_data_conflict(shared)?);
            }
            if code == "Conflict"
                && error.len() == 2
                && let Some(reason) = error.get("file")
            {
                return Err(file_refusal(reason)?);
            }
            if error.len() != 1 {
                return Err(Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Blender error response exceeds its fixed schema",
                ));
            }
            Err(bridge_error(code))
        }
        _ => Err(Error::new(
            ErrorCode::ProtocolMismatch,
            "Blender session response has an invalid envelope",
        )),
    }
}

// One monotonic budget covers the entire composition call, including session
// discovery already spent before the first authoring request. The enclosing
// Host descriptor/manifest remains authoritative; this does not enlarge it.
const COMPOSITION_REPLY_AND_CLOSE_RESERVE_MS: u64 = 8_000;

#[derive(Clone, Copy, Debug)]
struct NativeRequestDeadline {
    end: std::time::Instant,
}

impl NativeRequestDeadline {
    fn for_descriptor(start: std::time::Instant, descriptor_ms: u64) -> Result<Self> {
        let usable_ms = descriptor_ms
            .checked_sub(COMPOSITION_REPLY_AND_CLOSE_RESERVE_MS)
            .filter(|value| *value != 0)
            .ok_or_else(|| Error::invalid("composition timeout has no bounded native budget"))?;
        let end = start
            .checked_add(Duration::from_millis(usable_ms))
            .ok_or_else(|| Error::invalid("composition deadline cannot be represented"))?;
        Ok(Self { end })
    }

    fn timeout_ms(&self, requested_ms: u64) -> Result<u64> {
        self.timeout_ms_at(std::time::Instant::now(), requested_ms)
    }

    fn timeout_ms_at(&self, now: std::time::Instant, requested_ms: u64) -> Result<u64> {
        let remaining_ms = self.end.saturating_duration_since(now).as_millis();
        // Do not round a sub-millisecond remainder up: exchange's defensive
        // minimum must never turn an expired composition into another request.
        if remaining_ms == 0 || requested_ms == 0 {
            return Err(Error::new(
                ErrorCode::Timeout,
                "composition native budget exhausted; no further request was sent",
            ));
        }
        Ok(remaining_ms.min(u128::from(requested_ms)) as u64)
    }
}

// Only a Timeout observed from the Host transport invalidates this handle.
// A local budget rejection occurs before the callback, and a typed native
// rejection arrives inside a successful frame and cannot set this marker.
async fn bounded_native_request<F, Fut>(
    deadline: &NativeRequestDeadline,
    requested_ms: u64,
    transport_timed_out: &AtomicBool,
    exchange: F,
) -> Result<Value>
where
    F: FnOnce(u64) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<u8>>>,
{
    let timeout_ms = deadline.timeout_ms(requested_ms)?;
    let response = exchange(timeout_ms).await;
    if response
        .as_ref()
        .is_err_and(|error| error.code == ErrorCode::Timeout)
    {
        transport_timed_out.store(true, Ordering::Relaxed);
    }
    decode_bridge_response(&response?)
}

// This wrapper carries no filesystem or process authority; all exchange and cleanup use
// the authenticated Execute context and its opaque Host-owned runtime handle.
struct NativeSession<'a> {
    context: &'a DriverExecutionContext,
    session: &'a RuntimeToolSession,
    deadline: NativeRequestDeadline,
    transport_timed_out: AtomicBool,
}
impl NativeSession<'_> {
    async fn request(&self, command: &str, args: Value, seconds: u64) -> Result<Value> {
        bounded_native_request(
            &self.deadline,
            seconds.saturating_mul(1000),
            &self.transport_timed_out,
            |timeout_ms| {
                BlenderDriver::exchange_transport(
                    self.context,
                    self.session,
                    command,
                    args,
                    timeout_ms,
                )
            },
        )
        .await
    }
    async fn close(&self) -> Result<()> {
        self.context.close_runtime_tool_session(self.session).await
    }
}

/// Effect plan/apply bridge. Effect commands keep their own per-call bounds and do
/// not share the composition deadline used by managed authoring.
struct EffectSession<'a> {
    context: &'a DriverExecutionContext,
    session: &'a RuntimeToolSession,
}

#[async_trait]
impl effect::EffectBridge for EffectSession<'_> {
    async fn call(&self, command: &str, args: Value) -> Result<Value> {
        self.context.check_cancelled()?;
        let seconds: u64 = if command == "driver.blender.semantic.state" {
            120
        } else {
            62
        };
        // Its changes are part of the replay, so no session that ends keeps a copy of them.
        BlenderDriver::exchange(
            self.context,
            self.session,
            "driver.blender._effect.call",
            json!({"command":command,"args":args}),
            seconds.saturating_mul(1000),
        )
        .await
    }
}

async fn execute_effect(channel: &EffectSession<'_>, command: &str, args: Value) -> Result<Value> {
    match command {
        "driver.blender.effect.plan" => {
            let input: effect::EffectPlanInput = serde_json::from_value(args)?;
            Ok(serde_json::to_value(
                effect::plan(channel, &input.base, &input.target).await?,
            )?)
        }
        "driver.blender.effect.apply" => {
            let input: effect::EffectApplyInput = serde_json::from_value(args)?;
            if input.typed.len() > effect::MAX_TYPED_CHANGES {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Typed plan exceeds the bounded apply budget",
                ));
            }
            Ok(serde_json::to_value(
                effect::apply(
                    channel,
                    &input.path,
                    &input.typed,
                    &input.expected_base,
                    &input.expected_state,
                )
                .await?,
            )?)
        }
        _ => Err(Error::new(
            ErrorCode::NotFound,
            "Blender effect command is not registered",
        )),
    }
}

fn certified_series_labels() -> Vec<String> {
    CERTIFIED_BLENDER_SERIES
        .iter()
        .map(|[major, minor]| format!("{major}.{minor}"))
        .collect()
}

/// What one Blender session can do, decided once from its probed summary.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RuntimeProfile {
    version: [u64; 3],
    version_string: String,
    certified: bool,
    /// Probed features this Blender lacks; their operation families are disabled.
    missing: Vec<String>,
}

impl RuntimeProfile {
    fn from_summary(summary: &Value) -> Result<Self> {
        let version = summary
            .get("version")
            .and_then(Value::as_array)
            .filter(|values| values.len() == 3)
            .and_then(|values| {
                Some([
                    values[0].as_u64()?,
                    values[1].as_u64()?,
                    values[2].as_u64()?,
                ])
            })
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Blender summary omitted its bounded semantic version",
                )
            })?;
        let [major, minor, patch] = version;
        if version < MINIMUM_BLENDER_VERSION {
            let [min_major, min_minor, _] = MINIMUM_BLENDER_VERSION;
            return Err(Error::unavailable(format!(
                "Blender {major}.{minor}.{patch} is older than {min_major}.{min_minor}, the oldest version Semwright supports; install Blender {}",
                certified_series_labels().join(" or ")
            )));
        }
        let features = summary
            .get("features")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Blender summary omitted its runtime feature probe",
                )
            })?;
        let mut missing = Vec::new();
        for (_, feature, _) in RUNTIME_FEATURES {
            if features.get(feature).and_then(Value::as_bool) != Some(true)
                && !missing.iter().any(|known| known == feature)
            {
                missing.push(feature.to_owned());
            }
        }
        let version_string = summary
            .get("version_string")
            .and_then(Value::as_str)
            .filter(|value| value.len() <= 128 && !value.chars().any(char::is_control))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{major}.{minor}.{patch}"));
        Ok(Self {
            version,
            version_string,
            certified: CERTIFIED_BLENDER_SERIES.contains(&[major, minor]),
            missing,
        })
    }

    fn label(&self) -> String {
        let [major, minor, patch] = self.version;
        format!("Blender {major}.{minor}.{patch}")
    }

    fn warning(&self) -> String {
        let mut text = format!(
            "{} is not a certified version (certified: {}); operations run after a feature probe",
            self.label(),
            certified_series_labels().join(", ")
        );
        if !self.missing.is_empty() {
            text.push_str(&format!(
                "; disabled because this Blender lacks them: {}",
                self.missing.join(", ")
            ));
        }
        text
    }

    /// Refuses a command whose operation family needs an API this Blender lacks.
    fn check_command(&self, command: &str) -> Result<()> {
        for (prefix, feature, description) in RUNTIME_FEATURES {
            if command.starts_with(prefix) && self.missing.iter().any(|known| known == feature) {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    format!(
                        "{command} needs {description}, which {} does not provide; Blender {} supports it",
                        self.label(),
                        certified_series_labels().join(" and ")
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Names the uncertified version in a failure so it is never mistaken for a certified result.
    fn annotate(&self, mut error: Error) -> Error {
        if !self.certified
            && !matches!(
                error.code,
                ErrorCode::InvalidArgument
                    | ErrorCode::PolicyDenied
                    | ErrorCode::PermissionDenied
                    | ErrorCode::ConsentRequired
                    | ErrorCode::Cancelled
            )
        {
            error.message = format!(
                "{} (ran on {}, which is not certified; the failure may be version-related)",
                error.message,
                self.label()
            );
        }
        error
    }

    fn support(&self) -> Value {
        json!({
            "certified":self.certified,
            "certified_versions":certified_series_labels(),
            "disabled_features":self.missing,
        })
    }
}

struct BlenderDriver {
    sessions: BTreeMap<String, RuntimeToolSession>,
    runtimes: BTreeMap<String, RuntimeProfile>,
    authoring: BTreeMap<String, authoring_runtime::State>,
}

impl BlenderDriver {
    async fn start() -> Result<Self> {
        Ok(Self {
            sessions: BTreeMap::new(),
            runtimes: BTreeMap::new(),
            authoring: BTreeMap::new(),
        })
    }

    async fn exchange(
        context: &DriverExecutionContext,
        session: &RuntimeToolSession,
        command: &str,
        args: Value,
        timeout_ms: u64,
    ) -> Result<Value> {
        let response =
            Self::exchange_transport(context, session, command, args, timeout_ms).await?;
        decode_bridge_response(&response)
    }

    async fn exchange_transport(
        context: &DriverExecutionContext,
        session: &RuntimeToolSession,
        command: &str,
        args: Value,
        timeout_ms: u64,
    ) -> Result<Vec<u8>> {
        let payload = session_request(command, &args)?;
        context
            .runtime_tool_session_request(
                session,
                payload,
                Duration::from_millis(timeout_ms.max(1)),
            )
            .await
            .map_err(session_gone)
    }

    async fn ensure_session(
        &mut self,
        context: &DriverExecutionContext,
        deadline: Option<&NativeRequestDeadline>,
    ) -> Result<RuntimeToolSession> {
        if let Some(session) = self.sessions.get(context.session()) {
            return Ok(session.clone());
        }
        let session = context
            .start_runtime_tool_session_args(
                SESSION_RUNNER_TOOL,
                session_arguments(),
                MAX_TOOL_SESSION_IDLE,
                Some(RuntimeToolCwd {
                    mount: SCRATCH_MOUNT.into(),
                    relative: String::new(),
                }),
            )
            .await?;

        let summary = match async {
            let timeout_ms = match deadline {
                Some(deadline) => deadline.timeout_ms(SESSION_START_MS)?,
                None => SESSION_START_MS,
            };
            Self::exchange(
                context,
                &session,
                "driver.blender.introspect.summary",
                json!({}),
                timeout_ms,
            )
            .await
        }
        .await
        {
            Ok(summary) => summary,
            Err(error) => {
                let _ = context.close_runtime_tool_session(&session).await;
                return Err(error);
            }
        };
        let profile = match RuntimeProfile::from_summary(&summary) {
            Ok(profile) => profile,
            Err(error) => {
                let _ = context.close_runtime_tool_session(&session).await;
                return Err(error);
            }
        };
        if !profile.certified {
            eprintln!("{}", profile.warning());
        }
        self.sessions
            .insert(context.session().to_owned(), session.clone());
        self.runtimes.insert(context.session().to_owned(), profile);
        Ok(session)
    }

    fn validate_call(command: &str, digest: &str, args: &Value) -> Result<Capability> {
        let capability = capability(command)?;
        if descriptor_digest(&capability.descriptor)? != digest {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Blender capability descriptor changed",
            ));
        }
        let input =
            jsonschema::validator_for(&capability.descriptor.input_schema).map_err(|_| {
                Error::new(ErrorCode::Internal, "Invalid embedded Blender input schema")
            })?;
        if !input.is_valid(args) {
            return Err(Error::invalid(
                "Blender capability arguments do not match the strict schema",
            ));
        }
        Ok(capability)
    }

    fn validate_output(capability: &Capability, value: &Value) -> Result<()> {
        let output =
            jsonschema::validator_for(&capability.descriptor.output_schema).map_err(|_| {
                Error::new(
                    ErrorCode::Internal,
                    "Invalid embedded Blender output schema",
                )
            })?;
        if output.iter_errors(value).next().is_some() {
            return Err(Error::new(
                ErrorCode::PluginProtocolError,
                "Blender driver produced output outside its descriptor schema",
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl Driver for BlenderDriver {
    fn id(&self) -> &str {
        DRIVER_ID
    }

    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    fn interfaces(&self) -> DriverInterfaces {
        DriverInterfaces {
            cooperative_cancellation: true,
            progress: true,
            health: true,
            host_tools: std::env::var_os("SEMWRIGHT_DRIVER_HOST_TOOLS").is_some(),
            ..DriverInterfaces::default()
        }
    }

    async fn capabilities(&mut self) -> Result<Vec<Capability>> {
        capabilities()
    }

    async fn execute(&mut self, command: &str, digest: &str, args: Value) -> Result<Value> {
        let _ = Self::validate_call(command, digest, &args)?;
        Err(Error::new(
            ErrorCode::Unsupported,
            "Blender execution requires a protocol-v8 Host-owned runtime-tool session",
        ))
    }

    async fn execute_with_context(
        &mut self,
        command: &str,
        digest: &str,
        args: Value,
        context: DriverExecutionContext,
    ) -> Result<Value> {
        let started = std::time::Instant::now();
        context.check_cancelled()?;
        let capability = Self::validate_call(command, digest, &args)?;
        if self
            .authoring
            .get(context.session())
            .is_some_and(authoring_runtime::State::poisoned)
        {
            return Err(Error::unavailable(
                "Native attempt has an uncertain outcome; reconnect and reconcile",
            ));
        }
        let deadline = if authoring_runtime::handles(command) {
            Some(NativeRequestDeadline::for_descriptor(
                started,
                capability.descriptor.timeout_ms,
            )?)
        } else {
            None
        };
        let session = self.ensure_session(&context, deadline.as_ref()).await?;
        let profile = self
            .runtimes
            .get(context.session())
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Internal,
                    "Blender session has no probed runtime profile",
                )
            })?;
        profile.check_command(command)?;
        if let Some(deadline) = deadline {
            let channel = NativeSession {
                context: &context,
                session: &session,
                deadline,
                transport_timed_out: AtomicBool::new(false),
            };
            let state = self
                .authoring
                .entry(context.session().to_owned())
                .or_default();
            let result =
                authoring_runtime::execute(state, &channel, command, digest, args, &context).await;
            let poisoned = state.poisoned();
            let transport_timed_out = channel.transport_timed_out.load(Ordering::Relaxed);
            if poisoned || transport_timed_out {
                self.sessions.remove(context.session());
                self.runtimes.remove(context.session());
            }
            if transport_timed_out && !poisoned {
                // apply's unknown-outcome branch already attempted its one close.
                // An observation timeout also discards the reaped or uncertain
                // handle; this cleanup never retries the authoring operation.
                let _ = channel.close().await;
            }
            let value = result.map_err(|error| profile.annotate(error))?;
            Self::validate_output(&capability, &value)?;
            return Ok(value);
        }
        let result = if command.starts_with("driver.blender.effect.") {
            let channel = EffectSession {
                context: &context,
                session: &session,
            };
            execute_effect(&channel, command, args).await
        } else if scene_work::is_stepped(command) {
            let channel = EffectSession {
                context: &context,
                session: &session,
            };
            let until = started + Duration::from_millis(capability.descriptor.timeout_ms);
            scene_work::run(&channel, command, args, until).await
        } else {
            Self::exchange(
                &context,
                &session,
                command,
                args,
                work_ms(&capability.descriptor),
            )
            .await
        };
        let value = match result {
            Ok(value) => value,
            Err(error) if ends_session(error.code) => {
                self.sessions.remove(context.session());
                self.runtimes.remove(context.session());
                let _ = context.close_runtime_tool_session(&session).await;
                return Err(profile.annotate(error));
            }
            Err(error) => return Err(profile.annotate(error)),
        };
        let value = if command == "driver.blender.introspect.summary" {
            let mut value = value;
            if let Some(object) = value.as_object_mut() {
                object.insert("support".into(), profile.support());
            }
            value
        } else {
            value
        };
        Self::validate_output(&capability, &value)?;
        Ok(value)
    }

    /// The Host closed Blender because the user session that had it open is over.
    async fn tool_session_ended(&mut self, session: &RuntimeToolSession) {
        self.sessions.retain(|user, open| {
            let over = open == session;
            if over {
                self.runtimes.remove(user);
                self.authoring.remove(user);
            }
            !over
        });
    }

    async fn health(&mut self) -> Result<Value> {
        let host_tools = std::env::var_os("SEMWRIGHT_DRIVER_HOST_TOOLS").is_some();
        Ok(json!({
            "healthy":host_tools,
            "runtime":"host-managed-v8",
            "sessions":self.sessions.len(),
            "version":self.runtimes.values().next().map(|profile| profile.version_string.clone()),
            "certified":self.runtimes.values().next().map(|profile| profile.certified),
            "certified_versions":certified_series_labels(),
            "disabled_features":self.runtimes.values().next().map(|profile| profile.missing.clone()).unwrap_or_default(),
            "arbitrary_python":false,
            "generic_operator_invoke":false
        }))
    }
}

#[tokio::main]
async fn main() {
    let result = match BlenderDriver::start().await {
        Ok(driver) => serve(driver).await,
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(error.exit_code());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_does_not_exist_keeps_the_session_and_a_lost_session_ends_it() {
        for code in [
            "NotFound",
            "Conflict",
            "InvalidArgument",
            "PolicyDenied",
            "Unsupported",
        ] {
            let reply = serde_json::to_vec(&json!({"ok":false,"error":{"code":code}})).unwrap();
            let error = decode_bridge_response(&reply).unwrap_err();
            assert_eq!(format!("{:?}", error.code), code);
            assert!(!ends_session(error.code), "{code} must not close Blender");
        }
        let gone = session_gone(Error::new(ErrorCode::NotFound, "unknown session"));
        assert_eq!(gone.code, ErrorCode::Unavailable);
        assert!(ends_session(gone.code));
        assert!(ends_session(ErrorCode::ProtocolMismatch));
        for code in [ErrorCode::Timeout, ErrorCode::Cancelled] {
            assert!(!ends_session(
                session_gone(Error::new(code, "transport")).code
            ));
        }
    }

    fn summary_for(version: [u64; 3], missing: &[&str]) -> Value {
        let features: serde_json::Map<String, Value> = RUNTIME_FEATURES
            .iter()
            .map(|(_, feature, _)| ((*feature).to_owned(), json!(!missing.contains(feature))))
            .collect();
        json!({
            "version":version,
            "version_string":format!("{}.{}.{}", version[0], version[1], version[2]),
            "rna_types":2000,"operator_categories":40,"operators":2000,
            "available_addons":20,"enabled_addons":10,
            "features":features,
            "arbitrary_python":false,"generic_operator_invoke":false
        })
    }

    #[test]
    fn certified_series_run_without_restrictions() {
        for version in [[4, 5, 14], [4, 5, 17], [5, 3, 1]] {
            let profile = RuntimeProfile::from_summary(&summary_for(version, &[])).unwrap();
            assert!(profile.certified, "{version:?}");
            assert!(profile.missing.is_empty());
            profile
                .check_command("driver.blender.grease.layer.add")
                .unwrap();
            let error = profile.annotate(Error::new(ErrorCode::BackendFailed, "boom"));
            assert_eq!(error.message, "boom");
        }
    }

    #[test]
    fn uncertified_versions_start_and_gate_only_missing_families() {
        let profile = RuntimeProfile::from_summary(&summary_for(
            [4, 2, 23],
            &[
                "layered_actions",
                "modern_grease_pencil",
                "sequencer_strips",
            ],
        ))
        .unwrap();
        assert!(!profile.certified);
        assert_eq!(
            profile.missing,
            [
                "layered_actions",
                "modern_grease_pencil",
                "sequencer_strips"
            ]
        );
        let error = profile
            .check_command("driver.blender.action.slot.add")
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);
        assert!(
            error.message.contains("Blender 4.2.23"),
            "{}",
            error.message
        );
        assert!(error.message.contains("5.3 and 4.5"), "{}", error.message);
        profile
            .check_command("driver.blender.object.create")
            .unwrap();
        profile
            .check_command("driver.blender.semantic.state")
            .unwrap();
        assert!(profile.warning().contains("layered_actions"));

        let newer = RuntimeProfile::from_summary(&summary_for([6, 0, 0], &[])).unwrap();
        assert!(!newer.certified);
        newer
            .check_command("driver.blender.grease.layer.add")
            .unwrap();
        let failure = newer.annotate(Error::new(ErrorCode::BackendFailed, "Blender rejected it"));
        assert!(
            failure
                .message
                .contains("Blender 6.0.0, which is not certified")
        );
        let refusal = newer.annotate(Error::invalid("bad name"));
        assert_eq!(refusal.message, "bad name");
        assert_eq!(newer.support()["certified"], false);
    }

    #[test]
    fn too_old_or_unprobed_runtimes_are_refused() {
        let error = RuntimeProfile::from_summary(&summary_for([4, 1, 1], &[])).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(
            error.message.contains("older than 4.2"),
            "{}",
            error.message
        );
        let mut summary = summary_for([5, 3, 1], &[]);
        summary.as_object_mut().unwrap().remove("features");
        assert_eq!(
            RuntimeProfile::from_summary(&summary).unwrap_err().code,
            ErrorCode::ProtocolMismatch
        );
    }

    #[test]
    fn every_gated_family_names_registered_capabilities() {
        let names: Vec<String> = capabilities()
            .unwrap()
            .into_iter()
            .map(|capability| capability.descriptor.name)
            .collect();
        for (prefix, _, _) in RUNTIME_FEATURES {
            assert!(
                names.iter().any(|name| name.starts_with(prefix)),
                "{prefix} gates no registered capability"
            );
        }
    }

    #[test]
    fn summary_schema_accepts_driver_support_block() {
        let capability = capability("driver.blender.introspect.summary").unwrap();
        let mut value = summary_for([5, 3, 1], &[]);
        let profile = RuntimeProfile::from_summary(&value).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("support".into(), profile.support());
        BlenderDriver::validate_output(&capability, &value).unwrap();
    }

    #[test]
    fn adoption_scan_only_suggests_registered_operations() {
        let names = capabilities()
            .unwrap()
            .into_iter()
            .map(|capability| capability.descriptor.name)
            .collect::<std::collections::BTreeSet<_>>();
        let governed: Vec<CommandDescriptor> = serde_json::from_str(LEGACY_DESCRIPTORS).unwrap();
        let governed = governed
            .into_iter()
            .map(|descriptor| descriptor.name)
            .filter(|name| name.starts_with("governed."))
            .collect::<std::collections::BTreeSet<_>>();
        let start = SEMANTIC_PY.find("# ADOPTION-OPS-BEGIN").unwrap();
        let end = SEMANTIC_PY.find("# ADOPTION-OPS-END").unwrap();
        let section = &SEMANTIC_PY[start..end];
        let mut checked = 0;
        for literal in section.split('"').skip(1).step_by(2) {
            if literal.starts_with("driver.blender.") {
                assert!(
                    names.contains(literal),
                    "{literal} is not a Blender capability"
                );
                checked += 1;
            } else if literal.starts_with("governed.") {
                assert!(
                    governed.contains(literal),
                    "{literal} is not a governed command"
                );
                checked += 1;
            }
        }
        assert!(checked > 20, "adoption op table was not found");
        let scan = capability("driver.blender.adoption.scan").unwrap();
        assert_eq!(scan.descriptor.risk, Risk::ReadOnly);
        assert!(scan.descriptor.dry_run);
    }

    #[test]
    fn curated_commands_are_migrated_without_generic_python_escape() {
        let capabilities = capabilities().unwrap();
        let names = capabilities
            .iter()
            .map(|capability| capability.descriptor.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert!(names.contains("driver.blender.object.create"));
        assert!(names.contains("driver.blender.export.glb"));
        assert!(names.contains("driver.blender.render"));
        assert!(names.contains("driver.blender.introspect.operator.describe"));
        assert!(names.contains("driver.blender.semantic.property.set"));
        assert!(names.contains("driver.blender.semantic.type.describe"));
        assert!(names.contains("driver.blender.semantic.datablock.copy"));
        assert!(!names.iter().any(|name| name.contains("python")));
        assert!(!names.iter().any(|name| name.ends_with("operator.invoke")));
        for capability in capabilities {
            assert_eq!(capability.descriptor.requires, [DRIVER_SCOPE]);
            assert_eq!(capability.descriptor.backends, [DRIVER_SCOPE]);
        }
    }

    #[test]
    fn the_first_command_can_wait_for_blender_to_start() {
        // Before this the Broker stopped a first read after ten seconds, while Blender was starting.
        assert!(u128::from(SESSION_START_MS) > BLENDER_STARTUP_LIMIT.as_millis());
        for capability in capabilities().unwrap() {
            let descriptor = &capability.descriptor;
            assert!(
                descriptor.timeout_ms <= MAX_COMMAND_MS,
                "{}",
                descriptor.name
            );
            if authoring_runtime::handles(&descriptor.name) {
                continue;
            }
            assert!(
                descriptor.timeout_ms >= SESSION_START_MS + 10_000,
                "{} leaves no time to start Blender",
                descriptor.name
            );
            // Waiting for the start does not give the command itself more time.
            assert!(
                work_ms(descriptor) + SESSION_START_MS == descriptor.timeout_ms
                    || descriptor.timeout_ms == MAX_COMMAND_MS,
                "{}",
                descriptor.name
            );
        }
        let read = capability("driver.blender.introspect.summary")
            .unwrap()
            .descriptor;
        assert_eq!(work_ms(&read), 10_000);
        let bake = capability("driver.blender.effect.apply")
            .unwrap()
            .descriptor;
        assert_eq!(work_ms(&bake), MAX_COMMAND_MS);
    }

    #[test]
    fn catalog_declares_generic_artifact_outputs() {
        let capabilities = capabilities().unwrap();
        let saved = capabilities
            .iter()
            .find(|capability| capability.descriptor.name == "driver.blender.file.save")
            .unwrap();
        assert!(saved.tags.iter().any(|tag| tag == "artifact-out:model/3d"));
        let exported = capabilities
            .iter()
            .find(|capability| capability.descriptor.name == "driver.blender.export.glb")
            .unwrap();
        assert!(
            exported
                .tags
                .iter()
                .any(|tag| tag == "artifact-out:model/3d")
        );
        let render = capabilities
            .iter()
            .find(|capability| capability.descriptor.name == "driver.blender.render")
            .unwrap();
        assert!(
            render
                .tags
                .iter()
                .any(|tag| tag == "artifact-out:image/raster")
        );
    }

    #[test]
    fn introspection_inputs_are_bounded() {
        for capability in introspection_capabilities() {
            let serialized = serde_json::to_string(&capability.descriptor.input_schema).unwrap();
            assert!(!serialized.contains("additionalProperties\":true"));
            assert!(capability.descriptor.risk == Risk::ReadOnly);
        }
    }

    #[test]
    fn semantic_catalog_is_unique_bounded_and_non_executable() {
        let catalog = capabilities().unwrap();
        let mut names = std::collections::BTreeSet::new();
        for capability in &catalog {
            assert!(
                names.insert(capability.descriptor.name.clone()),
                "duplicate Blender capability {}",
                capability.descriptor.name
            );
            assert_ne!(capability.descriptor.risk, Risk::CodeExecution);
            jsonschema::validator_for(&capability.descriptor.input_schema)
                .expect("Blender input schema must compile");
            jsonschema::validator_for(&capability.descriptor.output_schema)
                .expect("Blender output schema must compile");
        }
        let identity = semwright_types::ProviderIdentity::external(
            semwright_types::SourceKind::Driver,
            DRIVER_ID,
            env!("CARGO_PKG_VERSION"),
        )
        .unwrap();
        for capability in &catalog {
            capability.validate_for(&identity).unwrap_or_else(|error| {
                panic!(
                    "{} failed owner validation: {error}",
                    capability.descriptor.name
                )
            });
        }
        let digest = semwright_driver_sdk::capabilities_digest(&catalog).unwrap();
        let response = semwright_driver_sdk::Response::Capabilities {
            id: "b".repeat(64),
            capabilities: catalog,
            digest,
        };
        let bytes = semwright_protocol::encode(&response).unwrap();
        eprintln!(
            "Blender capability frame bytes={} budget={}",
            bytes.len(),
            semwright_types::MAX_FRAME
        );
        assert!(
            bytes.len() <= semwright_types::MAX_FRAME,
            "Blender catalog is {} bytes but protocol budget is {}",
            bytes.len(),
            semwright_types::MAX_FRAME
        );
        assert!(
            bytes.len() < 900_000,
            "Blender capability frame must preserve at least ~148 KiB protocol headroom"
        );
    }

    #[test]
    fn semantic_value_schema_accepts_integral_blender_floats_and_vectors() {
        let validator = jsonschema::validator_for(&semantic_value_schema()).unwrap();
        for value in [
            json!(1),
            json!(1.0),
            json!(0.5),
            json!([1.0, 2.0, 3.0]),
            json!([0.0, 0.25, 1.0]),
            json!("label"),
            json!(true),
        ] {
            assert!(
                validator.is_valid(&value),
                "semantic value rejected: {value}"
            );
        }
        assert!(!validator.is_valid(&Value::Null));
        assert!(!validator.is_valid(&json!({"x":1})));
    }

    #[test]
    fn mesh_initialize_is_non_sensitive_while_replace_stays_destructive() {
        let capabilities = semantic_capabilities();
        let initialize = capabilities
            .iter()
            .find(|capability| {
                capability.descriptor.name == "driver.blender.mesh.geometry.initialize"
            })
            .expect("mesh initialize capability");
        let replace = capabilities
            .iter()
            .find(|capability| capability.descriptor.name == "driver.blender.mesh.geometry.replace")
            .expect("mesh replace capability");

        assert_eq!(initialize.descriptor.risk, Risk::Mutating);
        assert_eq!(
            initialize.descriptor.idempotency,
            Idempotency::NonIdempotent
        );
        assert!(!initialize.descriptor.risk.sensitive());
        assert_eq!(replace.descriptor.risk, Risk::Destructive);
        assert_eq!(replace.descriptor.idempotency, Idempotency::Idempotent);
        assert!(replace.descriptor.risk.sensitive());
    }

    #[test]
    fn only_in_its_own_blender_a_session_opens_and_saves_without_asking_every_time() {
        let rows: Vec<CommandDescriptor> = serde_json::from_str(LEGACY_DESCRIPTORS).unwrap();
        for (name, asks_every_time) in [
            ("blender.file.open", false),
            ("blender.file.save_current", false),
            ("blender.file.save", true),
        ] {
            // The Blender a person has open.
            let theirs = rows.iter().find(|row| row.name == name).unwrap();
            assert_eq!(theirs.risk, Risk::Destructive, "{name}");
            assert!(theirs.interactive_consent, "{name}");
            let own = capability(&format!("driver.{name}")).unwrap().descriptor;
            let risk = if asks_every_time {
                Risk::Destructive
            } else {
                Risk::Mutating
            };
            assert_eq!(own.risk, risk, "driver.{name}");
            assert_eq!(own.interactive_consent, asks_every_time, "driver.{name}");
        }
    }

    #[test]
    fn semantic_state_is_read_only_portable_and_bounded() {
        let capability = capability("driver.blender.semantic.state").unwrap();
        assert_eq!(capability.descriptor.risk, Risk::ReadOnly);
        assert_eq!(capability.descriptor.idempotency, Idempotency::ReadOnly);
        let input = jsonschema::validator_for(&capability.descriptor.input_schema).unwrap();
        assert!(input.is_valid(&json!({})));
        assert!(input.is_valid(&json!({"detail":[{"root":"objects","name":"Cube"}]})));
        let nine: Vec<Value> = (0..9)
            .map(|index| json!({"root":"objects","name":format!("Cube{index}")}))
            .collect();
        assert!(!input.is_valid(&json!({ "detail": nine })));
        // Texts are compared by content, so their details can be read; layout data is never read.
        assert!(input.is_valid(&json!({"detail":[{"root":"texts","name":"script"}]})));
        assert!(!input.is_valid(&json!({"detail":[{"root":"screens","name":"Layout"}]})));
        assert!(!input.is_valid(&json!({"ref":"blender-rna/v1/objects/Q3ViZQ@1"})));

        // Fixture shaped like a real snapshot; values are illustrative, not observed.
        let digest = "a".repeat(64);
        let snapshot = json!({
            "schema":"blender-semantic-state/v2",
            "blender_version":[4,5,14],
            "generation":3,
            "complete":true,
            "ids":[{"root":"objects","name":"Cube","rna_type":"Object","values":digest,"relations":digest,"content":digest,"complete":true}],
            "details":[{
                "root":"objects","name":"Cube",
                "properties":{"location":[1.0,0.0,0.0],"hide_render":false},
                "pointers":{"parent":{"target":null,"writable":true},"data":{"target":{"root":"meshes","name":"Cube"},"writable":false},"library":{"target":"external","writable":false}},
                "collections":{"users_collection":{"members":[{"root":"collections","name":"Collection"}],"linkable":false}},
                "content":{"modifiers":digest,"material_slots":digest}
            }],
            "gaps":[]
        });
        let output = jsonschema::validator_for(&capability.descriptor.output_schema).unwrap();
        assert!(output.is_valid(&snapshot));
        let mut incomplete = snapshot.clone();
        incomplete["complete"] = json!(false);
        incomplete["gaps"] =
            json!(["collection_items at meshes/Room.vertex_colors[0].data (16384)"]);
        assert!(output.is_valid(&incomplete));
        let mut unnamed = snapshot.clone();
        unnamed.as_object_mut().unwrap().remove("gaps");
        assert!(
            !output.is_valid(&unnamed),
            "a snapshot always says what it could not read"
        );
        let mut with_ref = snapshot.clone();
        with_ref["ids"][0]["ref"] = json!("blender-rna/v1/objects/Q3ViZQ@3");
        assert!(
            !output.is_valid(&with_ref),
            "generation-bound refs are not portable between files"
        );
        let mut short_digest = snapshot;
        short_digest["ids"][0]["content"] = json!("abc");
        assert!(!output.is_valid(&short_digest));
    }

    #[test]
    fn effect_commands_are_bounded_and_classified_by_their_file_effect() {
        let plan = capability("driver.blender.effect.plan").unwrap();
        assert_eq!(plan.descriptor.risk, Risk::Mutating);
        let apply = capability("driver.blender.effect.apply").unwrap();
        assert_eq!(apply.descriptor.risk, Risk::Destructive);
        let plan_input = jsonschema::validator_for(&plan.descriptor.input_schema).unwrap();
        assert!(
            plan_input.is_valid(&json!({"base":"shadow/base.blend","target":"shadow/t.blend"}))
        );
        for invalid in [
            json!({"base":"/etc/base.blend","target":"t.blend"}),
            json!({"base":"base.txt","target":"t.blend"}),
            json!({"base":"base.blend"}),
            json!({"base":"base.blend","target":"t.blend","code":"import os"}),
        ] {
            assert!(!plan_input.is_valid(&invalid), "{invalid}");
        }
        let apply_input = jsonschema::validator_for(&apply.descriptor.input_schema).unwrap();
        let change = json!({"op":"set_property","id":{"root":"objects","name":"Cube"},"property":"location","value":[1.0,0.0,0.0]});
        let expected = "a".repeat(64);
        assert!(apply_input.is_valid(
            &json!({"path":"scene.blend","typed":[change.clone()],"expected_base":expected,"expected_state":expected})
        ));
        assert!(!apply_input.is_valid(
            &json!({"path":"scene.blend","typed":[{"op":"run_script","source":"x"}],"expected_base":expected,"expected_state":expected})
        ));
        assert!(!apply_input.is_valid(
            &json!({"path":"scene.blend","typed":[change.clone()],"expected_base":expected,"expected_state":"short"})
        ));
        let oversized: Vec<Value> = (0..=effect::MAX_TYPED_CHANGES)
            .map(|_| change.clone())
            .collect();
        assert!(
            !apply_input.is_valid(
                &json!({"path":"scene.blend","typed":oversized,"expected_base":expected,"expected_state":expected})
            )
        );
    }

    #[test]
    fn professional_operations_are_fixed_bounded_and_governed() {
        let operations = operation_capabilities();
        assert_eq!(operations.len(), 16);
        for capability in &operations {
            let name = &capability.descriptor.name;
            assert!(
                BRIDGE_PY.contains(&format!("\"{name}\": (operations.")),
                "{name} must be wired to one fixed bridge method"
            );
            assert!(
                capability.descriptor.risk.mutates(),
                "{name} must be governed as a mutation"
            );
            assert!(!capability.descriptor.dry_run);
            assert!(capability.descriptor.timeout_ms <= 300_000);
            let input = serde_json::to_string(&capability.descriptor.input_schema).unwrap();
            assert!(input.contains("\"additionalProperties\":false"), "{name}");
            for forbidden in ["\"operator\"", "\"filepath\"", "\"path\"", "\"script\""] {
                assert!(!input.contains(forbidden), "{name} exposes {forbidden}");
            }
        }
        for destructive in [
            "driver.blender.modifier.apply",
            "driver.blender.mesh.boolean",
            "driver.blender.object.join",
            "driver.blender.mesh.separate",
            "driver.blender.bake.texture",
        ] {
            let capability = operations
                .iter()
                .find(|capability| capability.descriptor.name == destructive)
                .unwrap();
            assert_eq!(capability.descriptor.risk, Risk::Destructive);
            assert!(capability.descriptor.risk.sensitive());
        }
        let wired = BRIDGE_PY.matches("\": (operations.").count();
        assert_eq!(
            wired,
            operations.len(),
            "bridge wires an operation without a descriptor"
        );
    }

    /// The outside check follows the references of a command. A change without one has to be
    /// listed in `parts.py`, or be one of the few whose reach is only known when it runs.
    #[test]
    fn the_outside_check_knows_every_change() {
        const ONLY_KNOWN_WHEN_IT_RUNS: [&str; 2] =
            ["driver.blender.effect.", "driver.blender.composition."];
        for capability in capabilities().unwrap() {
            let name = &capability.descriptor.name;
            if !capability.descriptor.risk.mutates()
                || ONLY_KNOWN_WHEN_IT_RUNS
                    .iter()
                    .any(|family| name.starts_with(family))
            {
                continue;
            }
            let follows_a_reference = capability.descriptor.input_schema["properties"]
                .as_object()
                .is_some_and(|properties| {
                    properties
                        .keys()
                        .any(|key| key == "ref" || key.ends_with("_ref") || key.ends_with("_refs"))
                });
            assert!(
                follows_a_reference || PARTS_PY.contains(&format!("\"{name}\"")),
                "parts.py does not know what {name} changes"
            );
        }
    }

    #[test]
    fn geometry_questions_only_read() {
        for capability in inspection_capabilities() {
            let descriptor = &capability.descriptor;
            assert_eq!(descriptor.risk, Risk::ReadOnly, "{}", descriptor.name);
            assert!(BRIDGE_PY.contains(&format!("command == \"{}\"", descriptor.name)));
            jsonschema::validator_for(&descriptor.input_schema).unwrap();
            jsonschema::validator_for(&descriptor.output_schema).unwrap();
        }
        for token in [
            "bpy.ops",
            "bpy.data",
            "foreach_set",
            "eval(",
            "exec(",
            "open(",
        ] {
            assert!(
                !INSPECTION_PY.contains(token),
                "inspection.py contains {token}"
            );
        }
    }

    #[test]
    fn professional_operations_call_only_reviewed_blender_operators() {
        let allowed = [
            "object.mode_set",
            "mesh.reveal",
            "mesh.select_all",
            "object.modifier_apply",
            "object.shade_smooth_by_angle",
            "object.join",
            "mesh.separate",
            "object.origin_set",
            "object.transform_apply",
            "object.convert",
            "uv.smart_project",
            "uv.unwrap",
            "uv.pack_islands",
            "object.bake",
        ];
        let mut seen = 0;
        for (index, _) in OPERATIONS_PY.match_indices("bpy.ops") {
            let rest = &OPERATIONS_PY[index + "bpy.ops".len()..];
            let identifier: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
                .collect();
            let identifier = identifier.trim_start_matches('.');
            assert!(
                allowed.contains(&identifier),
                "operations.py reaches unreviewed operator `bpy.ops{rest:.40}`"
            );
            seen += 1;
        }
        assert!(seen >= allowed.len());
        for token in [
            "eval(",
            "exec(",
            "__import__(",
            "subprocess",
            "os.system(",
            "getattr(self.bpy.ops",
            "filepath=",
        ] {
            assert!(
                !OPERATIONS_PY.contains(token),
                "operations.py contains {token}"
            );
        }
    }

    #[test]
    fn semantic_source_has_no_generic_python_or_operator_escape() {
        for token in [
            "eval(",
            "exec(",
            "__import__(",
            "subprocess",
            "os.system(",
            r#"generic_operator_invoke":true"#,
        ] {
            assert!(
                !SEMANTIC_PY.contains(token),
                "semantic substrate contains forbidden escape token {token}"
            );
        }
        assert!(!semantic_capabilities().iter().any(|capability| {
            capability.descriptor.name.contains("python")
                || capability.descriptor.name.ends_with("operator.invoke")
        }));
    }

    #[test]
    fn cycles_device_selection_has_finite_inputs_and_bounded_output() {
        let capability = curated_capabilities()
            .unwrap()
            .into_iter()
            .find(|row| row.descriptor.name == "driver.blender.render.settings")
            .unwrap();
        let input = &capability.descriptor.input_schema;
        assert_eq!(
            input["properties"]["device"]["enum"],
            json!(["CPU", "GPU", "BOTH", "AUTO"])
        );
        assert_eq!(
            input["properties"]["backend"]["enum"],
            json!(["AUTO", "CUDA", "OPTIX"])
        );
        assert_eq!(input["additionalProperties"], false);
        let output = &capability.descriptor.output_schema;
        assert_eq!(output["additionalProperties"], false);
        assert_eq!(output["properties"]["devices"]["maxItems"], 64);
        assert_eq!(
            output["properties"]["devices"]["items"]["additionalProperties"],
            false
        );
        assert_eq!(
            output["properties"]["devices"]["items"]["properties"]["id"]["maxLength"],
            256
        );
        assert_eq!(output["properties"]["fallback"]["maxLength"], 1024);
    }

    #[test]
    fn session_arguments_use_only_typed_host_refs() {
        let args = session_arguments();
        assert_eq!(args.len(), 10);
        assert!(args.iter().any(|arg| {
            matches!(
                arg,
                RuntimeToolArg::ToolPath { tool } if tool == BLENDER_TOOL
            )
        }));
        for mount in [
            WORKSPACE_MOUNT,
            BLENDER_RUNTIME_MOUNT,
            SCRATCH_MOUNT,
            FONT_CONFIG_MOUNT,
        ] {
            assert!(args.iter().any(|arg| {
                matches!(
                    arg,
                    RuntimeToolArg::MountPath { mount: name, relative }
                        if name == mount && relative.is_empty()
                )
            }));
        }
        let encoded = serde_json::to_string(&args).unwrap();
        assert!(!encoded.contains("/usr/bin"));
        assert!(!encoded.contains("/plugin/tools"));
    }

    #[test]
    fn bridge_response_envelope_is_strict() {
        let value = decode_bridge_response(br#"{"ok":true,"data":{"changed":true}}"#).unwrap();
        assert_eq!(value["changed"], true);

        let error =
            decode_bridge_response(br#"{"ok":false,"error":{"code":"NotFound"}}"#).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);

        for malformed in [
            br#"{"ok":true,"data":{},"extra":1}"#.as_slice(),
            br#"{"ok":false,"error":{"code":"NotFound","message":"leak"}}"#.as_slice(),
            br#"{"ok":true,"data":[]}"#.as_slice(),
        ] {
            assert!(decode_bridge_response(malformed).is_err());
        }
    }

    #[test]
    fn an_out_of_date_reference_says_to_look_it_up_again() {
        let failure = |code: &str| {
            let reply = json!({"ok": false, "error": {"code": code}});
            decode_bridge_response(&serde_json::to_vec(&reply).unwrap()).unwrap_err()
        };
        let stale = failure("StaleReference");
        assert_eq!(stale.code, ErrorCode::StaleReference);
        assert_eq!(stale.message, STALE_REFERENCE_MESSAGE);
        assert_eq!(failure("NotFound").message, REJECTED_MESSAGE);
    }

    #[test]
    fn shared_data_refusal_names_the_affected_objects() {
        let error = decode_bridge_response(
            br#"{"ok":false,"error":{"code":"Conflict","shared":{"rna_type":"Material","name":"Wood","objects":["Chair.001","Chair.002","Chair.003"],"count":3,"complete":true,"hint":"copy"}}}"#,
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(
            error.message,
            "Material 'Wood' is shared by 3 objects (Chair.001, Chair.002, Chair.003). To change only one user, give it its own copy with driver.blender.semantic.relation.single_user, or copy it with driver.blender.semantic.datablock.copy and assign the copy. Pass allow_shared: true to change all of them."
        );
        assert_eq!(error.candidates, ["Chair.001", "Chair.002", "Chair.003"]);

        let names = (0..8)
            .map(|i| format!("\"S.{i}\""))
            .collect::<Vec<_>>()
            .join(",");
        let many = format!(
            r#"{{"ok":false,"error":{{"code":"Conflict","shared":{{"rna_type":"Mesh","name":"Seat\nMesh","objects":[{names}],"count":12,"complete":true,"hint":"object_data"}}}}}}"#
        );
        let error = decode_bridge_response(many.as_bytes()).unwrap_err();
        assert!(
            error
                .message
                .starts_with("Mesh 'Seat?Mesh' is shared by 12 objects (S.0, S.1, S.2, S.3, S.4, S.5, S.6, S.7, ...). To change one Object only, give it its own copy with driver.blender.semantic."),
            "{}",
            error.message
        );

        for malformed in [
            // Detail is only accepted on a Conflict, with its fixed fields and known hints.
            br#"{"ok":false,"error":{"code":"NotFound","shared":{"rna_type":"Material","name":"Wood","objects":["A","B"],"count":2,"complete":true,"hint":"copy"}}}"#.as_slice(),
            br#"{"ok":false,"error":{"code":"Conflict","shared":{"rna_type":"Material","name":"Wood","objects":["A","B"],"count":2,"complete":true,"hint":"rm -rf"}}}"#.as_slice(),
            br#"{"ok":false,"error":{"code":"Conflict","shared":{"rna_type":"Material","name":"Wood","objects":["A","B"],"count":2,"complete":true,"hint":"copy","message":"leak"}}}"#.as_slice(),
            br#"{"ok":false,"error":{"code":"Conflict","shared":{"rna_type":"Mat erial","name":"Wood","objects":["A","B"],"count":2,"complete":true,"hint":"copy"}}}"#.as_slice(),
            br#"{"ok":false,"error":{"code":"Conflict","shared":{"rna_type":"Material","name":"Wood","objects":["A"],"count":3,"complete":true,"hint":"copy"}}}"#.as_slice(),
            br#"{"ok":false,"error":{"code":"Conflict","shared":{"rna_type":"Material","name":"Wood","objects":["A"],"count":1,"complete":true,"hint":"copy"}}}"#.as_slice(),
            br#"{"ok":false,"error":{"code":"Conflict","shared":{"rna_type":"Material","name":"","objects":["A","B"],"count":2,"complete":true,"hint":"copy"}}}"#.as_slice(),
        ] {
            let error = decode_bridge_response(malformed).unwrap_err();
            assert_eq!(error.code, ErrorCode::ProtocolMismatch, "{error:?}");
        }
    }

    #[test]
    fn a_refused_save_says_why_and_what_to_do() {
        let failure = |error: Value| {
            let reply = json!({"ok": false, "error": error});
            decode_bridge_response(&serde_json::to_vec(&reply).unwrap()).unwrap_err()
        };
        let changed = failure(json!({"code":"Conflict","file":"changed_on_disk"}));
        assert_eq!(changed.code, ErrorCode::Conflict);
        assert!(changed.outcome_known);
        assert!(changed.message.contains("changed on disk"));
        for malformed in [
            json!({"code":"NotFound","file":"changed_on_disk"}),
            json!({"code":"Conflict","file":"any other text"}),
            json!({"code":"Conflict","file":"changed_on_disk","message":"leak"}),
        ] {
            assert_eq!(failure(malformed).code, ErrorCode::ProtocolMismatch);
        }
    }

    #[test]
    fn a_call_with_too_many_numbers_names_the_file_to_use() {
        let call = |count: usize| {
            let values = vec![0.123_456_789; count];
            session_request(
                "driver.blender.shape_key.write",
                &json!({"names":["Open"],"values":values}),
            )
        };
        assert!(call(20_000).is_ok());
        // Fewer than the 50,000 of the schema, and still too long for one call.
        let error = call(30_000).unwrap_err();
        assert_eq!(error.code, ErrorCode::ResourceExhausted);
        assert!(error.message.contains(".npy"), "{}", error.message);
    }

    #[test]
    fn content_writes_accept_allow_shared() {
        for command in [
            "driver.blender.semantic.rename",
            "driver.blender.semantic.custom.set",
            "driver.blender.semantic.custom.remove",
            "driver.blender.semantic.property.set",
            "driver.blender.semantic.property.reset",
            "driver.blender.semantic.relation.set",
            "driver.blender.semantic.relation.link",
            "driver.blender.semantic.relation.unlink",
            "driver.blender.node.add",
            "driver.blender.node.remove",
            "driver.blender.node.link",
            "driver.blender.node.unlink",
            "driver.blender.armature.bind",
            "driver.blender.mesh.attribute.write",
            "driver.blender.mesh.materials.set",
            "driver.blender.vertex_group.weights.write",
            "driver.blender.shape_key.write",
            "driver.blender.animation.write",
        ] {
            let schema = &capability(command).unwrap().descriptor.input_schema;
            assert_eq!(
                schema["properties"]["allow_shared"]["type"], "boolean",
                "{command}"
            );
            assert!(
                !schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|key| key == "allow_shared"),
                "{command}"
            );
        }
        let copy = capability("driver.blender.semantic.datablock.copy").unwrap();
        assert_eq!(copy.descriptor.risk, Risk::MutatingReversible);
        assert_eq!(copy.descriptor.idempotency, Idempotency::NonIdempotent);
        assert!(
            copy.descriptor.input_schema["properties"]
                .get("allow_shared")
                .is_none()
        );
    }
}

#[cfg(test)]
mod authoring_transport_tests {
    #[test]
    fn blender_launch_is_factory_clean_and_disables_autoexec() {
        let source = include_str!("bin/session_runner.rs");
        for flag in [
            "--background",
            "--factory-startup",
            "--disable-autoexec",
            "--python-exit-code",
        ] {
            assert!(source.contains(flag), "Host runner must retain {flag}");
        }
    }

    /// The eval harness (evals/blender) offers these driver commands to a model as tools without
    /// starting the Rust driver, so its catalog must stay identical to the real descriptors.
    /// Regenerate with SEMWRIGHT_WRITE_EVAL_TOOLS=1.
    #[test]
    fn eval_tool_catalog_matches_driver_descriptors() {
        use super::{Value, capabilities, json};
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../evals/blender/semwright-tools.json");
        let catalog: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let capabilities = capabilities().unwrap();
        let mut regenerated = Vec::new();
        for entry in catalog["tools"].as_array().unwrap() {
            let command = entry["command"].as_str().unwrap();
            let capability = capabilities
                .iter()
                .find(|capability| capability.descriptor.name == command)
                .unwrap_or_else(|| panic!("eval tool {command} is not a driver command"));
            regenerated.push(json!({
                "command": command,
                "description": capability.descriptor.description,
                "risk": capability.descriptor.risk,
                "input_schema": capability.descriptor.input_schema,
            }));
        }
        let expected = json!({"schema_version": 1, "tools": regenerated});
        if std::env::var_os("SEMWRIGHT_WRITE_EVAL_TOOLS").is_some() {
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&expected).unwrap() + "\n",
            )
            .unwrap();
            return;
        }
        assert_eq!(
            catalog, expected,
            "evals/blender/semwright-tools.json is stale; rerun with SEMWRIGHT_WRITE_EVAL_TOOLS=1"
        );
    }
}

#[cfg(test)]
mod composition_deadline_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn composition_subrequests_share_startup_and_prior_request_elapsed_time() {
        let start = Instant::now();
        let deadline = NativeRequestDeadline::for_descriptor(start, 60_000).unwrap();
        assert_eq!(deadline.timeout_ms_at(start, 62_000).unwrap(), 52_000);
        // A new helper request after startup and prior work receives only the
        // remainder; a per-request 62-second timeout cannot reset this budget.
        assert_eq!(
            deadline
                .timeout_ms_at(start + Duration::from_secs(10), 62_000)
                .unwrap(),
            42_000
        );
        assert_eq!(
            deadline
                .timeout_ms_at(start + Duration::from_millis(51_500), 62_000)
                .unwrap(),
            500
        );
        assert_eq!(
            deadline
                .timeout_ms_at(start + Duration::from_secs(52), 62_000)
                .unwrap_err()
                .code,
            ErrorCode::Timeout
        );
    }

    #[test]
    fn composition_keeps_shorter_helper_limit_and_caps_large_requested_timeout() {
        let start = Instant::now();
        let deadline = NativeRequestDeadline::for_descriptor(start, 60_000).unwrap();
        assert_eq!(deadline.timeout_ms_at(start, 1_000).unwrap(), 1_000);
        assert_eq!(deadline.timeout_ms_at(start, u64::MAX).unwrap(), 52_000);
    }

    #[test]
    fn composition_rejects_expired_submillisecond_and_zero_request_budgets() {
        let start = Instant::now();
        let deadline = NativeRequestDeadline::for_descriptor(start, 60_000).unwrap();
        for now in [
            deadline.end - Duration::from_micros(999),
            deadline.end,
            deadline.end + Duration::from_secs(1),
        ] {
            assert_eq!(
                deadline.timeout_ms_at(now, 1_000).unwrap_err().code,
                ErrorCode::Timeout
            );
        }
        assert_eq!(
            deadline.timeout_ms_at(start, 0).unwrap_err().code,
            ErrorCode::Timeout
        );
    }

    #[test]
    fn composition_requires_room_for_reply_and_close_without_unsigned_underflow() {
        let start = Instant::now();
        for invalid in [
            0,
            1,
            COMPOSITION_REPLY_AND_CLOSE_RESERVE_MS - 1,
            COMPOSITION_REPLY_AND_CLOSE_RESERVE_MS,
        ] {
            assert!(NativeRequestDeadline::for_descriptor(start, invalid).is_err());
        }
        let shortest = NativeRequestDeadline::for_descriptor(
            start,
            COMPOSITION_REPLY_AND_CLOSE_RESERVE_MS + 1,
        )
        .unwrap();
        assert_eq!(shortest.timeout_ms_at(start, 10).unwrap(), 1);
    }
}

#[cfg(test)]
mod composition_transport_deadline_tests {
    use super::*;

    #[tokio::test]
    async fn local_expiration_never_calls_host_or_invalidates_the_session() {
        let deadline = NativeRequestDeadline {
            end: std::time::Instant::now(),
        };
        let sent = AtomicBool::new(false);
        let invalidated = AtomicBool::new(false);
        let error = bounded_native_request(&deadline, 62_000, &invalidated, |_| {
            sent.store(true, Ordering::Relaxed);
            async { Ok(br#"{"ok":true,"data":{}}"#.to_vec()) }
        })
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(error.outcome_known);
        assert!(!sent.load(Ordering::Relaxed));
        assert!(!invalidated.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn host_transport_timeout_marks_the_session_without_reissuing() {
        let deadline =
            NativeRequestDeadline::for_descriptor(std::time::Instant::now(), 60_000).unwrap();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let invalidated = AtomicBool::new(false);
        let error = bounded_native_request(&deadline, 62_000, &invalidated, |timeout_ms| {
            assert!((1..=52_000).contains(&timeout_ms));
            calls.fetch_add(1, Ordering::Relaxed);
            async { Err(Error::new(ErrorCode::Timeout, "synthetic Host timeout")) }
        })
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(invalidated.load(Ordering::Relaxed));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn typed_native_timeout_is_not_a_host_transport_timeout() {
        let deadline =
            NativeRequestDeadline::for_descriptor(std::time::Instant::now(), 60_000).unwrap();
        let invalidated = AtomicBool::new(false);
        let error = bounded_native_request(&deadline, 62_000, &invalidated, |_| async {
            Ok(br#"{"ok":false,"error":{"code":"Timeout"}}"#.to_vec())
        })
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(!invalidated.load(Ordering::Relaxed));
    }
}
