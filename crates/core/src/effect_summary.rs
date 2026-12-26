//! What the owner reads before typed changes from a replayed plan reach a file.
//!
//! The arguments of `driver.blender.effect.apply` are an operation list and two state digests:
//! complete, but hard to review. The approval question shows the same changes grouped by
//! datablock instead, one key per datablock, each listing the properties it changes and the
//! value it gets. Approval surfaces that show a summary as `command` plus a JSON object then show
//! one line per datablock.
//!
//! The grouping only renames; it never drops an operation. An operation, field or repeat that it
//! cannot show faithfully makes it return `None`, and the caller shows the raw arguments.
use serde_json::{Map, Value, json};

pub(crate) const EFFECT_APPLY: &str = "driver.blender.effect.apply";

/// Arguments `driver.blender.effect.apply` accepts; anything else falls back to raw arguments.
const APPLY_FIELDS: &[&str] = &["path", "typed", "expected_base", "expected_state"];

/// The approval summary for `driver.blender.effect.apply`.
///
/// The state digests are left out: Blender checks them before it saves, and they tell the owner
/// nothing about what changes.
pub(crate) fn apply_summary(args: &Value) -> Option<String> {
    let args = args.as_object()?;
    if args.keys().any(|key| !APPLY_FIELDS.contains(&key.as_str())) {
        return None;
    }
    let typed = args.get("typed")?;
    let mut summary = Map::new();
    summary.insert("file".into(), json!(args.get("path")?.as_str()?));
    summary.insert("changes".into(), json!(typed.as_array()?.len()));
    // Datablock keys always hold a `/`, so they never collide with the keys above.
    summary.extend(typed_changes(typed)?);
    Some(format!(
        "{} {}",
        serde_json::to_string(EFFECT_APPLY).ok()?,
        Value::Object(summary)
    ))
}

/// Typed operations grouped by the datablock they change, keyed `root/name`.
///
/// Per datablock: `create` (its kind), `data` (an Object's data), `set` (property to value),
/// `point` (pointer property to its new target, or null), `link` and `unlink` (collection
/// property to the members added or removed) and `remove`.
pub(crate) fn typed_changes(typed: &Value) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for operation in typed.as_array()? {
        let operation = operation.as_object()?;
        let kind = operation.get("op")?.as_str()?;
        let allowed: &[&str] = match kind {
            "create_datablock" => &["op", "id", "kind"],
            "create_object" => &["op", "name", "data"],
            "set_property" => &["op", "id", "property", "value"],
            "set_pointer" => &["op", "id", "property", "target"],
            "link" | "unlink" => &["op", "id", "property", "member"],
            "remove_datablock" => &["op", "id"],
            _ => return None,
        };
        if operation.keys().any(|key| !allowed.contains(&key.as_str())) {
            return None;
        }
        let key = match kind {
            "create_object" => format!("objects/{}", operation.get("name")?.as_str()?),
            _ => datablock(operation.get("id")?)?,
        };
        let entry = out
            .entry(key)
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()?;
        match kind {
            "create_datablock" => {
                let created = match operation.get("kind") {
                    None | Some(Value::Null) => json!(true),
                    Some(Value::String(kind)) => json!(kind),
                    Some(_) => return None,
                };
                once(entry, "create", created)?;
            }
            "create_object" => {
                once(entry, "create", json!("Object"))?;
                match operation.get("data")? {
                    Value::Null => {}
                    data => once(entry, "data", json!(datablock(data)?))?,
                }
            }
            "set_property" => once(
                section(entry, "set")?,
                operation.get("property")?.as_str()?,
                operation.get("value")?.clone(),
            )?,
            "set_pointer" => {
                let target = match operation.get("target")? {
                    Value::Null => Value::Null,
                    target => json!(datablock(target)?),
                };
                once(
                    section(entry, "point")?,
                    operation.get("property")?.as_str()?,
                    target,
                )?;
            }
            "link" | "unlink" => {
                // Linking and unlinking the same member read the same in either order, but the
                // file ends with the member in one order and without it in the other.
                let opposite = if kind == "link" { "unlink" } else { "link" };
                let property = operation.get("property")?.as_str()?;
                let member = json!(datablock(operation.get("member")?)?);
                let reversed = entry
                    .get(opposite)
                    .and_then(|section| section.get(property))
                    .and_then(Value::as_array)
                    .is_some_and(|members| members.contains(&member));
                if reversed {
                    return None;
                }
                let members = section(entry, kind)?
                    .entry(property)
                    .or_insert_with(|| json!([]))
                    .as_array_mut()?;
                if members.contains(&member) {
                    return None;
                }
                members.push(member);
            }
            _ => once(entry, "remove", json!(true))?,
        }
        // Creating and removing one datablock read the same in either order, but leave the file
        // with it in one order and without it in the other.
        if entry.contains_key("create") && entry.contains_key("remove") {
            return None;
        }
    }
    Some(out)
}

/// A portable datablock identity as `root/name`; `None` for any other shape.
fn datablock(id: &Value) -> Option<String> {
    let id = id.as_object()?;
    if id.len() != 2 {
        return None;
    }
    Some(format!(
        "{}/{}",
        id.get("root")?.as_str()?,
        id.get("name")?.as_str()?
    ))
}

fn section<'a>(
    entry: &'a mut Map<String, Value>,
    name: &str,
) -> Option<&'a mut Map<String, Value>> {
    entry
        .entry(name)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
}

/// Inserts a value that must appear once: a second change to the same property would show only
/// the last one, so it falls back to the raw list instead.
fn once(map: &mut Map<String, Value>, key: &str, value: Value) -> Option<()> {
    if map.contains_key(key) {
        return None;
    }
    map.insert(key.to_owned(), value);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(root: &str, name: &str) -> Value {
        json!({"root": root, "name": name})
    }

    fn apply(typed: Value) -> Value {
        json!({"path": "scene.blend", "typed": typed, "expected_base": "a", "expected_state": "b"})
    }

    #[test]
    fn groups_every_change_by_datablock() {
        let typed = json!([
            {"op": "set_property", "id": id("objects", "Cube"), "property": "location", "value": [1.0, 0.0, 0.0]},
            {"op": "set_property", "id": id("objects", "Cube"), "property": "hide_render", "value": true},
            {"op": "set_pointer", "id": id("objects", "Cube"), "property": "parent", "target": null},
            {"op": "link", "id": id("collections", "Props"), "property": "objects", "member": id("objects", "Lamp")},
            {"op": "link", "id": id("collections", "Props"), "property": "objects", "member": id("objects", "Cube")},
            {"op": "create_datablock", "id": id("materials", "Steel"), "kind": "Material"},
            {"op": "create_object", "name": "Lamp", "data": id("lights", "Lamp")},
            {"op": "remove_datablock", "id": id("meshes", "Old")}
        ]);
        let summary = apply_summary(&apply(typed)).unwrap();
        let object = summary
            .strip_prefix("\"driver.blender.effect.apply\" ")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(object).unwrap(),
            json!({
                "file": "scene.blend",
                "changes": 8,
                "objects/Cube": {"set": {"location": [1.0, 0.0, 0.0], "hide_render": true}, "point": {"parent": null}},
                "collections/Props": {"link": {"objects": ["objects/Lamp", "objects/Cube"]}},
                "materials/Steel": {"create": "Material"},
                "objects/Lamp": {"create": "Object", "data": "lights/Lamp"},
                "meshes/Old": {"remove": true}
            })
        );
        assert!(
            !summary.contains("expected_"),
            "digests tell the owner nothing"
        );
    }

    #[test]
    fn anything_it_cannot_show_faithfully_falls_back_to_the_raw_arguments() {
        let set = |property: &str| json!({"op": "set_property", "id": id("objects", "Cube"), "property": property, "value": 1});
        // A repeat would show only the last value.
        assert!(apply_summary(&apply(json!([set("x"), set("x")]))).is_none());
        let link = json!({"op": "link", "id": id("collections", "C"), "property": "objects", "member": id("objects", "A")});
        assert!(apply_summary(&apply(json!([link.clone(), link.clone()]))).is_none());
        // Opposite changes to the same thing would hide their order, which decides the result.
        let mut unlink = link.clone();
        unlink["op"] = json!("unlink");
        assert!(apply_summary(&apply(json!([link.clone(), unlink.clone()]))).is_none());
        assert!(apply_summary(&apply(json!([unlink, link]))).is_none());
        let create =
            json!({"op": "create_datablock", "id": id("materials", "M"), "kind": "Material"});
        let remove = json!({"op": "remove_datablock", "id": id("materials", "M")});
        assert!(apply_summary(&apply(json!([create.clone(), remove.clone()]))).is_none());
        assert!(apply_summary(&apply(json!([remove, create]))).is_none());
        let object = json!({"op": "create_object", "name": "Lamp", "data": null});
        let removed = json!({"op": "remove_datablock", "id": id("objects", "Lamp")});
        assert!(apply_summary(&apply(json!([object, removed]))).is_none());
        // Unlinking one member and linking another is not reversed: it is still listed.
        let other = json!({"op": "unlink", "id": id("collections", "C"), "property": "objects", "member": id("objects", "B")});
        let link_a = json!({"op": "link", "id": id("collections", "C"), "property": "objects", "member": id("objects", "A")});
        assert!(apply_summary(&apply(json!([link_a, other]))).is_some());
        // An operation or field the summary does not know is never dropped.
        assert!(
            apply_summary(&apply(
                json!([{"op": "run_script", "id": id("texts", "T")}])
            ))
            .is_none()
        );
        let mut extra = set("x");
        extra["note"] = json!("hidden");
        assert!(apply_summary(&apply(json!([extra]))).is_none());
        let mut odd_id = set("x");
        odd_id["id"]["library"] = json!("lib.blend");
        assert!(apply_summary(&apply(json!([odd_id]))).is_none());
        let mut args = apply(json!([set("x")]));
        args["overwrite"] = json!(true);
        assert!(apply_summary(&args).is_none());
        assert!(apply_summary(&json!({"path": "scene.blend"})).is_none());
    }
}
