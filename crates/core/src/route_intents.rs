//! Host-owned route proposals for one intent.
//!
//! An intent ("set this field's text", "press this button") names an effect, not a command.
//! This table states which commands produce that effect at each level of the route ladder and
//! how the intent's target and value become each command's arguments. Equivalence is declared
//! here, by the host, never by a provider: a driver, plugin or MCP server cannot add itself to an
//! intent through its own metadata, the same rule `PreparationRelation` follows.
//!
//! To add a route, append an [`IntentRoute`] to the intent's list in the order it should be
//! preferred within its level. The planner still ranks by the level execution actually selects,
//! so the declared `level` is only used to describe a route that cannot be planned yet.
use super::routes::RouteLevel;
use serde_json::{Value, json};

/// Upper bound on routes one intent may declare; together with caller candidates a plan stays
/// within `MAX_CANDIDATES`.
pub(super) const MAX_INTENT_ROUTES: usize = 6;

/// What the intent acts on. Every field is optional; each route takes what it needs.
#[derive(Debug, Default, Clone)]
pub(super) struct IntentTarget {
    /// Application name or driver slug, such as `figma` or `blender`.
    pub app: Option<String>,
    /// A live reference returned by an earlier observation (`ui:`, `dom:`, `win:`, `tab:` ...).
    pub reference: Option<String>,
    /// A browser tab reference used to locate DOM elements.
    pub tab: Option<String>,
    /// A node identifier in the application's own model, such as a Figma node id.
    pub node_id: Option<String>,
    /// A named object in the application's own model, such as a Blender object.
    pub object: Option<String>,
    /// Accessible role of the element, used to propose a lookup.
    pub role: Option<String>,
    /// Accessible or model name of the element, used to propose a lookup.
    pub name: Option<String>,
}

impl IntentTarget {
    pub(super) fn from_value(value: Option<&Value>) -> Self {
        let text = |key: &str| {
            value
                .and_then(|value| value.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        Self {
            app: text("app"),
            reference: text("ref"),
            tab: text("tab"),
            node_id: text("node_id"),
            object: text("object"),
            role: text("role"),
            name: text("name"),
        }
    }
    fn app_is(&self, slug: &str) -> bool {
        self.app
            .as_deref()
            .is_some_and(|app| app.eq_ignore_ascii_case(slug))
    }
    /// The live reference, if it is of one of the given kinds (`ui`, `dom` ...).
    fn reference_of(&self, kinds: &[&str]) -> Option<&str> {
        let reference = self.reference.as_deref()?;
        let (kind, _) = reference.split_once(':')?;
        kinds.contains(&kind).then_some(reference)
    }
}

/// How one route turns the intent into a command call.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Proposal {
    /// The command can be planned with these arguments.
    Ready(Value),
    /// The route applies but lacks a target it needs. `resolve_with` is a read-only lookup that
    /// returns it, when the target carries enough to build one.
    NeedsTarget {
        missing: &'static str,
        resolve_with: Option<(&'static str, Value)>,
    },
    /// The route does not apply to this target (another application, wrong value type).
    NotApplicable,
}

pub(super) struct IntentRoute {
    pub command: &'static str,
    /// Level this route belongs to; describes routes that cannot be planned yet.
    pub level: RouteLevel,
    pub build: fn(&IntentTarget, &Value) -> Proposal,
    /// Caveat stated with the proposal, for routes whose equivalence has a condition.
    pub note: Option<&'static str>,
}

pub(super) struct Intent {
    pub name: &'static str,
    pub description: &'static str,
    pub routes: &'static [IntentRoute],
}

pub(super) fn intent(name: &str) -> Option<&'static Intent> {
    INTENTS.iter().find(|intent| intent.name == name)
}

pub(super) fn intent_names() -> impl Iterator<Item = &'static str> {
    INTENTS.iter().map(|intent| intent.name)
}

// ---- lookups proposed when a route lacks its target -------------------------------------------

fn ui_lookup(target: &IntentTarget) -> Option<(&'static str, Value)> {
    let name = target.name.as_deref()?;
    let mut selector = json!({"name":{"op":"exact","value":name}});
    if let Some(app) = &target.app {
        selector["app"] = json!(app);
    }
    if let Some(role) = &target.role {
        selector["role"] = json!(role);
    }
    Some(("ui.find", json!({ "selector": selector })))
}

fn dom_lookup(target: &IntentTarget, action: &str) -> Option<(&'static str, Value)> {
    let tab = target.tab.as_deref()?;
    let name = target.name.as_deref()?;
    let mut args = json!({"ref":tab,"name":name,"exact_name":true,"action":action});
    if let Some(role) = &target.role {
        args["role"] = json!(role);
    }
    Some(("browser.semantic.query", args))
}

fn figma_lookup(target: &IntentTarget, node_type: &str) -> Option<(&'static str, Value)> {
    let name = target.name.as_deref()?;
    Some((
        "driver.figma.node.search",
        json!({"name":name,"nodeType":node_type,"limit":20}),
    ))
}

/// A route addressed by a live reference of one of `kinds`.
fn by_reference(
    target: &IntentTarget,
    kinds: &[&str],
    lookup: Option<(&'static str, Value)>,
    args: impl FnOnce(&str) -> Value,
) -> Proposal {
    match target.reference_of(kinds) {
        Some(reference) => Proposal::Ready(args(reference)),
        None => Proposal::NeedsTarget {
            missing: "ref",
            resolve_with: lookup,
        },
    }
}

// ---- text.set ----------------------------------------------------------------------------------

fn text_value(value: &Value) -> Option<&str> {
    value.as_str()
}

fn figma_text_patch(target: &IntentTarget, value: &Value) -> Proposal {
    let Some(text) = text_value(value) else {
        return Proposal::NotApplicable;
    };
    if !target.app_is("figma") {
        return Proposal::NotApplicable;
    }
    match &target.node_id {
        Some(node) => Proposal::Ready(json!({"nodeId":node,"characters":text})),
        None => Proposal::NeedsTarget {
            missing: "node_id",
            resolve_with: figma_lookup(target, "TEXT"),
        },
    }
}

fn dom_fill(target: &IntentTarget, value: &Value) -> Proposal {
    let Some(text) = text_value(value) else {
        return Proposal::NotApplicable;
    };
    by_reference(
        target,
        &["dom"],
        dom_lookup(target, "fill"),
        |reference| json!({"ref":reference,"text":text}),
    )
}

fn ui_set_text(target: &IntentTarget, value: &Value) -> Proposal {
    let Some(text) = text_value(value) else {
        return Proposal::NotApplicable;
    };
    by_reference(
        target,
        &["ui"],
        ui_lookup(target),
        |reference| json!({"ref":reference,"text":text}),
    )
}

fn typed_input(target: &IntentTarget, value: &Value) -> Proposal {
    let Some(text) = text_value(value) else {
        return Proposal::NotApplicable;
    };
    by_reference(
        target,
        &["ui", "win"],
        ui_lookup(target),
        |reference| json!({"ref":reference,"text":text}),
    )
}

// ---- text.read ---------------------------------------------------------------------------------

fn figma_text_inspect(target: &IntentTarget, _: &Value) -> Proposal {
    if !target.app_is("figma") {
        return Proposal::NotApplicable;
    }
    match &target.node_id {
        Some(node) => Proposal::Ready(json!({ "nodeId": node })),
        None => Proposal::NeedsTarget {
            missing: "node_id",
            resolve_with: figma_lookup(target, "TEXT"),
        },
    }
}

fn dom_inspect(target: &IntentTarget, _: &Value) -> Proposal {
    by_reference(
        target,
        &["dom"],
        None,
        |reference| json!({ "ref": reference }),
    )
}

fn ui_read_text(target: &IntentTarget, _: &Value) -> Proposal {
    by_reference(
        target,
        &["ui"],
        ui_lookup(target),
        |reference| json!({ "ref": reference }),
    )
}

// ---- element.activate --------------------------------------------------------------------------

fn dom_click(target: &IntentTarget, _: &Value) -> Proposal {
    by_reference(
        target,
        &["dom"],
        dom_lookup(target, "click"),
        |reference| json!({ "ref": reference }),
    )
}

fn ui_invoke(target: &IntentTarget, _: &Value) -> Proposal {
    by_reference(
        target,
        &["ui"],
        ui_lookup(target),
        |reference| json!({ "ref": reference }),
    )
}

/// Last-resort click at a point of a window. The point comes from the intent's value
/// (`{"x", "y", "capture"?}`), normally read off a `screen.capture_window` image. Without one,
/// the route proposes finding it: when the target names the element, `screen.read_elements`
/// locates that text in the window and returns its center with the capture id; otherwise it
/// proposes the capture itself.
fn window_click(target: &IntentTarget, value: &Value) -> Proposal {
    let Some(window) = target.reference_of(&["win"]) else {
        return Proposal::NeedsTarget {
            missing: "ref",
            resolve_with: Some(("window.list", json!({}))),
        };
    };
    let (Some(x), Some(y)) = (
        value.get("x").and_then(Value::as_f64),
        value.get("y").and_then(Value::as_f64),
    ) else {
        let lookup = match target.name.as_deref() {
            Some(name) => (
                "screen.read_elements",
                json!({"ref": window, "query": name, "match": "exact"}),
            ),
            None => ("screen.capture_window", json!({ "ref": window })),
        };
        return Proposal::NeedsTarget {
            missing: "point",
            resolve_with: Some(lookup),
        };
    };
    let mut args = json!({"ref":window,"x":x,"y":y,"button":"left"});
    if let Some(capture) = value.get("capture").and_then(Value::as_str) {
        args["capture"] = json!(capture);
    }
    Proposal::Ready(args)
}

// ---- value.set ---------------------------------------------------------------------------------

fn ui_set_value(target: &IntentTarget, value: &Value) -> Proposal {
    let Some(number) = value.as_f64() else {
        return Proposal::NotApplicable;
    };
    by_reference(
        target,
        &["ui"],
        ui_lookup(target),
        |reference| json!({"ref":reference,"value":number}),
    )
}

// ---- toggle.set --------------------------------------------------------------------------------

fn dom_check(target: &IntentTarget, value: &Value) -> Proposal {
    let Some(checked) = value.as_bool() else {
        return Proposal::NotApplicable;
    };
    by_reference(
        target,
        &["dom"],
        dom_lookup(target, "check"),
        |reference| json!({"ref":reference,"checked":checked}),
    )
}

fn ui_toggle(target: &IntentTarget, value: &Value) -> Proposal {
    if !value.is_boolean() {
        return Proposal::NotApplicable;
    }
    by_reference(
        target,
        &["ui"],
        ui_lookup(target),
        |reference| json!({ "ref": reference }),
    )
}

// ---- option.select -----------------------------------------------------------------------------

fn dom_select(target: &IntentTarget, value: &Value) -> Proposal {
    let Some(label) = value.as_str() else {
        return Proposal::NotApplicable;
    };
    by_reference(
        target,
        &["dom"],
        dom_lookup(target, "select"),
        |reference| json!({"ref":reference,"label":label}),
    )
}

fn ui_select(target: &IntentTarget, value: &Value) -> Proposal {
    let Some(index) = value.as_u64() else {
        return Proposal::NotApplicable;
    };
    by_reference(
        target,
        &["ui"],
        ui_lookup(target),
        |reference| json!({"ref":reference,"index":index}),
    )
}

// ---- object.transform --------------------------------------------------------------------------

fn blender_transform(target: &IntentTarget, value: &Value) -> Proposal {
    if !target.app_is("blender") {
        return Proposal::NotApplicable;
    }
    let Some(fields) = value.as_object() else {
        return Proposal::NotApplicable;
    };
    let mut args = json!({});
    for key in ["location", "rotation", "scale"] {
        if let Some(vector) = fields.get(key) {
            args[key] = vector.clone();
        }
    }
    if args.as_object().is_some_and(serde_json::Map::is_empty) {
        return Proposal::NotApplicable;
    }
    match &target.object {
        Some(object) => {
            args["name"] = json!(object);
            Proposal::Ready(args)
        }
        None => Proposal::NeedsTarget {
            missing: "object",
            resolve_with: Some(("blender.object.list", json!({}))),
        },
    }
}

// ---- app.open ----------------------------------------------------------------------------------

fn app_launch(target: &IntentTarget, _: &Value) -> Proposal {
    match &target.app {
        Some(app) => Proposal::Ready(json!({ "application": app })),
        None => Proposal::NeedsTarget {
            missing: "app",
            resolve_with: None,
        },
    }
}

const TYPED_INPUT_NOTE: &str = "Types into whatever has keyboard focus; focus the field first and confirm the result by reading it back";

static INTENTS: &[Intent] = &[
    Intent {
        name: "text.set",
        description: "Replace the text of a field or text element",
        routes: &[
            IntentRoute {
                command: "driver.figma.text.patch",
                level: RouteLevel::Native,
                build: figma_text_patch,
                note: None,
            },
            IntentRoute {
                command: "browser.element.fill",
                level: RouteLevel::AppApi,
                build: dom_fill,
                note: None,
            },
            IntentRoute {
                command: "ui.set_text",
                level: RouteLevel::Accessibility,
                build: ui_set_text,
                note: None,
            },
            IntentRoute {
                command: "input.type",
                level: RouteLevel::PixelInput,
                build: typed_input,
                note: Some(TYPED_INPUT_NOTE),
            },
        ],
    },
    Intent {
        name: "text.read",
        description: "Read the text of a field or text element",
        routes: &[
            IntentRoute {
                command: "driver.figma.text.inspect",
                level: RouteLevel::Native,
                build: figma_text_inspect,
                note: None,
            },
            IntentRoute {
                command: "browser.semantic.inspect",
                level: RouteLevel::AppApi,
                build: dom_inspect,
                note: None,
            },
            IntentRoute {
                command: "ui.read_text",
                level: RouteLevel::Accessibility,
                build: ui_read_text,
                note: None,
            },
        ],
    },
    Intent {
        name: "element.activate",
        description: "Press a button, link or menu item",
        routes: &[
            IntentRoute {
                command: "browser.element.click",
                level: RouteLevel::AppApi,
                build: dom_click,
                note: None,
            },
            IntentRoute {
                command: "ui.invoke",
                level: RouteLevel::Accessibility,
                build: ui_invoke,
                note: None,
            },
            IntentRoute {
                command: "pointer.click_at",
                level: RouteLevel::PixelInput,
                build: window_click,
                note: Some(
                    "Clicks a position, not an element; use it only when no element route exists, and confirm the effect afterwards",
                ),
            },
        ],
    },
    Intent {
        name: "value.set",
        description: "Set a numeric control such as a slider or spinner",
        routes: &[IntentRoute {
            command: "ui.set_value",
            level: RouteLevel::Accessibility,
            build: ui_set_value,
            note: None,
        }],
    },
    Intent {
        name: "toggle.set",
        description: "Set a checkbox, switch or radio button to a checked state",
        routes: &[
            IntentRoute {
                command: "browser.element.check",
                level: RouteLevel::AppApi,
                build: dom_check,
                note: None,
            },
            IntentRoute {
                command: "ui.toggle",
                level: RouteLevel::Accessibility,
                build: ui_toggle,
                note: Some(
                    "Flips the current state; read the state first and skip it when it already matches",
                ),
            },
        ],
    },
    Intent {
        name: "option.select",
        description: "Choose one option of a list or dropdown (label for web pages, index for desktop lists)",
        routes: &[
            IntentRoute {
                command: "browser.element.select",
                level: RouteLevel::AppApi,
                build: dom_select,
                note: None,
            },
            IntentRoute {
                command: "ui.select",
                level: RouteLevel::Accessibility,
                build: ui_select,
                note: None,
            },
        ],
    },
    Intent {
        name: "object.transform",
        description: "Set the location, rotation or scale of a named 3D object",
        routes: &[IntentRoute {
            command: "blender.object.transform",
            level: RouteLevel::Native,
            build: blender_transform,
            note: None,
        }],
    },
    Intent {
        name: "app.open",
        description: "Launch an application configured by the owner",
        routes: &[IntentRoute {
            command: "app.launch",
            level: RouteLevel::Native,
            build: app_launch,
            note: None,
        }],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    const UI: &str = "ui:0123456789abcdef0123456789abcdef";
    const DOM: &str = "dom:0123456789abcdef0123456789abcdef";

    fn target(value: Value) -> IntentTarget {
        IntentTarget::from_value(Some(&value))
    }

    fn proposals(
        name: &str,
        target: &IntentTarget,
        value: &Value,
    ) -> Vec<(&'static str, Proposal)> {
        intent(name)
            .unwrap()
            .routes
            .iter()
            .map(|route| (route.command, (route.build)(target, value)))
            .collect()
    }

    #[test]
    fn every_intent_is_bounded_unique_and_ordered_from_most_semantic() {
        let mut names = std::collections::BTreeSet::new();
        for intent in INTENTS {
            assert!(
                names.insert(intent.name),
                "duplicate intent {}",
                intent.name
            );
            assert!(!intent.routes.is_empty() && intent.routes.len() <= MAX_INTENT_ROUTES);
            assert!(
                intent
                    .routes
                    .windows(2)
                    .all(|pair| pair[0].level.rank() <= pair[1].level.rank()),
                "{} routes must be listed from the most semantic level",
                intent.name
            );
            assert!(
                intent
                    .routes
                    .iter()
                    .all(|route| route.level != RouteLevel::Broker),
                "an intent route must reach an application"
            );
        }
    }

    #[test]
    fn the_published_schema_lists_exactly_these_intents() {
        let commands: Vec<Value> =
            serde_json::from_str(semwright_registry::BUILTIN_COMMANDS).unwrap();
        let plan = commands
            .iter()
            .find(|command| command["name"] == "route.plan")
            .unwrap();
        let published: Vec<&str> = plan["input_schema"]["properties"]["intent"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        assert_eq!(published, intent_names().collect::<Vec<_>>());
    }

    #[test]
    fn figma_text_prefers_the_driver_and_offers_accessibility_with_a_lookup() {
        let figma = target(json!({"app":"Figma","name":"Title"}));
        let routes = proposals("text.set", &figma, &json!("Hello"));
        assert_eq!(
            routes[0],
            (
                "driver.figma.text.patch",
                Proposal::NeedsTarget {
                    missing: "node_id",
                    resolve_with: Some((
                        "driver.figma.node.search",
                        json!({"name":"Title","nodeType":"TEXT","limit":20})
                    )),
                }
            )
        );
        assert_eq!(
            routes[2].1,
            Proposal::NeedsTarget {
                missing: "ref",
                resolve_with: Some((
                    "ui.find",
                    json!({"selector":{"app":"Figma","name":{"op":"exact","value":"Title"}}})
                )),
            }
        );

        let resolved = target(json!({"app":"figma","node_id":"1:2","ref":UI}));
        let routes = proposals("text.set", &resolved, &json!("Hello"));
        assert_eq!(
            routes[0].1,
            Proposal::Ready(json!({"nodeId":"1:2","characters":"Hello"}))
        );
        assert_eq!(
            routes[2].1,
            Proposal::Ready(json!({"ref":UI,"text":"Hello"}))
        );
        // The DOM route needs a dom: reference; a ui: reference is not reused across levels.
        assert!(matches!(
            routes[1].1,
            Proposal::NeedsTarget { missing: "ref", .. }
        ));
    }

    #[test]
    fn app_specific_routes_stay_out_of_other_applications() {
        let other = target(json!({"app":"LibreOffice","ref":UI}));
        let routes = proposals("text.set", &other, &json!("x"));
        assert_eq!(routes[0].1, Proposal::NotApplicable);
        assert!(matches!(routes[2].1, Proposal::Ready(_)));
        let routes = proposals("object.transform", &other, &json!({"location":[0,0,0]}));
        assert_eq!(routes[0].1, Proposal::NotApplicable);
    }

    #[test]
    fn values_of_the_wrong_type_are_not_applicable() {
        let element = target(json!({"ref":UI}));
        assert_eq!(
            proposals("text.set", &element, &json!(3))[2].1,
            Proposal::NotApplicable
        );
        assert_eq!(
            proposals("value.set", &element, &json!("3"))[0].1,
            Proposal::NotApplicable
        );
        assert_eq!(
            proposals("option.select", &element, &json!("Large"))[1].1,
            Proposal::NotApplicable
        );
        let page = target(json!({"ref":DOM}));
        assert_eq!(
            proposals("option.select", &page, &json!("Large"))[0].1,
            Proposal::Ready(json!({"ref":DOM,"label":"Large"}))
        );
    }

    #[test]
    fn dom_lookups_need_a_tab_and_a_name() {
        let without_tab = target(json!({"name":"Save"}));
        assert_eq!(
            proposals("element.activate", &without_tab, &Value::Null)[0].1,
            Proposal::NeedsTarget {
                missing: "ref",
                resolve_with: None
            }
        );
        let tab = "tab:0123456789abcdef0123456789abcdef";
        let with_tab = target(json!({"name":"Save","role":"button","tab":tab}));
        assert_eq!(
            proposals("element.activate", &with_tab, &Value::Null)[0].1,
            Proposal::NeedsTarget {
                missing: "ref",
                resolve_with: Some((
                    "browser.semantic.query",
                    json!({"ref":tab,"name":"Save","exact_name":true,"action":"click","role":"button"})
                )),
            }
        );
    }

    #[test]
    fn window_click_needs_a_window_and_a_point_from_a_capture() {
        let win = "win:0123456789abcdef0123456789abcdef";
        let cap = "cap:0123456789abcdef0123456789abcdef";
        let last = |target: &IntentTarget, value: &Value| {
            proposals("element.activate", target, value).pop().unwrap()
        };
        assert_eq!(
            last(&target(json!({"ref":UI})), &Value::Null),
            (
                "pointer.click_at",
                Proposal::NeedsTarget {
                    missing: "ref",
                    resolve_with: Some(("window.list", json!({}))),
                }
            )
        );
        assert_eq!(
            last(&target(json!({"ref":win})), &Value::Null).1,
            Proposal::NeedsTarget {
                missing: "point",
                resolve_with: Some(("screen.capture_window", json!({"ref":win}))),
            }
        );
        assert_eq!(
            last(
                &target(json!({"ref":win})),
                &json!({"x":120,"y":48.5,"capture":cap})
            )
            .1,
            Proposal::Ready(json!({"ref":win,"x":120.0,"y":48.5,"button":"left","capture":cap}))
        );
    }

    #[test]
    fn a_named_element_is_located_on_screen_with_ocr_before_clicking() {
        let win = "win:0123456789abcdef0123456789abcdef";
        let routes = proposals(
            "element.activate",
            &target(json!({"ref":win,"name":"Export"})),
            &Value::Null,
        );
        assert_eq!(
            routes.last().unwrap().1,
            Proposal::NeedsTarget {
                missing: "point",
                resolve_with: Some((
                    "screen.read_elements",
                    json!({"ref":win,"query":"Export","match":"exact"})
                )),
            }
        );
    }

    #[test]
    fn blender_transform_takes_only_the_transform_fields() {
        let cube = target(json!({"app":"blender","object":"Cube"}));
        assert_eq!(
            proposals(
                "object.transform",
                &cube,
                &json!({"location":[1,2,3],"color":"red"})
            )[0]
            .1,
            Proposal::Ready(json!({"location":[1,2,3],"name":"Cube"}))
        );
        assert_eq!(
            proposals("object.transform", &cube, &json!({"color":"red"}))[0].1,
            Proposal::NotApplicable
        );
    }
}
