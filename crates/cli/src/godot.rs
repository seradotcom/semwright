//! `semwright godot ...`: connect the Godot projects the owner already has.
//!
//! `connect` does in one command what the owner would otherwise do by hand: find Godot, install
//! the add-on, create the pairing secret, configure the driver and the broker, open the editor
//! and prove the connection with a scan that only reads. `disconnect` undoes all of it.
use crate::{blender::text_at, escape_terminal_text, print_result};
use clap::{Args, Subcommand};
use detect::{GodotVersion, Installation, Source};
use project::{Addon, Project};
use registration::{BrokerConfig, Connection, Record, Store, Tool};
use semwright_types::*;
use serde_json::{Value, json};
use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod broker;
mod detect;
mod project;
mod registration;

const DRIVER_PROGRAM: &str = "semwright-godot-driver";
/// Opening a large project the first time imports it, which can take many minutes. The command
/// does not wait for that.
const EDITOR_WAIT: Duration = Duration::from_secs(60);

#[derive(Subcommand, Debug)]
pub enum GodotCommand {
    /// List the Godot editors found on this computer.
    Detect {
        #[command(flatten)]
        select: Select,
    },
    /// Connect an existing Godot 4 project: install the add-on, pair the editor, open it and
    /// show what Semwright understands. Undo it with `semwright godot disconnect`.
    Connect(Connect),
    /// Open the editor of a connected project.
    Open {
        /// Project folder.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// Run the editor without a window.
        #[arg(long)]
        headless: bool,
        /// Restart a running broker without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Show the connected projects and whether their editors answer.
    Status,
    /// Remove the add-on and the connection, and give the project back as it was.
    Disconnect {
        /// Project folder.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// Disconnect even while the editor is open.
        #[arg(long)]
        force: bool,
        /// Restart a running broker without asking.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Args, Debug, Clone, Default)]
pub struct Select {
    /// Use this Godot editor instead of searching.
    #[arg(long, env = "SEMWRIGHT_GODOT", value_name = "FILE")]
    godot: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct Connect {
    /// Project folder, the one that holds project.godot.
    #[arg(default_value = ".")]
    project: PathBuf,
    #[command(flatten)]
    select: Select,
    /// Open the project with a newer or older Godot than the one that last saved it. Godot then
    /// rewrites project files.
    #[arg(long)]
    accept_upgrade: bool,
    /// Connect without opening the editor.
    #[arg(long)]
    no_launch: bool,
    /// Open the editor without a window.
    #[arg(long, conflicts_with = "no_launch")]
    headless: bool,
    /// Do not keep the private copy of Godot that runs checks, tests and exports.
    #[arg(long)]
    no_checks: bool,
    /// Also let generic file commands read and write the project folder. Without this, agents
    /// use the Godot commands only.
    #[arg(long)]
    allow_file_access: bool,
    /// Replace a different or edited Semwright add-on. The old folder is kept as a backup.
    #[arg(long)]
    force: bool,
    /// Answer yes to the questions of this command, such as restarting a running broker.
    #[arg(long)]
    yes: bool,
    /// Use this Godot driver program instead of the one installed with Semwright.
    #[arg(long, env = "SEMWRIGHT_GODOT_DRIVER", value_name = "FILE", hide = true)]
    driver: Option<PathBuf>,
}

struct Context<'a> {
    machine: bool,
    dry_run: bool,
    config_dir: &'a Path,
}

impl Context<'_> {
    fn say(&self, line: impl AsRef<str>) {
        if !self.machine {
            println!("{}", line.as_ref());
        }
    }

    /// Ask on the terminal. `None` when nobody can answer.
    fn confirm(&self, question: &str) -> Result<Option<bool>> {
        if self.machine || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return Ok(None);
        }
        print!("{question} [Y/n] ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer)? == 0 {
            return Ok(Some(false));
        }
        Ok(Some(matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "" | "y" | "yes"
        )))
    }
}

pub async fn run(
    command: &GodotCommand,
    config_dir: impl FnOnce() -> Result<PathBuf>,
    machine: bool,
    dry_run: bool,
) -> Result<()> {
    if let GodotCommand::Detect { select } = command {
        let found = detect::detect(select.godot.as_deref()).await?;
        return print_detection(&found, machine);
    }
    if cfg!(target_os = "macos") {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Connecting Godot projects needs the application driver sandbox, which is not available on macOS yet. Nothing was changed",
        ));
    }
    let config_dir = config_dir()?;
    let context = Context {
        machine,
        dry_run,
        config_dir: &config_dir,
    };
    match command {
        GodotCommand::Detect { .. } => Ok(()),
        GodotCommand::Connect(options) => connect(&context, options).await,
        GodotCommand::Open {
            project,
            headless,
            yes,
        } => open(&context, project, *headless, *yes).await,
        GodotCommand::Status => status(&context).await,
        GodotCommand::Disconnect {
            project,
            force,
            yes,
        } => disconnect(&context, project, *force, *yes).await,
    }
}

// ---------------------------------------------------------------------------------------
// Choosing Godot

fn describe(version: &GodotVersion) -> String {
    if version.certified() {
        format!("Godot {}", version.text())
    } else {
        format!("Godot {} (works, not certified)", version.text())
    }
}

/// The editor for this project, or why none fits.
fn choose_editor<'a>(
    project: &Project,
    found: &'a [Installation],
    explicit: bool,
    accept_upgrade: bool,
) -> Result<(&'a Installation, &'a GodotVersion)> {
    let wanted = project.wanted();
    let edition = if wanted.dotnet {
        ".NET edition of "
    } else {
        ""
    };
    if explicit
        && let Some(version) = found.first().and_then(|item| item.version.as_ref())
        && wanted.dotnet
        && !version.dotnet
    {
        return Err(Error::invalid(format!(
            "This project uses C#, so it needs the .NET edition of Godot. {} is the standard edition",
            version.text()
        )));
    }
    let chosen = detect::choose(found, wanted)
        .and_then(|item| item.version.as_ref().map(|version| (item, version)));
    let Some((item, version)) = chosen else {
        let series = wanted
            .series
            .filter(|series| *series >= detect::MIN_SUPPORTED)
            .map_or_else(|| "4.8".to_owned(), |series| series.to_string());
        return Err(Error::new(
            ErrorCode::NotFound,
            format!(
                "No {edition}Godot {} or newer was found. Install Godot {series} from godotengine.org, or run again with --godot <file>",
                detect::MIN_SUPPORTED
            ),
        ));
    };
    if let Some(series) = wanted.series
        && series != version.series()
        && !accept_upgrade
    {
        let choice = if series < detect::MIN_SUPPORTED {
            format!(
                "Semwright needs Godot {} or newer, so save a copy of the project and add --accept-upgrade to convert it",
                detect::MIN_SUPPORTED
            )
        } else {
            format!(
                "Install Godot {series}, name it with --godot <file>, or add --accept-upgrade if you want to convert the project"
            )
        };
        return Err(Error::new(
            ErrorCode::Conflict,
            format!(
                "This project was last saved with Godot {series}, and the {edition}Godot found is {}. Opening it would convert the project files. {choice}",
                version.text()
            ),
        ));
    }
    Ok((item, version))
}

fn print_detection(found: &[Installation], machine: bool) -> Result<()> {
    if machine {
        return print_result(
            &json!({
                "schema_version": 1,
                "minimum_supported": detect::MIN_SUPPORTED.to_string(),
                "installations": found.iter().map(Installation::view).collect::<Vec<_>>(),
            }),
            true,
        );
    }
    if found.is_empty() {
        println!(
            "No Godot editor was found. Install it from godotengine.org, or name one with --godot <file>."
        );
        return Ok(());
    }
    for item in found {
        let view = item.view();
        let (mark, version) = match &item.version {
            Some(version) if version.supported() => ("✓", describe(version)),
            Some(version) => (
                "✗",
                format!(
                    "Godot {} (Semwright needs Godot 4, {} or newer)",
                    version.text(),
                    detect::MIN_SUPPORTED
                ),
            ),
            None => ("✗", "unknown version".into()),
        };
        println!(
            "  {mark} {version}: {} ({})",
            text_at(&view, "/path"),
            text_at(&view, "/source")
        );
    }
    println!();
    println!("Next: semwright godot connect <project folder>");
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Open editors

/// Whether an editor has this project open, by the command lines of the running programs.
/// `None` when this computer does not tell.
fn editor_open(root: &Path) -> Option<bool> {
    let lines = running_editors()?;
    Some(
        lines
            .iter()
            .any(|(arguments, folder)| edits(root, arguments, folder.as_deref())),
    )
}

/// Whether a Godot command line edits the project at `root`.
fn edits(root: &Path, arguments: &[String], folder: Option<&Path>) -> bool {
    let editor = arguments
        .iter()
        .any(|argument| argument == "-e" || argument == "--editor");
    let resolve = |path: &str| {
        let path = Path::new(path);
        let path = match folder {
            Some(folder) if path.is_relative() => folder.join(path),
            _ => path.to_path_buf(),
        };
        std::fs::canonicalize(&path)
            .map(|path| crate::blender::plain_path(&path))
            .unwrap_or(path)
    };
    let named = arguments
        .iter()
        .position(|argument| argument == "--path")
        .and_then(|index| arguments.get(index + 1))
        .map(|path| resolve(path));
    let file = arguments
        .iter()
        .find(|argument| argument.ends_with("project.godot"))
        .and_then(|path| resolve(path).parent().map(Path::to_path_buf));
    // Opening project.godot itself opens the editor, also without --editor.
    if file.as_deref() == Some(root) {
        return true;
    }
    editor
        && match named {
            Some(named) => named == root,
            None => folder == Some(root),
        }
}

#[cfg(target_os = "linux")]
fn running_editors() -> Option<Vec<(Vec<String>, Option<PathBuf>)>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let Ok(line) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let arguments: Vec<String> = String::from_utf8_lossy(&line)
            .split('\0')
            .map(str::to_owned)
            .collect();
        let program = arguments.first().map(String::as_str).unwrap_or_default();
        if program.to_ascii_lowercase().contains("godot") {
            found.push((arguments, std::fs::read_link(entry.path().join("cwd")).ok()));
        }
    }
    Some(found)
}

/// Windows only tells other programs' command lines through its management service.
#[cfg(target_os = "windows")]
fn running_editors() -> Option<Vec<(Vec<String>, Option<PathBuf>)>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new(detect::windows_powershell()?)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_Process -Filter \"Name LIKE '%godot%'\" -ErrorAction Stop | ForEach-Object { $_.CommandLine }",
        ])
        // Set by a newer PowerShell, it hides the modules of this one.
        .env_remove("PSModulePath")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| (split_windows_line(line), None))
            .collect(),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn running_editors() -> Option<Vec<(Vec<String>, Option<PathBuf>)>> {
    None
}

/// Arguments of a Windows command line. Paths cannot hold quotes, so quotes only group.
#[cfg(any(target_os = "windows", test))]
fn split_windows_line(line: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let (mut current, mut quoted) = (String::new(), false);
    for c in line.trim().chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    arguments.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        arguments.push(current);
    }
    arguments
}

fn launch_editor(connection: &Connection, headless: bool) -> Result<u32> {
    let mut command = std::process::Command::new(&connection.godot);
    command
        .arg("--editor")
        .arg("--path")
        .arg(&connection.path)
        .current_dir(&connection.path)
        // The editor finds its pairing in the owner's data folder, never in the environment.
        .env_remove("SEMWRIGHT_GODOT_PORT")
        .env_remove("SEMWRIGHT_GODOT_PROJECT")
        .env_remove("SEMWRIGHT_GODOT_SECRET")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if headless {
        command
            .arg("--headless")
            .env("SEMWRIGHT_GODOT_HEADLESS", "1");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        // The editor outlives this command, so it must not hold the output its caller is reading.
        semwright_platform_services::keep_standard_streams();
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    // Not waited for: the editor keeps running after this command ends.
    Ok(command.spawn()?.id())
}

// ---------------------------------------------------------------------------------------
// Connect

/// Folders a project may not overlap, because agents get write access to the project.
fn refuse_location(root: &Path, store: &Store, config_dir: &Path) -> Result<()> {
    let home = crate::blender::UserEnv::from_env().home;
    if root.parent().is_none() || home.as_deref() == Some(root) {
        return Err(Error::invalid(
            "A drive root or your home folder cannot be connected; move the project to its own folder",
        ));
    }
    let mut private = vec![store.folder().to_path_buf(), config_dir.to_path_buf()];
    if let Ok(paths) = semwright_platform_services::paths() {
        private.extend([paths.config, paths.state, paths.runtime, paths.cache]);
    }
    if private
        .iter()
        .any(|private| crate::blender::overlaps(root, private))
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "The project overlaps Semwright's own folders; move it to a separate folder",
        ));
    }
    // The broker does not start with a grant like this one.
    let grant = semwright_policy::FilesystemGrant {
        name: String::new(),
        path: root.to_path_buf(),
        read: true,
        write: true,
    };
    if let Some(location) = home
        .and_then(|home| home.canonicalize().ok())
        .and_then(|home| grant.sensitive_location(&crate::blender::plain_path(&home)))
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            format!(
                "The project covers the sensitive location ~/{location}; move it to a separate folder"
            ),
        ));
    }
    Ok(())
}

fn driver_program(explicit: Option<&Path>) -> Result<PathBuf> {
    let path = match explicit {
        Some(path) => std::path::absolute(path)?,
        None => broker::sibling(DRIVER_PROGRAM)?,
    };
    if path.is_file() {
        return Ok(path);
    }
    Err(Error::new(
        ErrorCode::NotFound,
        format!(
            "The Godot driver is not installed: {} is missing. Install the complete Semwright package",
            path.display()
        ),
    ))
}

/// What `connect` decided, before it changes anything.
struct Plan {
    project: Project,
    connection: Connection,
    change: project::Change,
    editor: Option<bool>,
}

impl Plan {
    fn view(&self, status: &str) -> Value {
        json!({
            "schema_version": 1,
            "action": "connect",
            "status": status,
            "project": {
                "path": self.connection.path,
                "name": self.connection.name,
                "id": self.connection.id,
                "last_saved_with": self.project.series.map(|series| series.to_string()),
                "dotnet": self.project.dotnet,
            },
            "godot": {
                "path": self.connection.godot,
                "version": self.connection.godot_version,
            },
            "changes": {
                "addon": match self.change.addon {
                    Addon::Absent => "install",
                    Addon::Current => "none",
                    Addon::Outdated => "update",
                    Addon::Different => "replace",
                },
                "project_godot": if self.change.enables_plugin() { "enable-plugin" } else { "none" },
            },
            "file_access": self.connection.file_access,
            "editor_was_open": self.editor,
        })
    }
}

async fn connect(context: &Context<'_>, options: &Connect) -> Result<()> {
    let store = Store::open()?;
    let project = Project::open(&options.project)?;
    refuse_location(&project.root, &store, context.config_dir)?;
    let seen = store.load()?;
    let mut record = seen.clone();
    let id = project.id();
    // A project that moved keeps its undo record, so that disconnecting still restores it.
    let earlier = match record
        .find(&id)
        .or_else(|| record.moved_from(&project.name))
    {
        Some(earlier) => {
            let earlier = earlier.clone();
            record
                .projects
                .retain(|project| project.id == id || project.id != earlier.id);
            Some(earlier)
        }
        None => None,
    };
    registration::has_room(&record, &id)?;
    let mut config = BrokerConfig::read(context.config_dir)?;
    config.refuse_other_driver(&store)?;

    let explicit = options.select.godot.as_deref();
    let found = detect::detect(explicit).await?;
    let (editor, version) =
        choose_editor(&project, &found, explicit.is_some(), options.accept_upgrade)?;
    if editor.source == Source::Downloads && !options.yes && !context.dry_run {
        let question = format!(
            "Use {} from your downloads folder?",
            escape_terminal_text(&editor.path.display().to_string())
        );
        if context.confirm(&question)? != Some(true) {
            return Err(Error::new(
                ErrorCode::ConsentRequired,
                format!(
                    "Godot was only found in a downloads folder. If it is yours, run again with --godot \"{}\"",
                    editor.path.display()
                ),
            ));
        }
    }
    let driver = driver_program(options.driver.as_deref())?;
    let change = project::plan(
        &project,
        earlier.as_ref().map(|connection| &connection.undo),
        &store.backups(),
        options.force,
    )?;
    let connection = Connection {
        path: project.root.clone(),
        id,
        name: project.name.clone(),
        godot: editor.path.clone(),
        godot_version: version.text(),
        series: registration::series_text(version),
        file_access: options.allow_file_access,
        // The driver runs one sealed file, and those editions need more than that.
        checks: !options.no_checks && !version.dotnet && editor.source != Source::Flatpak,
        undo: change.undo.clone(),
    };
    let mut planned = record.clone();
    planned
        .projects
        .retain(|project| project.id != connection.id);
    planned.projects.push(connection.clone());
    config.refuse_opened_folders(&store, &planned, Some(&connection.id))?;
    let mut plan = Plan {
        editor: editor_open(&project.root),
        project,
        connection,
        change,
    };
    if context.dry_run {
        let view = plan.view("would-connect");
        return if context.machine {
            print_result(&view, true)
        } else {
            print_plan(&plan, version, &config.path);
            Ok(())
        };
    }

    context.say(format!(
        "Connecting \"{}\" with {}",
        escape_terminal_text(&plan.connection.name),
        describe(version)
    ));
    if plan.connection.checks && !detect::signature_accepted(&editor.path).await {
        plan.connection.checks = false;
        context.say(
            "  ! Windows could not verify the signature of this Godot, so Semwright will not check, test or export the project",
        );
    }
    store.prepare()?;
    config.prepare()?;
    let _lock = store.lock(&seen)?;
    let previous = config.text().map(str::to_owned);
    let running = broker::find(&config.path).await?;
    let serving = match &running {
        broker::Found::Stopped => false,
        broker::Found::Ours(running) => broker::driver_problem(running).is_none(),
        broker::Found::Foreign { .. } => true,
    };
    register(
        &store,
        &seen,
        &mut record,
        &mut config,
        &plan,
        &driver,
        serving,
    )
    .await?;
    context.say(match plan.change.addon {
        Addon::Current => "  ✓ The add-on was already installed",
        _ => "  ✓ Add-on installed in addons/semwright and turned on",
    });

    let mut view = plan.view("connected");
    view["checks"] = json!(record.checks().is_some());
    let ready = match refresh_broker(context, &store, &config, &record, options.yes).await {
        Ok(Some(mut client)) => broker::ask(
            &mut client,
            "driver.godot.adoption.scan",
            json!({"project": plan.connection.id}),
        )
        .await
        .map(|scan| Some((client, scan)))
        .map_err(|error| {
            Error::new(
                error.code,
                format!("Semwright could not read the project: {}", error.message),
            )
        }),
        Ok(None) => Ok(None),
        Err(error) => Err(error),
    };
    let (mut client, scan) = match ready {
        Ok(Some(ready)) => ready,
        Ok(None) => {
            view["status"] = json!("restart-needed");
            return finish(context, &plan, &view, None);
        }
        Err(error) => {
            let undone = step_back(
                &store,
                &mut record,
                &mut config,
                &plan,
                previous,
                running != broker::Found::Stopped,
                earlier.is_none(),
            )
            .await;
            let outcome = match undone {
                Ok(()) if earlier.is_none() => "The connection was undone".to_owned(),
                Ok(()) => "The broker has its earlier configuration again".to_owned(),
                Err(problem) => format!(
                    "Not everything could be undone: {}. Close the project in Godot and run `semwright godot disconnect \"{}\"`",
                    problem.message.trim_end_matches('.'),
                    plan.connection.path.display()
                ),
            };
            return Err(Error::new(
                error.code,
                format!("{}. {outcome}", error.message.trim_end_matches('.')),
            ));
        }
    };
    context.say("  ✓ Semwright is running with the project");
    view["scan"] = scan["summary"].clone();

    if plan.editor != Some(true) && !options.no_launch {
        view["editor_pid"] = json!(launch_editor(&plan.connection, options.headless)?);
        context.say("  … Opening the Godot editor");
    }
    if plan.editor == Some(true) || !options.no_launch {
        let wait = if plan.editor == Some(true) && !plan.change.is_empty() {
            // The open editor loads the add-on when the owner reloads the project.
            Duration::from_secs(3)
        } else {
            EDITOR_WAIT
        };
        let session = wait_for_editor(&mut client, &plan.connection.id, wait).await;
        view["editor_connected"] = json!(session.is_some());
    }
    finish(context, &plan, &view, Some(&scan))
}

/// Write everything the broker and the editor read, then change the project. A failure before the
/// project is touched leaves no trace of the connection. `before` is the record on disk.
async fn register(
    store: &Store,
    before: &Record,
    record: &mut Record,
    config: &mut BrokerConfig,
    plan: &Plan,
    driver: &Path,
    serving: bool,
) -> Result<()> {
    let connection = plan.connection.clone();
    let result = async {
        if before.projects.is_empty() {
            record.added_authority = !config.allows_driver()?;
        }
        record.driver = Some(store.keep_program(driver, "semwright-godot-driver")?.0);
        if connection.checks {
            let (path, sha256) = store.keep_program(&connection.godot, "godot")?;
            record.tool = Some(Tool {
                path,
                sha256,
                series: connection.series.clone(),
                source: connection.godot.clone(),
            });
        }
        store.pair(record, &connection, serving)?;
        match record
            .projects
            .iter_mut()
            .find(|project| project.id == connection.id)
        {
            Some(existing) => *existing = connection,
            None => record.projects.push(connection),
        }
        if record == before {
            return Ok(());
        }
        store.rehearse(record, &broker::sandbox_helper()?).await
    }
    .await;
    if let Err(error) = result {
        *record = before.clone();
        let _ = if record.projects.is_empty() {
            store.remove()
        } else {
            store.tidy(record)
        };
        return Err(Error::new(
            error.code,
            format!(
                "The Godot driver could not start on this computer, so nothing was changed: {}",
                error.message
            ),
        ));
    }
    let previous = config.text().map(str::to_owned);
    project::back_up(&plan.project, &plan.change)?;
    store.save(record)?;
    if let Err(error) = project::apply(&plan.project, &plan.change, &store.backups())
        .and_then(|()| store.publish(record, config))
    {
        let restored = if config.text() == previous.as_deref() {
            Ok(())
        } else {
            config.restore(previous)
        };
        // The record keeps what a project that cannot be given back now still needs.
        project::undo(&plan.project.root, &plan.change.undo, &store.backups())?;
        store.save(before)?;
        restored?;
        return Err(error);
    }
    store.tidy(record)
}

/// Take back a connection that does not work. Other applications depend on the broker, so its
/// working configuration comes first, and a later step that fails does not stop the others.
async fn step_back(
    store: &Store,
    record: &mut Record,
    config: &mut BrokerConfig,
    plan: &Plan,
    previous: Option<String>,
    was_running: bool,
    is_new: bool,
) -> Result<()> {
    let stopped = match broker::find(&config.path).await {
        Ok(broker::Found::Ours(failed)) => broker::stop(&failed).await,
        Ok(_) => Ok(()),
        Err(error) => Err(error),
    };
    let restored = config.restore(previous);
    let undone = if is_new {
        give_back(store, record, config, plan)
    } else {
        Ok(())
    };
    let started = if was_running {
        match broker::sibling("semwrightd") {
            Ok(daemon) => broker::start(&daemon, &config.path).await.map(|_| ()),
            Err(error) => Err(error),
        }
    } else {
        Ok(())
    };
    restored.and(undone).and(stopped).and(started)
}

/// Give the project back and drop its connection. When the project cannot be given back now, only
/// its access goes; the record stays, so that `disconnect` can finish.
fn give_back(
    store: &Store,
    record: &mut Record,
    config: &mut BrokerConfig,
    plan: &Plan,
) -> Result<()> {
    let undone = project::undo(&plan.project.root, &plan.change.undo, &store.backups());
    if undone.is_ok() {
        return forget(store, record, config, &plan.connection);
    }
    let mut without = record.clone();
    without
        .projects
        .retain(|project| project.id != plan.connection.id);
    store.publish(&mut without, config)?;
    store.save(record)?;
    undone.map(|_| ())
}

/// Drop a connection and everything it was given.
fn forget(
    store: &Store,
    record: &mut Record,
    config: &mut BrokerConfig,
    connection: &Connection,
) -> Result<()> {
    record
        .projects
        .retain(|project| project.id != connection.id);
    store.publish(record, config)?;
    if let Some(original) = &connection.undo.previous_settings {
        let _ = std::fs::remove_file(original);
    }
    if record.projects.is_empty() {
        store.remove()
    } else {
        store.tidy(record)
    }
}

/// Make the broker see the configuration. `None` when the owner has to restart it.
async fn refresh_broker(
    context: &Context<'_>,
    store: &Store,
    config: &BrokerConfig,
    record: &Record,
    yes: bool,
) -> Result<Option<semwright_protocol::Client>> {
    let found = broker::find(&config.path).await?;
    let stale = found.is_stale(record.changed_ms);
    match found {
        broker::Found::Ours(running) if stale || broker::driver_problem(&running).is_some() => {
            let question = "Semwright is running and must restart. Work an agent is doing now will stop. Restart it?";
            if !yes && context.confirm(question)? != Some(true) {
                return Ok(None);
            }
            broker::stop(&running).await?;
        }
        broker::Found::Foreign { how, .. } if stale => {
            context.say(format!("  ! {}", escape_terminal_text(&how)));
            return Ok(None);
        }
        broker::Found::Stopped => store.protect_secrets(record)?,
        _ => {}
    }
    let client = broker::start(&broker::sibling("semwrightd")?, &config.path).await?;
    if let broker::Found::Ours(running) = broker::find(&config.path).await?
        && let Some(reason) = broker::driver_problem(&running)
    {
        return Err(Error::unavailable(format!(
            "The Godot driver did not start: {reason}"
        )));
    }
    Ok(Some(client))
}

async fn wait_for_editor(
    client: &mut semwright_protocol::Client,
    project: &str,
    wait: Duration,
) -> Option<Value> {
    let started = Instant::now();
    loop {
        if let Some(session) = broker::paired_editor(client, project).await {
            return Some(session);
        }
        if started.elapsed() >= wait {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn print_plan(plan: &Plan, version: &GodotVersion, config: &Path) {
    println!(
        "Would connect \"{}\" with {}. Nothing was changed.",
        escape_terminal_text(&plan.connection.name),
        describe(version)
    );
    let addon = match plan.change.addon {
        Addon::Absent => "install the add-on in",
        Addon::Current => "keep the add-on in",
        Addon::Outdated => "update the add-on in",
        Addon::Different => "move to a backup and replace the add-on in",
    };
    println!(
        "  • {addon} {}",
        escape_terminal_text(&plan.project.addon_folder().display().to_string())
    );
    if plan.change.enables_plugin() {
        println!("  • turn the add-on on in project.godot");
    }
    println!(
        "  • give the Godot driver access to the project in {}",
        escape_terminal_text(&config.display().to_string())
    );
    println!("  • start or restart Semwright, and open the editor");
}

fn finish(context: &Context<'_>, plan: &Plan, view: &Value, scan: Option<&Value>) -> Result<()> {
    if context.machine {
        return print_result(view, true);
    }
    if let Some(scan) = scan {
        print_scan(scan);
    }
    let project = escape_terminal_text(&plan.connection.path.display().to_string());
    println!();
    if view["status"] == "restart-needed" {
        println!("Prepared. Restart Semwright (or your MCP client) to finish, then run:");
        println!("  semwright godot open \"{project}\"");
        return Ok(());
    }
    match (view["editor_connected"].as_bool(), plan.editor) {
        (Some(true), _) => println!("Connected. The editor answers and agents can work on it."),
        (Some(false), Some(true)) => println!(
            "Almost there. The project is open in Godot: choose Project > Reload Current Project to load the add-on."
        ),
        (Some(false), _) => println!(
            "Connected. Godot is still opening the project, which can take minutes the first time. `semwright godot status` shows when it answers."
        ),
        (None, _) => {
            println!("Connected. Open the editor with: semwright godot open \"{project}\"")
        }
    }
    println!("Undo with: semwright godot disconnect \"{project}\"");
    Ok(())
}

fn print_scan(scan: &Value) {
    let count = |key: &str| scan["summary"][key].as_u64().unwrap_or(0);
    println!(
        "  ✓ Read {} files without changing any. Of {} parts of the project, Semwright edits {} fully and {} in part; {} are code; {} are left untouched.",
        count("files"),
        count("entries"),
        count("semantic"),
        count("partial"),
        count("code"),
        count("opaque"),
    );
}

// ---------------------------------------------------------------------------------------
// Open, status, disconnect

/// The connection of a project folder, also when the folder no longer exists.
fn connected<'a>(record: &'a Record, path: &Path) -> Result<&'a Connection> {
    let folder = if path.file_name().is_some_and(|name| name == "project.godot") {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    let absolute = std::path::absolute(folder)?;
    let root = std::fs::canonicalize(&absolute)
        .map(|path| crate::blender::plain_path(&path))
        .unwrap_or(absolute);
    record
        .find(&project::project_id(&root))
        .ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                format!(
                    "This project is not connected: {}. `semwright godot status` lists the ones that are",
                    root.display()
                ),
            )
        })
}

async fn open(context: &Context<'_>, path: &Path, headless: bool, yes: bool) -> Result<()> {
    let store = Store::open()?;
    let mut record = store.load()?;
    let connection = &connected(&record, path)?.clone();
    if !connection.present() {
        return Err(moved(connection));
    }
    if !connection.godot.is_file() {
        return Err(Error::new(
            ErrorCode::NotFound,
            format!(
                "The Godot of this project is gone: {}. Run `semwright godot connect` again to choose another",
                connection.godot.display()
            ),
        ));
    }
    let view = json!({
        "schema_version": 1,
        "action": "open",
        "project": connection.path,
        "godot": connection.godot,
    });
    if context.dry_run {
        return print_result(&view, context.machine);
    }
    let mut config = BrokerConfig::read(context.config_dir)?;
    config.refuse_opened_folders(&store, &record, None)?;
    let lock = store.lock(&record)?;
    // Leaves out a project that was moved or deleted since, which would keep the driver off.
    store.publish(&mut record, &mut config)?;
    let Some(mut client) = refresh_broker(context, &store, &config, &record, yes).await? else {
        return Err(Error::unavailable(
            "Semwright has to restart to see this project. Restart it or your MCP client, or run this command with --yes",
        ));
    };
    drop(lock);
    let mut view = view;
    let mut session = broker::paired_editor(&mut client, &connection.id).await;
    if session.is_none() {
        if editor_open(&connection.path) == Some(true) {
            context.say("The project is already open in Godot. Waiting for it to answer.");
        } else {
            view["editor_pid"] = json!(launch_editor(connection, headless)?);
            context.say("Opening the Godot editor.");
        }
        session = wait_for_editor(&mut client, &connection.id, EDITOR_WAIT).await;
    }
    view["editor_connected"] = json!(session.is_some());
    if context.machine {
        return print_result(&view, true);
    }
    println!(
        "{}",
        if session.is_some() {
            "Connected. The editor answers and agents can work on it."
        } else {
            "Godot has not answered yet. If it is still importing, `semwright godot status` shows when it does. If it is open, choose Project > Reload Current Project."
        }
    );
    Ok(())
}

fn moved(connection: &Connection) -> Error {
    Error::new(
        ErrorCode::NotFound,
        format!(
            "The project is no longer in {0}. Run `semwright godot connect` in the folder where it is now, or `semwright godot disconnect \"{0}\"` if it is gone",
            connection.path.display()
        ),
    )
}

async fn status(context: &Context<'_>) -> Result<()> {
    let store = Store::open()?;
    let record = store.load()?;
    let config = BrokerConfig::read(context.config_dir)?;
    let found = broker::find(&config.path).await?;
    let stale = found.is_stale(record.changed_ms);
    let problem = match &found {
        broker::Found::Ours(running) => broker::driver_problem(running),
        _ => None,
    };
    let mut client = match found {
        broker::Found::Stopped => None,
        _ => broker::connect().await.ok(),
    };
    let running = client.is_some();
    let stale = !record.projects.is_empty() && stale;
    let mut projects = Vec::new();
    for connection in &record.projects {
        let addon = if connection.present() {
            match project::addon_state(&connection.path, Some(&connection.undo.addon))? {
                Addon::Absent => "missing",
                Addon::Current => "current",
                Addon::Outdated => "outdated",
                Addon::Different => "edited",
            }
        } else {
            "project-missing"
        };
        let session = match &mut client {
            Some(client) => broker::paired_editor(client, &connection.id).await,
            None => None,
        };
        projects.push(json!({
            "path": connection.path,
            "name": connection.name,
            "id": connection.id,
            "godot_version": connection.godot_version,
            "addon": addon,
            "editor_connected": session.is_some(),
        }));
    }
    // A grant the owner added later can keep the broker from starting.
    let refused = config
        .refuse_opened_folders(&store, &record, None)
        .err()
        .map(|error| error.message);
    let view = json!({
        "schema_version": 1,
        "broker_running": running,
        "configuration_problem": refused,
        "restart_needed": stale,
        "driver_problem": problem,
        "checks": record.checks().is_some(),
        "projects": projects,
    });
    if context.machine {
        return print_result(&view, true);
    }
    if projects.is_empty() {
        println!("No Godot project is connected. Next: semwright godot connect <project folder>");
        return Ok(());
    }
    println!(
        "Semwright is {}.",
        match (running, stale) {
            (true, true) => "running, and has to restart to see the latest connections",
            (true, false) => "running",
            (false, _) => "not running",
        }
    );
    if let Some(problem) = view["configuration_problem"].as_str() {
        println!(
            "Semwright cannot start with this configuration: {}",
            escape_terminal_text(problem)
        );
    }
    if let Some(problem) = view["driver_problem"].as_str() {
        println!("The Godot driver is off: {}", escape_terminal_text(problem));
    }
    for project in &projects {
        let connected = project["editor_connected"] == true;
        let state = match project["addon"].as_str().unwrap_or_default() {
            "project-missing" => "the project folder is gone; disconnect it",
            "missing" => "the add-on is missing; connect it again",
            _ if connected => "the editor answers",
            "outdated" => "the add-on is from an earlier Semwright; connect it again to update",
            _ => "the editor is not open",
        };
        println!(
            "  {} {} ({}): {state}",
            if connected { "✓" } else { "•" },
            text_at(project, "/name"),
            text_at(project, "/path"),
        );
    }
    Ok(())
}

async fn disconnect(context: &Context<'_>, path: &Path, force: bool, yes: bool) -> Result<()> {
    let store = Store::open()?;
    let mut record = store.load()?;
    let connection = connected(&record, path)?.clone();
    let mut config = BrokerConfig::read(context.config_dir)?;
    let mut view = json!({
        "schema_version": 1,
        "action": "disconnect",
        "status": "would-disconnect",
        "project": connection.path,
    });
    if context.dry_run {
        if context.machine {
            return print_result(&view, true);
        }
        println!(
            "Would remove the add-on from {} and its access. Nothing was changed.",
            escape_terminal_text(&connection.path.display().to_string())
        );
        return Ok(());
    }
    let answers = match broker::connect().await {
        Ok(mut client) => broker::paired_editor(&mut client, &connection.id)
            .await
            .is_some(),
        Err(_) => false,
    };
    if !force && (answers || editor_open(&connection.path) == Some(true)) {
        return Err(Error::new(
            ErrorCode::Conflict,
            "The project is open in Godot, which could write the add-on's settings back. Save and close the editor first, or add --force",
        ));
    }
    let lock = store.lock(&record)?;
    let undone = if connection.present() {
        Some(project::undo(
            &connection.path,
            &connection.undo,
            &store.backups(),
        )?)
    } else {
        None
    };
    forget(&store, &mut record, &mut config, &connection)?;
    // Restart only a broker that runs; nothing here needs one that does not.
    let refreshed = broker::find(&config.path).await? == broker::Found::Stopped
        || refresh_broker(context, &store, &config, &record, yes)
            .await?
            .is_some();
    drop(lock);
    if refreshed && record.projects.is_empty() {
        store.remove_released().await?;
    }
    view["status"] = json!("disconnected");
    view["undone"] = json!(undone);
    view["broker_restart_needed"] = json!(!refreshed);
    if context.machine {
        return print_result(&view, true);
    }
    println!(
        "Disconnected \"{}\".",
        escape_terminal_text(&connection.name)
    );
    match &undone {
        None => println!("  The project folder is gone, so only its access was removed."),
        Some(undone) => {
            println!(
                "  {}",
                if connection.undo.had_addon {
                    "The add-on was in the project before connecting, so it stays. It does nothing now."
                } else if undone.settings_exact {
                    "The add-on is gone and project.godot is exactly as it was before connecting."
                } else {
                    "The add-on is gone and turned off in project.godot, which kept your later changes."
                }
            );
            if let Some(kept) = &undone.kept_edits {
                println!(
                    "  The add-on had been edited, so it was moved to {}",
                    escape_terminal_text(&kept.display().to_string())
                );
            }
        }
    }
    if !refreshed {
        println!(
            "  Restart Semwright (or your MCP client): until then it keeps the access it started with."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn an_open_project_is_recognised_by_its_command_line() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::blender::plain_path(&temp.path().canonicalize().unwrap());
        let other = root.join("other");
        std::fs::create_dir(&other).unwrap();
        let path = root.display();
        let editing = [
            (format!("godot --path {path} --editor"), None),
            (format!("godot -e --path {path}"), None),
            (format!("godot {path}/project.godot"), None),
            ("godot -e".into(), Some(root.as_path())),
            ("godot -e --path ..".into(), Some(other.as_path())),
        ];
        for (line, folder) in editing {
            assert!(edits(&root, &words(&line), folder), "{line}");
        }
        let not_editing = [
            // The running game, the project manager, and the editor of another project.
            (format!("godot --path {path}"), None),
            ("godot".into(), Some(root.as_path())),
            (format!("godot -e --path {path}/other"), None),
            ("godot -e".into(), Some(other.as_path())),
        ];
        for (line, folder) in not_editing {
            assert!(!edits(&root, &words(&line), folder), "{line}");
        }
    }

    #[test]
    fn windows_command_lines_split_at_unquoted_spaces() {
        assert_eq!(
            split_windows_line(r#""C:\My Games\Godot.exe" --path "D:/a b" -e"#),
            [r"C:\My Games\Godot.exe", "--path", "D:/a b", "-e"]
        );
        assert!(split_windows_line("  ").is_empty());
    }

    fn project(features: &str) -> (tempfile::TempDir, Project) {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("project.godot"),
            format!(
                "config_version=5\n[application]\nconfig/features=PackedStringArray({features})\n"
            ),
        )
        .unwrap();
        let project = Project::open(temp.path()).unwrap();
        (temp, project)
    }

    fn installed(versions: &[&str]) -> Vec<Installation> {
        versions
            .iter()
            .map(|version| Installation {
                path: version.into(),
                source: Source::Path,
                version: detect::parse_version_output(version),
            })
            .collect()
    }

    #[test]
    fn a_project_is_never_converted_without_the_owners_word() {
        let found = installed(&["4.8.stable.official.x"]);
        let (_temp, older) = project("\"4.6\"");
        let error = choose_editor(&older, &found, false, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.message.contains("--accept-upgrade"), "{error}");
        assert!(choose_editor(&older, &found, false, true).is_ok());
        let (_temp, same) = project("\"4.8\"");
        assert!(choose_editor(&same, &found, false, false).is_ok());
        let (_temp, unknown) = project("");
        assert!(choose_editor(&unknown, &found, false, false).is_ok());
    }

    #[test]
    fn a_csharp_project_needs_the_dotnet_edition() {
        let (_temp, csharp) = project("\"4.7\", \"C#\"");
        let standard = installed(&["4.7.2.stable.official.x"]);
        let error = choose_editor(&csharp, &standard, false, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(error.message.contains(".NET"), "{error}");
        let error = choose_editor(&csharp, &standard, true, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        let both = installed(&["4.7.2.stable.official.x", "4.7.2.stable.mono.official.x"]);
        assert!(
            choose_editor(&csharp, &both, false, false)
                .unwrap()
                .1
                .dotnet
        );
    }
}
