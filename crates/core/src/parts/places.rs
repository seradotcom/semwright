//! Parts of applications whose requests say themselves what they change.
//!
//! A place is `document` or `document#inside it`: `budget.ods#A1:B8` for some cells of a
//! spreadsheet, `res://main.tscn#Shelf` for a node of a Godot scene and everything below it.
//! Only the commands listed here are placed. Anything else, or a name that could be read in
//! another way, is unknown, and the owner is asked.
use super::{Outside, OutsideItem};
use serde_json::Value;
use std::collections::BTreeSet;

fn split(place: &str) -> (&str, Option<&str>) {
    match place.split_once('#') {
        Some((document, inside)) => (document, Some(inside)),
        None => (place, None),
    }
}

/// `B8` as (column, row).
fn cell(name: &str) -> Option<(u32, u32)> {
    let digits = name.find(|c: char| !c.is_ascii_uppercase())?;
    let (letters, row) = name.split_at(digits);
    if letters.is_empty()
        || letters.len() > 3
        || row.len() > 6
        || row.starts_with('0')
        || !row.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let column = letters
        .bytes()
        .fold(0, |column, b| column * 26 + u32::from(b - b'A') + 1);
    Some((column, row.parse().ok()?))
}

/// `A1:B8` or `B8` as its first and last cell.
fn range(text: &str) -> Option<((u32, u32), (u32, u32))> {
    let (first, last) = text.split_once(':').unwrap_or((text, text));
    let (first, last) = (cell(first)?, cell(last)?);
    (first.0 <= last.0 && first.1 <= last.1).then_some((first, last))
}

/// Node names from the scene root down. Paths that go up, start at the tree root, use a unique
/// name or name a property have no single place here.
fn node(path: &str) -> Option<Vec<&str>> {
    let names: Vec<_> = path.split('/').collect();
    names
        .iter()
        .all(|name| {
            !name.is_empty() && !matches!(*name, "." | "..") && !name.contains([':', '%', '@'])
        })
        .then_some(names)
}

/// Whether `place` can be a part of `app`.
pub(super) fn valid(app: &str, place: &str) -> bool {
    let (document, inside) = split(place);
    let plain = !document.is_empty()
        && !document.split('/').any(|name| matches!(name, "." | ".."))
        && !document.contains('\\');
    plain
        && match app {
            "libreoffice" => {
                !document.starts_with('/') && inside.is_none_or(|text| range(text).is_some())
            }
            "godot" => {
                document.starts_with("res://") && inside.is_none_or(|path| node(path).is_some())
            }
            _ => false,
        }
}

fn inside() -> Outside {
    Outside {
        known: true,
        outside: vec![],
        count: 0,
    }
}
fn outside(kind: &str, name: &str, document: Option<&str>) -> Outside {
    Outside {
        known: true,
        outside: vec![OutsideItem {
            kind: kind.into(),
            name: name.into(),
            collections: document.map(Into::into).into_iter().collect(),
        }],
        count: 1,
    }
}

/// What a LibreOffice command changes outside `part`.
pub(super) fn libreoffice(command: &str, args: &Value, part: &BTreeSet<String>) -> Option<Outside> {
    match command {
        // These only make a new file: the driver refuses a path that is already there.
        "driver.libreoffice.writer.create"
        | "driver.libreoffice.calc.create"
        | "driver.libreoffice.export.pdf" => Some(inside()),
        "driver.libreoffice.calc.set" => {
            let (document, name) = (args["path"].as_str()?, args["cell"].as_str()?);
            let (column, row) = cell(name)?;
            let within = part.iter().any(|place| {
                let (own, cells) = split(place);
                own == document
                    && cells.is_none_or(|cells| {
                        range(cells).is_some_and(|(first, last)| {
                            (first.0..=last.0).contains(&column)
                                && (first.1..=last.1).contains(&row)
                        })
                    })
            });
            Some(if within {
                inside()
            } else {
                outside("Cell", name, Some(document))
            })
        }
        _ => None,
    }
}

/// Godot commands that only change the node they name. A command that can write a resource
/// kept in a file of its own, or that names nodes in other ways, stays out of this list.
const GODOT_NODE_COMMANDS: [&str; 22] = [
    "audio.player.configure",
    "camera.configure",
    "gridmap.cell.erase",
    "gridmap.cell.set",
    "gridmap.clear",
    "group.set",
    "light.configure",
    "navigation.agent.configure",
    "navigation.link.configure",
    "node.remove",
    "particles.configure",
    "particles.restart",
    "path.follow.configure",
    "physics.area.configure",
    "physics.body.configure",
    "physics.layers",
    "tilemap.cell.erase",
    "tilemap.cell.set",
    "tilemap.clear",
    "ui.control.configure",
    "ui.layout",
    "ui.text.configure",
];

/// What a Godot command changes outside `part` while `scene` is the open scene.
pub(super) fn godot(
    command: &str,
    args: &Value,
    part: &BTreeSet<String>,
    scene: &str,
) -> Option<Outside> {
    let command = command.strip_prefix("driver.godot.")?;
    let mut targets = vec![&args["target"]];
    match command {
        // Writes the open scene as everyone sees it, so the task needs a place in it. Resources in
        // files of their own can be used by other scenes, so saving those too is not placed.
        "scene.save" if args["save_external_resources"] == Value::Bool(false) => {
            return Some(if part.iter().any(|place| split(place).0 == scene) {
                inside()
            } else {
                outside("Scene", scene, None)
            });
        }
        "node.patch" => {
            // `property:part` can reach into a resource that other nodes use.
            let plain = args["properties"].as_array()?.iter().all(|item| {
                item["name"]
                    .as_str()
                    .is_some_and(|name| !name.contains(':'))
            });
            if !plain {
                return None;
            }
        }
        "node.create" | "scene.instantiate" => targets = vec![&args["parent"]],
        // The node leaves one place and arrives in another.
        "node.reparent" => targets.push(&args["parent"]),
        // Making one camera the current one takes that from another.
        "camera.configure" if !args["current"].is_null() => return None,
        _ if GODOT_NODE_COMMANDS.contains(&command) => {}
        _ => return None,
    }
    for target in targets {
        let target = target.as_str()?;
        let root = matches!(target, "" | ".");
        let path = if root { vec![] } else { node(target)? };
        let within = part.iter().any(|place| {
            let (own, top) = split(place);
            own == scene
                && top.is_none_or(|top| node(top).is_some_and(|top| path.starts_with(&top)))
        });
        if !within {
            return Some(outside(
                "Node",
                if root { "." } else { target },
                Some(scene),
            ));
        }
    }
    Some(inside())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn part(places: &[&str]) -> BTreeSet<String> {
        places.iter().map(|place| (*place).to_owned()).collect()
    }
    fn answer(outside: Option<Outside>) -> &'static str {
        match outside {
            None => "unknown",
            Some(outside) if outside.count == 0 => "inside",
            Some(_) => "outside",
        }
    }

    #[test]
    fn a_cell_is_in_a_range_of_its_own_document() {
        let set = |path: &str, cell: &str, places: &[&str]| {
            answer(libreoffice(
                "driver.libreoffice.calc.set",
                &json!({"path":path,"cell":cell,"value":1}),
                &part(places),
            ))
        };
        for (path, cell, expected) in [
            ("budget.ods", "A1", "inside"),
            ("budget.ods", "B8", "inside"),
            ("budget.ods", "C1", "outside"),
            ("budget.ods", "AA1", "outside"),
            ("budget.ods", "A9", "outside"),
            ("budget.ods", "D4", "inside"),
            ("other.ods", "A1", "outside"),
            ("./budget.ods", "A1", "outside"),
            ("BUDGET.ods", "A1", "outside"),
            ("budget.ods", "a1", "unknown"),
            ("budget.ods", "A0", "unknown"),
            ("budget.ods", "A1:B2", "unknown"),
            ("budget.ods", "$A$1", "unknown"),
        ] {
            let places = ["budget.ods#A1:B8", "budget.ods#D4"];
            assert_eq!(set(path, cell, &places), expected, "{path} {cell}");
        }
        assert_eq!(set("budget.ods", "ZZ99", &["budget.ods"]), "inside");
        let made = json!({"path":"new.ods","cells":{}});
        let places = part(&["budget.ods#A1"]);
        assert_eq!(
            answer(libreoffice(
                "driver.libreoffice.calc.create",
                &made,
                &places
            )),
            "inside"
        );
        assert_eq!(
            answer(libreoffice("driver.libreoffice.anything", &made, &places)),
            "unknown"
        );
    }

    #[test]
    fn a_node_is_below_its_part_of_the_open_scene() {
        let places = part(&["res://main.tscn#Shelf/Left"]);
        let patch = |target: &str, property: &str, scene: &str| {
            answer(godot(
                "driver.godot.node.patch",
                &json!({"target":target,"properties":[{"name":property,"value":1}]}),
                &places,
                scene,
            ))
        };
        for (target, expected) in [
            ("Shelf/Left", "inside"),
            ("Shelf/Left/Box", "inside"),
            ("Shelf/LeftOver", "outside"),
            ("Shelf", "outside"),
            ("Owner", "outside"),
            (".", "outside"),
            ("", "outside"),
            ("Shelf/Left/../../Owner", "unknown"),
            ("/root/Main/Owner", "unknown"),
            ("%Owner", "unknown"),
            ("Shelf/Left/%Owner", "unknown"),
            ("Shelf/Left/Box:position", "unknown"),
            ("Shelf//Left", "unknown"),
        ] {
            assert_eq!(
                patch(target, "position", "res://main.tscn"),
                expected,
                "{target}"
            );
        }
        assert_eq!(
            patch("Shelf/Left", "position", "res://other.tscn"),
            "outside"
        );
        assert_eq!(
            patch("Shelf/Left", "material:color", "res://main.tscn"),
            "unknown"
        );
        let run =
            |command: &str, args: Value| answer(godot(command, &args, &places, "res://main.tscn"));
        assert_eq!(
            run(
                "driver.godot.node.create",
                json!({"parent":"Shelf/Left","name":"x"})
            ),
            "inside"
        );
        assert_eq!(
            run("driver.godot.node.create", json!({"parent":".","name":"x"})),
            "outside"
        );
        assert_eq!(
            run(
                "driver.godot.scene.save",
                json!({"save_external_resources":false})
            ),
            "inside"
        );
        // Somebody else's scene, with whatever they have not saved yet.
        assert_eq!(
            answer(godot(
                "driver.godot.scene.save",
                &json!({"save_external_resources":false}),
                &places,
                "res://other.tscn"
            )),
            "outside"
        );
        for (target, parent, expected) in [
            ("Shelf/Left/Box", "Shelf/Left", "inside"),
            ("Shelf/Left/Box", ".", "outside"),
            ("Owner", "Shelf/Left", "outside"),
        ] {
            let moved = json!({"target":target,"parent":parent});
            assert_eq!(run("driver.godot.node.reparent", moved), expected);
        }
        for name in GODOT_NODE_COMMANDS {
            let command = format!("driver.godot.{name}");
            assert_eq!(run(&command, json!({"target":"Shelf/Left/Box"})), "inside");
            assert_eq!(run(&command, json!({"target":"Shelf"})), "outside");
        }
        for (command, args) in [
            (
                "driver.godot.scene.save",
                json!({"save_external_resources":true}),
            ),
            ("driver.godot.scene.save", json!({})),
            ("driver.godot.scene.save.drop_lost", json!({"count":2})),
            ("driver.godot.scene.open", json!({"path":"res://main.tscn"})),
            (
                "driver.godot.camera.configure",
                json!({"target":"Shelf/Left","current":true}),
            ),
            (
                "driver.godot.path.point.add",
                json!({"target":"Shelf/Left"}),
            ),
            (
                "driver.godot.resource.patch",
                json!({"path":"res://wood.tres"}),
            ),
        ] {
            assert_eq!(run(command, args), "unknown", "{command}");
        }
    }

    #[test]
    fn a_place_must_have_one_reading() {
        for (app, place, expected) in [
            ("libreoffice", "budget.ods", true),
            ("libreoffice", "2027/budget.ods#A1:B8", true),
            ("libreoffice", "budget.ods#B8:A1", false),
            ("libreoffice", "budget.ods#", false),
            ("libreoffice", "../budget.ods", false),
            ("libreoffice", "/budget.ods", false),
            ("libreoffice", "", false),
            ("godot", "res://main.tscn", true),
            ("godot", "res://main.tscn#Shelf/Left", true),
            ("godot", "res://main.tscn#../Shelf", false),
            ("godot", "main.tscn#Shelf", false),
            ("blender", "Attic", false),
        ] {
            assert_eq!(valid(app, place), expected, "{app} {place}");
        }
    }
}
