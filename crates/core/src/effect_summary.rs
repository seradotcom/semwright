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

const EFFECT_PLAN: &str = "driver.blender.effect.plan";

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

/// The approval summary for `driver.blender.effect.plan` with chosen changes, which it replays on
/// copies. The list of operations is as long here as where they are applied, so it reads the same.
pub(crate) fn plan_summary(command: &str, args: &Value) -> Option<String> {
    let args = args.as_object().filter(|_| command == EFFECT_PLAN)?;
    if args.len() != 3 {
        return None;
    }
    let typed = args.get("typed")?;
    let mut summary = Map::new();
    summary.insert("base".into(), json!(args.get("base")?.as_str()?));
    summary.insert("target".into(), json!(args.get("target")?.as_str()?));
    summary.insert("changes".into(), json!(typed.as_array()?.len()));
    summary.extend(typed_changes(typed)?);
    Some(format!(
        "{} {}",
        serde_json::to_string(EFFECT_PLAN).ok()?,
        Value::Object(summary)
    ))
}

/// Typed operations grouped by the datablock they change, keyed `root/name`.
///
/// Per datablock: `create` (its kind), `data` (an Object's data), `in` (the collection a new Object
/// goes into), `set` (property to value),
/// `point` (pointer property to its new target, or null), `link` and `unlink` (collection
/// property to the members added or removed) and `remove`.
pub(crate) fn typed_changes(typed: &Value) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for operation in typed.as_array()? {
        let operation = operation.as_object()?;
        let kind = operation.get("op")?.as_str()?;
        let allowed: &[&str] = match kind {
            "create_datablock" => &["op", "id", "kind"],
            "create_object" => &["op", "name", "data", "collection"],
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
                match operation.get("collection") {
                    None | Some(Value::Null) => {}
                    Some(collection) => once(entry, "in", json!(datablock(collection)?))?,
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

/// Adds to a question what the changes do to datablocks that none of them names, one line each.
///
/// `summary` ends in the JSON object of its request and `budget` is the longest it may become, as
/// displayed. The number of consequences is always said; lines that do not fit are left out and
/// the question says how many it lists. `None` stands for changes that came without a plan.
pub(crate) fn with_consequences(
    summary: &str,
    consequences: Option<&Value>,
    budget: usize,
) -> String {
    let Some(open) = summary.strip_suffix('}') else {
        return summary.to_owned();
    };
    let mut comma = if open.ends_with('{') { "" } else { "," };
    let mut field = |key: &str, value: &Value| {
        let text = format!("{comma}{}:{value}", json!(key));
        comma = ",";
        text
    };
    let Some(items) = consequences.and_then(|found| found["items"].as_array()) else {
        let text = field("consequences", &json!("not worked out"));
        return format!("{open}{text}}}");
    };
    let more = consequences.map_or(0, |found| found["more"].as_u64().unwrap_or(0));
    let total = more.saturating_add(items.len() as u64);
    let (lines, unreadable) = consequence_lines(items);
    let mut head = field("consequences", &json!(total));
    if let Some(unchecked) = consequences
        .and_then(|found| found["not_checked"].as_array())
        .filter(|unchecked| !unchecked.is_empty())
    {
        // They take at most a quarter of the free room, and the rest is counted: a question that
        // is too long is refused without being asked.
        let taken = displayed_len(open) + displayed_len(&head) + 1;
        let room = budget.saturating_sub(taken) / 4;
        let mut said: Vec<Value> = Vec::new();
        for (index, reason) in unchecked.iter().enumerate() {
            said.push(reason.clone());
            let left = unchecked.len() - index - 1;
            let mut tried = said.clone();
            if left > 0 {
                tried.push(json!(format!("and {left} more")));
            }
            if displayed_len(&json!(tried).to_string()) > room {
                said.pop();
                break;
            }
        }
        let left = unchecked.len() - said.len();
        head += &if said.is_empty() {
            field("consequences_not_checked", &json!(left))
        } else {
            if left > 0 {
                said.push(json!(format!("and {left} more")));
            }
            field("consequences_not_checked", &json!(said))
        };
    }
    // Kept free for the count of what is listed.
    let limit = budget.saturating_sub(displayed_len(
        r#","consequences_listed":18446744073709551615"#,
    ));
    let mut used = displayed_len(open) + displayed_len(&head) + 1;
    let mut body = String::new();
    let mut listed = 0;
    let mut left_out = unreadable > 0 || more > 0;
    for (key, line, count) in lines {
        let text = field(&key, &json!(line));
        if used + displayed_len(&text) > limit {
            left_out = true;
            continue;
        }
        used += displayed_len(&text);
        body += &text;
        listed += count;
    }
    if left_out {
        head += &field("consequences_listed", &json!(listed));
    }
    format!("{open}{head}{body}}}")
}

/// One line per datablock, as key, text and how many datablocks it stands for. What goes, comes
/// or ends up elsewhere is first; what only uses changed data is grouped by that data at the end.
/// Also how many entries could not be read.
fn consequence_lines(items: &[Value]) -> (Vec<(String, String, usize)>, usize) {
    let mut own = Vec::new();
    let mut users: Map<String, Value> = Map::new();
    let mut unreadable = 0;
    for item in items {
        let (Some(name), Some(effects)) = (datablock(&item["id"]), item["effects"].as_array())
        else {
            unreadable += 1;
            continue;
        };
        let causes: Vec<String> = item["because"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(datablock)
            .collect();
        let effects: Vec<&str> = effects.iter().filter_map(Value::as_str).collect();
        if effects == ["uses"] && !causes.is_empty() {
            if let Some(names) = users
                .entry(causes.join(", "))
                .or_insert_with(|| json!([]))
                .as_array_mut()
            {
                names.push(json!(name));
            }
            continue;
        }
        let place = |side: &str| {
            let place = item[side].as_array()?;
            let numbers: Option<Vec<String>> = place
                .iter()
                .map(|number| {
                    let text = format!("{:.3}", number.as_f64()?);
                    Some(text.trim_end_matches('0').trim_end_matches('.').to_owned())
                })
                .collect();
            Some(format!("({})", numbers?.join(", ")))
        };
        let says: Vec<String> = effects
            .iter()
            .map(|effect| match *effect {
                "created" => "is created".into(),
                "removed" => "is removed".into(),
                "moved" => match (place("from"), place("to")) {
                    (Some(from), Some(to)) => format!("moves from {from} to {to}"),
                    _ => "moves".into(),
                },
                "turned" => "turns".into(),
                "resized" => "changes size".into(),
                "reshaped" => "changes shape".into(),
                "hidden" => "is hidden".into(),
                "shown" => "appears".into(),
                "later_frames" => "changes in other frames".into(),
                "uses" => "uses something that changes".into(),
                "settings" => {
                    let settings: Vec<&str> = item["settings"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    format!("changes its {}", settings.join(", "))
                }
                other => other.replace('_', " "),
            })
            .collect();
        let because = if causes.is_empty() {
            String::new()
        } else {
            format!(", because of {}", causes.join(", "))
        };
        own.push((
            format!("also {name}"),
            format!("{}{because}", says.join(", ")),
            1,
        ));
    }
    own.extend(users.into_iter().map(|(cause, names)| {
        let names: Vec<&str> = names
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        (format!("also uses {cause}"), names.join(", "), names.len())
    }));
    (own, unreadable)
}

fn displayed_len(text: &str) -> usize {
    semwright_policy::displayed_summary_len(text)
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

    #[test]
    fn chosen_changes_to_try_read_by_datablock() {
        let typed = json!([{"op": "set_property", "id": id("materials", "Oak"), "property": "name", "value": "oak"}]);
        let args = json!({"base": "a.blend", "target": "b.blend", "typed": typed});
        assert_eq!(
            plan_summary(EFFECT_PLAN, &args).unwrap(),
            r#""driver.blender.effect.plan" {"base":"a.blend","changes":1,"materials/Oak":{"set":{"name":"oak"}},"target":"b.blend"}"#
        );
        assert!(plan_summary(EFFECT_APPLY, &args).is_none());
        let mut other = args.clone();
        other["note"] = json!("hidden");
        assert!(plan_summary(EFFECT_PLAN, &other).is_none());
        assert!(plan_summary(EFFECT_PLAN, &json!({"base": "a", "target": "b"})).is_none());
    }

    fn question(summary: &str) -> Value {
        serde_json::from_str(summary.strip_prefix("\"c\" ").unwrap()).unwrap()
    }

    #[test]
    fn consequences_are_read_one_by_one_and_users_by_what_they_use() {
        let table = id("objects", "Table");
        let found = json!({
            "items": [
                {"id": id("objects", "Lamp"), "effects": ["moved", "turned"], "from": [1.0, 0.25, 0.0], "to": [2.0, 0.25, 0.0], "because": [table]},
                {"id": id("objects", "Camera"), "effects": ["settings"], "settings": ["constraints"]},
                {"id": id("objects", "Chair"), "effects": ["uses"], "because": [id("materials", "Oak")]},
                {"id": id("objects", "Shelf"), "effects": ["uses"], "because": [id("materials", "Oak")]}
            ],
            "more": 0,
            "not_checked": []
        });
        let said = question(&with_consequences(
            "\"c\" {\"file\":\"a\"}",
            Some(&found),
            8192,
        ));
        assert_eq!(
            said,
            json!({
                "file": "a",
                "consequences": 4,
                "also objects/Lamp": "moves from (1, 0.25, 0) to (2, 0.25, 0), turns, because of objects/Table",
                "also objects/Camera": "changes its constraints",
                "also uses materials/Oak": "objects/Chair, objects/Shelf"
            })
        );
        let unknown = question(&with_consequences("\"c\" {}", None, 8192));
        assert_eq!(unknown, json!({"consequences": "not worked out"}));
    }

    #[test]
    fn consequences_that_do_not_fit_are_counted() {
        let items: Vec<Value> = (0..200)
            .map(|index| json!({"id": id("objects", &format!("Lámpara {index}")), "effects": ["moved"]}))
            .collect();
        let found =
            json!({"items": items, "more": 5, "not_checked": ["objects beyond the first 1024"]});
        let text = with_consequences("\"c\" {\"file\":\"a\"}", Some(&found), 2000);
        assert!(displayed_len(&text) <= 2000);
        let said = question(&text);
        assert_eq!(said["consequences"], 205);
        let listed = said["consequences_listed"].as_u64().unwrap();
        assert!(listed > 20 && listed < 100, "{listed}");
        assert_eq!(
            said["consequences_not_checked"][0],
            "objects beyond the first 1024"
        );
        // Many things that could not be looked at leave room for the rest, and are counted.
        let long: Vec<String> = (0..17)
            .map(|index| format!("{index} {}", "ñ".repeat(300)))
            .collect();
        let found = json!({"items": found["items"], "more": 0, "not_checked": long});
        for (budget, said_in_words) in [(8192, true), (400, false)] {
            let text = with_consequences("\"c\" {\"file\":\"a\"}", Some(&found), budget);
            assert!(displayed_len(&text) <= budget, "{}", displayed_len(&text));
            let said = question(&text);
            let unchecked = &said["consequences_not_checked"];
            if let Some(named) = unchecked.as_array() {
                assert!(said_in_words);
                let rest = format!("and {} more", 17 - (named.len() - 1));
                assert_eq!(named.last().unwrap(), &json!(rest));
            } else {
                assert!(!said_in_words);
                assert_eq!(unchecked, 17);
            }
            assert!(budget < 8192 || said["consequences_listed"].as_u64().unwrap() > 20);
        }
        // An entry of a shape nobody knows is counted as one that is not listed.
        let odd = json!({"items": [{"name": "x"}], "more": 0, "not_checked": []});
        let said = question(&with_consequences("\"c\" {}", Some(&odd), 2000));
        assert_eq!(said, json!({"consequences": 1, "consequences_listed": 0}));
    }
}
