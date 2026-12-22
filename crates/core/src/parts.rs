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

mod places;

/// The applications that have parts. Only first-party drivers.
const APPS: [&str; 3] = ["blender", "godot", "libreoffice"];
/// The read-only commands of the drivers that say what a change reaches and where.
const BLENDER_OUTSIDE: &str = "driver.blender.semantic.outside";
const GODOT_SESSIONS: &str = "driver.godot.session.list";
const GODOT_PROJECT: &str = "driver.godot.project.inspect";

/// Whether a command changes a document through the program's own window. Moving a window or
/// bringing it to the front changes nothing in it.
fn works_a_window(command: &str) -> bool {
    ["ui.", "input.", "pointer."]
        .iter()
        .any(|family| command.starts_with(family))
        || matches!(command, "app.close" | "window.close")
}

/// Whether a program is the application, by the name of its executable: `blender`, `blender-4.5`,
/// `Godot_v4.7.2-stable_win64`, `soffice.bin`.
fn is_program(app: &str, program: &str) -> bool {
    let program = program.to_lowercase();
    program.starts_with(app) || (app == "libreoffice" && program.starts_with("soffice"))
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
            "Semwright cannot tell whether this stays inside {part}, the part this task was given."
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
        "This changes something outside {part}, the part this task was given: {named}."
    ))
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
    /// belongs to its application and an imported tool to the one it was connected for. A change
    /// made through a window belongs to the program behind it, and when nothing can name that
    /// program it may be any of them.
    pub(super) async fn part_of(
        &self,
        session: &str,
        descriptor: &CommandDescriptor,
        app: Option<&str>,
        reference: Option<&Reference>,
    ) -> Result<Option<(&'static str, BTreeSet<String>)>> {
        if !descriptor.risk.mutates() {
            return Ok(None);
        }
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
        let program = if works_a_window(&descriptor.name) {
            let Some(program) = self.window_program(reference).await else {
                return Ok(APPS
                    .iter()
                    .find_map(|app| Some((*app, parts.get(*app)?.clone()))));
            };
            program
        } else {
            app.unwrap_or_default().to_owned()
        };
        let belongs = |app: &str| {
            is_program(app, &program)
                || descriptor
                    .name
                    .strip_prefix("driver.")
                    .and_then(|name| name.strip_prefix(app))
                    .is_some_and(|rest| rest.starts_with('.'))
        };
        Ok(APPS
            .iter()
            .find(|app| belongs(app))
            .and_then(|app| Some((*app, parts.get(*app)?.clone()))))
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
        application: Option<&str>,
        reference: Option<&Reference>,
        provider: Option<&ProviderLease>,
    ) -> Result<Option<String>> {
        let Some((app, part)) = self
            .part_of(&context.session, descriptor, application, reference)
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
        Ok(question(&part, answer.as_ref()))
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
        for (app, program) in [
            ("blender", "blender-4.5"),
            ("blender", "Blender"),
            ("godot", "Godot_v4.7.2-stable_win64"),
            ("libreoffice", "soffice.bin"),
        ] {
            assert!(is_program(app, program), "{program}");
        }
        assert!(!is_program("blender", "gedit"));
        assert!(!is_program("godot", "soffice.bin"));
        assert!(works_a_window("ui.set_text") && works_a_window("app.close"));
        assert!(!works_a_window("window.move") && !works_a_window("driver.blender.object.create"));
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
