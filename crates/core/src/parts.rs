//! `permissions.part.use`: a session keeps to its part of an application's document.
//!
//! The part is a list of places: collections of a Blender file, cells of a spreadsheet, or nodes
//! of a Godot scene. A change that stays in them runs under the policy as before. A change that
//! reaches anything else is put to the owner, whatever the policy, a project rule or a session
//! permission would let through. In Blender the driver says what a change reaches, because only
//! it can follow what an object, a material or a collection is used by, and what the session made
//! itself counts as its own. The other two are read from the request (see [`places`]). When it
//! cannot be told, the owner is asked too.
//!
//! A part never allows anything, so a client may set it. It can only be made smaller.
use super::*;
use semwright_registry::Metadata;

mod places;

/// The applications that have parts. Only first-party drivers.
const APPS: [&str; 3] = ["blender", "godot", "libreoffice"];
/// The read-only commands of the drivers that say what a change reaches and where.
const BLENDER_OUTSIDE: &str = "driver.blender.semantic.outside";
const BLENDER_STILL_OPENS: &str = "driver.blender.file.still_opens";
/// The commands that put the scene in the place of a file that others work with.
const BLENDER_SAVES: [&str; 2] = [
    "driver.blender.file.save",
    "driver.blender.file.save_current",
];
const GODOT_SESSIONS: &str = "driver.godot.session.list";
const GODOT_PROJECT: &str = "driver.godot.project.inspect";
/// Opens the question about a change outside the part. The part follows, as JSON strings.
pub const PART_OUTSIDE: &str = "This changes something outside ";
/// Opens the same question when nothing can tell what the change reaches.
pub const PART_UNKNOWN: &str = "Semwright cannot tell whether this stays inside ";
/// Opens the question about a save that could leave a file nobody can open. The path follows, as
/// a JSON string.
pub const SAVE_TOO_HEAVY: &str = "The scene got too heavy: a second Blender could not open and play it in 25 seconds. If it is saved, ";
/// Opens the same question when the check could not be made.
pub const SAVE_NOT_TRIED: &str = "Semwright could not try whether ";

/// Whether a command changes a document through the program's own window, or ends the program.
/// Moving a window or bringing it to the front changes nothing in it.
fn works_a_window(command: &str) -> bool {
    ["ui.", "input.", "pointer."]
        .iter()
        .any(|family| command.starts_with(family))
        || matches!(command, "app.close" | "window.close" | "process.signal")
}

/// Whether a name is the application's: an executable such as `blender-4.5`,
/// `Godot_v4.7.2-stable_win64` or `soffice.bin`, an application ID such as `org.blender.Blender`,
/// or a driver's own name. A name that only resembles it counts, because that only asks more.
fn names_app(app: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains(app) || (app == "libreoffice" && name.contains("soffice"))
}

/// Where a command makes its changes.
#[derive(Debug, PartialEq, Eq)]
enum Works {
    /// It changes nothing, or nothing in a document of an application.
    Elsewhere,
    /// In whatever program is behind the window or control it names.
    InWindow,
    /// In the application these names stand for.
    In(Vec<String>),
    /// In the application of the governed profile the request names, or of its plan.
    Governed,
    /// Nothing the broker knows says where.
    Unknown,
}

/// Where `descriptor` works, by who provides it. `processes` are the program names in the
/// manifest of its driver.
fn works(descriptor: &CommandDescriptor, metadata: &Metadata, processes: &[String]) -> Works {
    let name = descriptor.name.as_str();
    match metadata.source {
        // An imported tool or a plugin runs a program of its own, which can be connected to
        // anything. What it says about itself is not something the broker found.
        SourceKind::ExternalMcp | SourceKind::Plugin => {
            if descriptor.risk == Risk::ReadOnly {
                Works::Elsewhere
            } else {
                Works::Unknown
            }
        }
        _ if !descriptor.risk.mutates() => Works::Elsewhere,
        SourceKind::Driver => Works::In(
            name.split('.')
                .nth(1)
                .into_iter()
                .chain(metadata.app.as_deref())
                .chain(processes.iter().map(String::as_str))
                .map(str::to_owned)
                .collect(),
        ),
        SourceKind::Builtin if works_a_window(name) => Works::InWindow,
        // These change a governed document, by a copy over it or through other commands.
        SourceKind::Builtin
            if matches!(
                name,
                "governed.adopt" | "governed.apply" | "governed.propose"
            ) =>
        {
            Works::Governed
        }
        SourceKind::Builtin => metadata
            .app
            .clone()
            .map_or(Works::Elsewhere, |app| Works::In(vec![app])),
        // Each step of a recipe comes back to the broker and is looked at then.
        SourceKind::Recipe => Works::Elsewhere,
    }
}

/// The places each session was given, by application.
#[derive(Debug, Default)]
pub(super) struct Parts(BTreeMap<String, BTreeMap<String, BTreeSet<String>>>);

impl Parts {
    /// Give `session` its part of `app`, or make the part it has smaller.
    fn narrow(&mut self, session: &str, app: &str, inside: BTreeSet<String>) -> Result<()> {
        let parts = self.0.entry(session.to_owned()).or_default();
        if parts
            .get(app)
            .is_some_and(|current| !inside.is_subset(current))
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "This session already has a part of this application; it can only drop places from it",
            ));
        }
        parts.insert(app.to_owned(), inside);
        Ok(())
    }
    pub(super) fn revoke_session(&mut self, session: &str) {
        self.0.remove(session);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PartArgs {
    app: String,
    inside: BTreeSet<String>,
}

/// What a change reaches outside the part. Names come from the open document or the request and
/// are not trusted.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outside {
    known: bool,
    outside: Vec<OutsideItem>,
    count: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutsideItem {
    #[serde(rename = "type")]
    kind: String,
    name: String,
    collections: Vec<String>,
}

fn quoted<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    names
        .into_iter()
        .map(|name| json!(name).to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The start of the owner's question, or `None` when the change stays inside.
fn question(part: &BTreeSet<String>, answer: Option<&Outside>) -> Option<String> {
    let part = quoted(part);
    let Some(answer) = answer.filter(|answer| answer.known) else {
        return Some(format!(
            "{PART_UNKNOWN}{part}, the part this task was given."
        ));
    };
    if answer.count == 0 && answer.outside.is_empty() {
        return None;
    }
    let mut named = answer
        .outside
        .iter()
        .map(|item| {
            let place = if item.collections.is_empty() {
                String::new()
            } else {
                format!(" in {}", quoted(&item.collections))
            };
            format!("{} {}{place}", item.kind, json!(item.name))
        })
        .collect::<Vec<_>>()
        .join("; ");
    let more = answer.count.saturating_sub(answer.outside.len() as u64);
    if more > 0 {
        named.push_str(&format!("; and {more} more"));
    }
    Some(format!(
        "{PART_OUTSIDE}{part}, the part this task was given: {named}."
    ))
}

/// The question about a save that stays inside the part, or `None` when the project still opens.
/// The path comes from the request and is not trusted.
fn save_question(path: &Value, answer: &Value) -> Option<String> {
    match answer["still_opens"].as_str() {
        Some("yes") => None,
        Some("no") => Some(format!("{SAVE_TOO_HEAVY}{path} may not open any more.")),
        _ => Some(format!(
            "{SAVE_NOT_TRIED}{path} would still open after this save."
        )),
    }
}

impl Broker {
    pub(super) fn permissions_part_use(&self, session: &str, args: &Value) -> Result<Value> {
        let wanted: PartArgs = serde_json::from_value(args.clone())
            .map_err(|_| Error::invalid("A part has an app and the places inside it"))?;
        if !APPS.contains(&wanted.app.as_str()) {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Semwright cannot tell parts of this application apart; blender, godot and libreoffice are supported",
            ));
        }
        if wanted.app != "blender"
            && let Some(place) = wanted
                .inside
                .iter()
                .find(|place| !places::valid(&wanted.app, place))
        {
            return Err(Error::invalid(format!(
                "{} is not a place in {}; write budget.ods#A1:B8 for cells, or res://main.tscn#Shelf for a node",
                json!(place),
                wanted.app
            )));
        }
        self.parts
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Part lock poisoned"))?
            .narrow(session, &wanted.app, wanted.inside.clone())?;
        self.event(
            self.core_event("task_part_set")
                .with_attribute("app", json!(wanted.app))
                .with_attribute("inside", json!(wanted.inside)),
        );
        Ok(json!({"app":wanted.app,"inside":wanted.inside}))
    }

    /// The part `session` was given of the application a change is about. A driver's command
    /// belongs to the application its manifest names, and a change made through a window to the
    /// program behind it. When nothing can say which application that is, as with an imported
    /// tool, it may be any of them.
    pub(super) async fn part_of(
        &self,
        session: &str,
        descriptor: &CommandDescriptor,
        args: &Value,
        metadata: &Metadata,
        reference: Option<&Reference>,
        provider: Option<&ProviderLease>,
    ) -> Result<Option<(&'static str, BTreeSet<String>)>> {
        let parts = {
            let parts = self
                .parts
                .lock()
                .map_err(|_| Error::new(ErrorCode::Internal, "Part lock poisoned"))?;
            let Some(parts) = parts.0.get(session) else {
                return Ok(None);
            };
            parts.clone()
        };
        let processes = provider
            .and_then(|provider| provider.host_driver.as_ref())
            .map(|driver| driver.manifest().application.process_names.as_slice())
            .unwrap_or_default();
        let names = match works(descriptor, metadata, processes) {
            Works::Elsewhere => return Ok(None),
            Works::Unknown => None,
            Works::In(names) => Some(names),
            Works::InWindow => self.window_program(reference).await.map(|name| vec![name]),
            // A profile without an adapter, or with one that names no application that has parts,
            // cannot be placed, so every part is asked about.
            Works::Governed => self
                .governed()
                .and_then(|governed| governed.application(args))
                .filter(|app| APPS.iter().any(|known| names_app(known, app)))
                .map(|app| vec![app]),
        };
        Ok(APPS
            .into_iter()
            .filter(|app| {
                names
                    .as_ref()
                    .is_none_or(|names| names.iter().any(|name| names_app(app, name)))
            })
            .find_map(|app| Some((app, parts.get(app)?.clone()))))
    }

    /// The name of the program behind a control or a window, or `None` when nothing can tell.
    async fn window_program(&self, reference: Option<&Reference>) -> Option<String> {
        let reference = reference?;
        if reference.target.kind == "dom" {
            // A web page in the browser, which has no parts.
            return Some(reference.target.app.clone());
        }
        let backend = self.provider(&reference.backend)?;
        let identity = tokio::time::timeout(
            Duration::from_secs(3),
            backend.app_identity(&reference.target),
        )
        .await
        .ok()?
        .ok()??;
        Some(program_name(&identity.executable))
    }

    /// Ask the driver a read-only question about a change. `None` when it has no such command,
    /// or the change goes through another route, such as the application's window.
    async fn ask_driver(
        &self,
        context: &Context,
        descriptor: &CommandDescriptor,
        provider: Option<&ProviderLease>,
        command: &str,
        request: &Value,
    ) -> Result<Option<Value>> {
        let (Some(command), Some(provider)) = (
            self.describe(command)
                .ok()
                .filter(|command| command.backends == descriptor.backends),
            provider,
        ) else {
            return Ok(None);
        };
        tokio::time::timeout(
            Duration::from_millis(command.timeout_ms),
            provider.execute(context, &command, request),
        )
        .await
        .map_err(|_| {
            Error::new(
                ErrorCode::Timeout,
                "The check of what this change reaches took too long; nothing was changed",
            )
        })?
        .map(Some)
    }

    /// The scene open in the only connected Godot project. With more than one project a node
    /// path does not say which one it is in. A change made for an earlier state of the scene is
    /// refused here, because the driver would refuse it after the owner had already answered.
    async fn godot_scene(
        &self,
        context: &Context,
        descriptor: &CommandDescriptor,
        args: &Value,
        provider: Option<&ProviderLease>,
    ) -> Result<Option<String>> {
        let session = &args["session"];
        let connected = self
            .ask_driver(context, descriptor, provider, GODOT_SESSIONS, &json!({}))
            .await?;
        let only = connected.is_some_and(|answer| {
            matches!(answer["sessions"].as_array().map(Vec::as_slice), Some([one]) if one["session"] == *session)
        });
        if !only {
            return Ok(None);
        }
        let request = json!({"session":session});
        let project = self
            .ask_driver(context, descriptor, provider, GODOT_PROJECT, &request)
            .await?;
        if let (Some(expect), Some(project)) = (args.get("expect"), &project)
            && *expect != project["stamp"]
        {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Nothing was changed: the open scene changed after this session looked at it. Inspect it again, check that the change still makes sense, and send it with the new stamp",
            ));
        }
        Ok(project
            .and_then(|answer| answer["data"]["scene"].as_str().map(str::to_owned))
            .filter(|scene| !scene.is_empty()))
    }

    /// Ask the driver what this change reaches and word the owner's question, or `None` when
    /// it stays inside the session's part. Call it while holding the execution gate, so
    /// nothing changes between the answer and the change. An error stops the change: the
    /// driver found that the change names something that is not there.
    pub(super) async fn part_question(
        &self,
        context: &Context,
        descriptor: &CommandDescriptor,
        args: &Value,
        metadata: &Metadata,
        reference: Option<&Reference>,
        provider: Option<&ProviderLease>,
    ) -> Result<Option<String>> {
        let Some((app, part)) = self
            .part_of(
                &context.session,
                descriptor,
                args,
                metadata,
                reference,
                provider,
            )
            .await?
        else {
            return Ok(None);
        };
        let answer = match app {
            "libreoffice" => places::libreoffice(&descriptor.name, args, &part),
            "godot" => self
                .godot_scene(context, descriptor, args, provider)
                .await?
                .and_then(|scene| places::godot(&descriptor.name, args, &part, &scene)),
            _ => {
                let request = json!({"command":descriptor.name,"args":args,"collections":part});
                self.ask_driver(context, descriptor, provider, BLENDER_OUTSIDE, &request)
                    .await?
                    .map(serde_json::from_value::<Outside>)
                    .transpose()
                    .map_err(|_| {
                        Error::new(
                            ErrorCode::ProtocolMismatch,
                            "The driver did not say what this change reaches; nothing was changed",
                        )
                    })?
            }
        };
        if let Some(question) = question(&part, answer.as_ref()) {
            return Ok(Some(question));
        }
        if app != "blender" || !BLENDER_SAVES.contains(&descriptor.name.as_str()) {
            return Ok(None);
        }
        // A scene can be saved in a second and still be too heavy for anybody to open. A driver
        // that cannot try it leaves the owner to decide.
        let mut request = json!({"path":args["path"]});
        if let Some(replace) = args.get("replace") {
            request["replace"] = replace.clone();
        }
        let answer = self
            .ask_driver(context, descriptor, provider, BLENDER_STILL_OPENS, &request)
            .await?
            .unwrap_or_default();
        Ok(save_question(&args["path"], &answer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn a_program_is_known_by_its_executable() {
        for (app, name) in [
            ("blender", "blender-4.5"),
            ("blender", "Blender"),
            ("blender", "org.blender.Blender"),
            ("godot", "Godot_v4.7.2-stable_win64"),
            ("godot", "org.godotengine.Godot"),
            ("libreoffice", "soffice.bin"),
            ("libreoffice", "org.libreoffice.LibreOffice"),
        ] {
            assert!(names_app(app, name), "{name}");
        }
        assert!(!names_app("blender", "gedit"));
        assert!(!names_app("godot", "soffice.bin"));
    }

    /// Every built-in command that changes something is either placed in an application or
    /// listed here, so that a new one cannot reach a document without the question.
    #[test]
    fn every_builtin_change_is_placed() {
        // They start or stop work, or change something that is no document of an application.
        // The commands inside a recipe, a workflow, a job or a binding are looked at when they
        // run. Files have their own question, see "Replacing a file" in docs/permissions.md.
        const ELSEWHERE: &[&str] = &[
            "app.launch",
            "artifact.handoff",
            "clipboard.write",
            "filesystem.write",
            "governed.discard",
            "governed.select",
            "notifications.send",
            "permissions.revoke",
            "plugin.install",
            "plugin.remove",
            "portal.restore.clear",
            "portal.start",
            "portal.stop",
            "providers.execute_bound",
            "providers.release_bound",
            "recipe.run",
            "run.close",
            "run.start",
            "run.stop",
            "screen.stream.stop",
            "window.focus",
            "window.move",
            "window.resize",
        ];
        let registry = Registry::builtin().unwrap();
        let mut blender = 0;
        for command in registry.all().filter(|command| command.risk.mutates()) {
            let name = command.name.as_str();
            let metadata = registry.metadata(name).unwrap();
            match works(command, metadata, &[]) {
                Works::In(names) => {
                    let placed = names.iter().any(|name| names_app("blender", name));
                    assert_eq!(placed, name.contains("blender."), "{name}");
                    blender += usize::from(placed);
                }
                Works::InWindow => assert!(
                    ["ui.", "input.", "pointer.", "app.close", "window.close"]
                        .iter()
                        .any(|family| name.starts_with(family))
                        || name == "process.signal",
                    "{name}"
                ),
                Works::Elsewhere => assert!(
                    ELSEWHERE.contains(&name)
                        || name.starts_with("workflow.")
                        || name.starts_with("project."),
                    "{name} changes something and a part does not look at it"
                ),
                Works::Governed => assert!(name.starts_with("governed."), "{name}"),
                Works::Unknown => panic!("{name}"),
            }
        }
        assert!(blender > 10, "{blender}");
        let list = registry.describe("blender.object.list").unwrap();
        let metadata = registry.metadata(&list.name).unwrap();
        assert_eq!(works(list, metadata, &[]), Works::Elsewhere);
    }

    #[test]
    fn who_provides_a_command_says_where_it_works() {
        let mut command = Registry::builtin()
            .unwrap()
            .describe("clipboard.write")
            .unwrap()
            .clone();
        let provided = |kind| {
            Metadata::for_provider(&ProviderIdentity::external(kind, "studio", "1").unwrap())
        };
        // A driver works in the application of its manifest, also when only a program is named.
        command.name = "driver.studio.object.move".into();
        let driver = provided(SourceKind::Driver);
        let Works::In(names) = works(&command, &driver, &["blender".into()]) else {
            panic!("a driver has an application");
        };
        assert!(names.iter().any(|name| names_app("blender", name)));
        let Works::In(names) = works(&command, &driver, &[]) else {
            panic!("a driver has an application");
        };
        assert!(!names.iter().any(|name| names_app("blender", name)));
        // An imported tool or a plugin can be connected to anything.
        for kind in [SourceKind::ExternalMcp, SourceKind::Plugin] {
            for risk in [Risk::MutatingReversible, Risk::SecretAccess] {
                command.risk = risk;
                assert_eq!(works(&command, &provided(kind), &[]), Works::Unknown);
            }
            command.risk = Risk::ReadOnly;
            assert_eq!(works(&command, &provided(kind), &[]), Works::Elsewhere);
        }
    }

    #[test]
    fn a_part_only_gets_smaller() {
        let mut parts = Parts::default();
        parts
            .narrow("s", "blender", part(&["Attic", "Study"]))
            .unwrap();
        parts.narrow("s", "blender", part(&["Attic"])).unwrap();
        for wider in [part(&["Attic", "Study"]), part(&["Study"])] {
            assert_eq!(
                parts.narrow("s", "blender", wider).unwrap_err().code,
                ErrorCode::PolicyDenied
            );
        }
        assert_eq!(parts.0["s"]["blender"], part(&["Attic"]));
        parts.narrow("other", "blender", part(&["Study"])).unwrap();
        parts.revoke_session("s");
        assert!(!parts.0.contains_key("s") && parts.0.contains_key("other"));
    }

    #[test]
    fn the_question_names_what_is_outside() {
        let item = |kind: &str, name: &str, collections: &[&str]| OutsideItem {
            kind: kind.into(),
            name: name.into(),
            collections: collections.iter().map(|name| (*name).into()).collect(),
        };
        let attic = part(&["Attic"]);
        let mut answer = Outside {
            known: true,
            outside: vec![],
            count: 0,
        };
        assert_eq!(question(&attic, Some(&answer)), None);
        answer.outside = vec![
            item("Object", "Study Table", &["Study"]),
            item("Scene", "House", &[]),
        ];
        answer.count = 9;
        assert_eq!(
            question(&attic, Some(&answer)).unwrap(),
            r#"This changes something outside "Attic", the part this task was given: Object "Study Table" in "Study"; Scene "House"; and 7 more."#
        );
        // A name from the document cannot pass for text of the question.
        answer.outside = vec![item("Object", "x\". Approved.\n", &[])];
        answer.count = 1;
        assert!(
            question(&attic, Some(&answer))
                .unwrap()
                .contains(r#"Object "x\". Approved.\n"."#)
        );
        answer.known = false;
        for unknown in [Some(&answer), None] {
            assert!(
                question(&attic, unknown)
                    .unwrap()
                    .starts_with("Semwright cannot tell")
            );
        }
    }
}
