//! User-facing parsing and rendering only. Every Semwright operation goes over broker IPC.
use clap::{Args, Parser, Subcommand};
use semwright_types::*;
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
};
mod app_connection;
pub mod blender;
pub mod connect;
pub mod godot;
mod local_broker;
pub mod mcp_connect;

#[derive(Parser, Debug)]
#[command(
    name = "semwright",
    version,
    about = "Typed, policy-scoped desktop and application automation",
    long_about = "Inspect and control supported desktop and application surfaces through one local capability broker. Run semwright setup once after installation; start semwrightd for broker-backed commands. Use commands search/describe to discover application adapters. JSON results go to stdout; diagnostics go to stderr. No shell/eval/confirmation approval command exists."
)]
pub struct Cli {
    #[arg(long, global = true, env = "SEMWRIGHT_SOCKET")]
    pub socket: Option<PathBuf>,
    #[arg(long, global = true, env = "SEMWRIGHT_SESSION_FILE")]
    pub session_file: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        env = "SEMWRIGHT_MCP_UPSTREAMS",
        help = "Owner-only MCP upstream registry; definitions never grant policy authority"
    )]
    pub mcp_upstreams: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Emit one machine-readable JSON result; no ANSI"
    )]
    pub json: bool,
    #[arg(
        long,
        global = true,
        help = "Validate permissions and return a plan without side effects"
    )]
    pub dry_run: bool,
    #[arg(
        long,
        global = true,
        help = "Explicit backend preference; never bypasses policy"
    )]
    pub backend: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Prepare a safe local observe-only configuration and MCP client snippet.
    Setup {
        /// Existing owner-private configuration directory; defaults to the platform location.
        #[arg(long)]
        config_dir: Option<PathBuf>,
    },
    /// Register Semwright in MCP clients. Explicit owner action: edits only the `semwright`
    /// entry, keeps a backup, never grants policy. Without arguments, lists clients.
    Connect {
        #[arg(value_enum)]
        clients: Vec<connect::ClientKind>,
        /// Connect every client whose configuration directory exists.
        #[arg(long, conflicts_with = "clients")]
        detected: bool,
        /// Remove the semwright entry instead of adding it.
        #[arg(long)]
        remove: bool,
        /// Print the entry to paste by hand and change nothing.
        #[arg(long, conflicts_with_all = ["detected", "remove"])]
        print: bool,
    },
    /// Find a local Blender, install the Semwright add-on, prepare a workspace, launch Blender
    /// and run a first verified task. Works with the Blender you already have (4.2 or newer).
    Blender {
        #[command(subcommand)]
        command: blender::BlenderCommand,
    },
    /// Connect an existing Godot 4 project with one command, open it, check it or disconnect it.
    Godot {
        #[command(subcommand)]
        command: godot::GodotCommand,
    },
    Doctor,
    #[command(visible_alias = "capability")]
    Capabilities {
        #[command(subcommand)]
        command: Capability,
    },
    Commands {
        #[command(subcommand)]
        command: Discovery,
    },
    /// Show which route each candidate command would take before anything executes.
    Route {
        #[command(subcommand)]
        command: Route,
    },
    /// Ask what a task needs under the permission policies, why an operation would be allowed,
    /// asked about or refused, and list or narrow the project's remembered rules. Nothing here
    /// can give a project more permissions; the owner does that in a Semwright window.
    Permissions {
        #[command(subcommand)]
        command: Permissions,
    },
    /// Universal gateway for every registered command, including application adapters.
    Execute {
        command: String,
        #[command(flatten)]
        args: JsonArgs,
    },
    App {
        #[command(subcommand)]
        command: App,
    },
    Window {
        #[command(subcommand)]
        command: Window,
    },
    Ui {
        #[command(subcommand)]
        command: Ui,
    },
    Input {
        #[command(subcommand)]
        command: Input,
    },
    Pointer {
        #[command(subcommand)]
        command: Pointer,
    },
    Portal {
        #[command(subcommand)]
        command: Portal,
    },
    Screen {
        #[command(subcommand)]
        command: Screen,
    },
    Clipboard {
        #[command(subcommand)]
        command: Clipboard,
    },
    /// Owner-facing configuration for federated MCP servers. Not an agent capability.
    Mcp {
        #[command(subcommand)]
        command: Mcp,
    },
    Recipe {
        #[command(subcommand)]
        command: Recipe,
    },
    /// Validate and package Agent Skills without treating their prose as execution authority.
    Skill {
        #[command(subcommand)]
        command: Skill,
    },
    /// Record, compile, verify and promote reusable operational workflows.
    Workflow {
        #[command(subcommand)]
        command: Workflow,
    },
    Plugin {
        #[command(subcommand)]
        command: Plugin,
    },
    /// Owner/developer tooling for persistent application drivers.
    Driver {
        #[command(subcommand)]
        command: DriverCommand,
    },
    Audit {
        #[command(subcommand)]
        command: Audit,
    },
    /// Stream redacted command events, not application content.
    Watch {
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
    /// Print XDG paths without contacting the broker.
    Config {
        #[command(subcommand)]
        command: Config,
    },
    Completions {
        shell: clap_complete::Shell,
    },
    Man,
}
#[derive(Subcommand, Debug)]
pub enum ListOnly {
    List,
}
#[derive(Subcommand, Debug)]
pub enum Config {
    Paths,
}
#[derive(Subcommand, Debug)]
pub enum Capability {
    List,
    Search {
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        risk: Option<String>,
        #[arg(long)]
        available: Option<bool>,
        #[arg(long)]
        tag: Vec<String>,
        #[arg(long)]
        object_type: Vec<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        revision: Option<u64>,
    },
    Describe {
        name: String,
    },
    Execute {
        command: String,
        #[command(flatten)]
        args: JsonArgs,
    },
}
#[derive(Subcommand, Debug)]
pub enum Route {
    /// Plan without executing: level (native, app API, accessibility, pixel input),
    /// fidelity and the reason every other candidate was rejected. Never falls back.
    Plan {
        /// Candidate commands for the same intent, without arguments.
        #[arg(
            conflicts_with = "candidates_json",
            required_unless_present_any = ["candidates_json", "intent"]
        )]
        commands: Vec<String>,
        /// JSON array of {"command", "args"} candidates; args resolve live references.
        #[arg(long)]
        candidates_json: Option<String>,
        /// Let Semwright propose the routes for an intent, such as text.set or element.activate.
        #[arg(long)]
        intent: Option<String>,
        /// JSON object describing what the intent acts on (app, ref, tab, node_id, object, role, name).
        #[arg(long, requires = "intent")]
        target_json: Option<String>,
        /// JSON value the intent applies, such as "new text", 42 or true.
        #[arg(long, requires = "intent")]
        value_json: Option<String>,
    },
}
#[derive(Subcommand, Debug)]
pub enum Permissions {
    /// Sort a task's steps into needed, optional, forbidden, unknown and allowed, and say which
    /// steps need a real unlocked desktop. Executes and approves nothing.
    Check {
        /// Required steps, as command names without arguments.
        #[arg(conflicts_with_all = ["steps_json", "intent"])]
        commands: Vec<String>,
        /// JSON array of {"command", "args", "optional"} steps.
        #[arg(long, conflicts_with = "intent")]
        steps_json: Option<String>,
        /// Check the routes Semwright proposes for an intent: the selected route is required and
        /// every other route is an optional alternative.
        #[arg(long)]
        intent: Option<String>,
        /// JSON object describing what the intent acts on.
        #[arg(long, requires = "intent")]
        target_json: Option<String>,
        /// JSON value the intent applies.
        #[arg(long, requires = "intent")]
        value_json: Option<String>,
    },
    /// Explain the decision for one command with its arguments, layer by layer.
    Explain {
        command: String,
        #[command(flatten)]
        args: JsonArgs,
    },
    /// List the project's rows, never rules and remembered rules with their use.
    List,
    /// Work in a project under its confirmed policy for this session; --read-only narrows it.
    Use {
        project: String,
        /// Display name for a new project, shown in the first-run question.
        #[arg(long)]
        name: Option<String>,
        /// Project folder. For a project without a policy, Semwright asks you how to start.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Refuse every change for the rest of this session.
        #[arg(long)]
        read_only: bool,
    },
    /// Remove remembered rules, or stop them with --suspend. Only ever narrows.
    Revoke {
        #[arg(required = true)]
        rules: Vec<String>,
        /// Keep the rules listed but stop them instead of removing them.
        #[arg(long)]
        suspend: bool,
    },
}
fn permissions_check_args(
    commands: &[String],
    steps_json: &Option<String>,
    intent: &Option<String>,
    target_json: &Option<String>,
    value_json: &Option<String>,
) -> Result<Value> {
    if intent.is_some() {
        return Ok(json!({"plan": route_plan_args(&[], &None, intent, target_json, value_json)?}));
    }
    let steps = match steps_json {
        Some(text) => {
            let value = route_json(text)?;
            if !value.is_array() {
                return Err(Error::invalid("Steps must be a JSON array"));
            }
            value
        }
        None if commands.is_empty() => {
            return Err(Error::invalid(
                "Name the task's commands, pass --steps-json or --intent",
            ));
        }
        None => json!(
            commands
                .iter()
                .map(|command| json!({"command":command}))
                .collect::<Vec<_>>()
        ),
    };
    Ok(json!({"steps":steps}))
}
#[derive(Subcommand, Debug)]
pub enum Discovery {
    Search {
        #[arg(default_value = "")]
        query: String,
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    Describe {
        name: String,
    },
}
#[derive(Args, Debug, Default)]
pub struct JsonArgs {
    #[arg(
        long,
        conflicts_with = "args_file",
        help = "JSON object; prefer --args-file - for sensitive values"
    )]
    pub args_json: Option<String>,
    #[arg(long, help = "Read a JSON object from a file, or - for stdin")]
    pub args_file: Option<PathBuf>,
}
#[derive(Args, Debug)]
pub struct Text {
    #[arg(
        long,
        conflicts_with = "text_stdin",
        required_unless_present = "text_stdin"
    )]
    pub text: Option<String>,
    #[arg(long, help = "Read exact UTF-8 text from stdin; no trimming")]
    pub text_stdin: bool,
}
#[derive(Subcommand, Debug)]
pub enum App {
    List,
    Launch {
        application: String,
        /// Activate the application's window. By default Windows starts it behind the
        /// window you are using.
        #[arg(long)]
        foreground: bool,
    },
    Close {
        reference: String,
    },
}
#[derive(Subcommand, Debug)]
pub enum Window {
    List,
    Focus {
        reference: String,
    },
    Close {
        reference: String,
    },
    Move {
        reference: String,
        x: i32,
        y: i32,
    },
    Resize {
        reference: String,
        width: u32,
        height: u32,
    },
}
#[derive(Subcommand, Debug)]
// `Ui::Find` intentionally owns its clap-parsed selector strings. Boxing individual CLI
// fields would add indirection to one-shot parser state without reducing persistent memory.
#[allow(clippy::large_enum_variant)]
pub enum Ui {
    Snapshot {
        #[arg(long)]
        app: Option<String>,
        #[arg(long, default_value_t = 200)]
        max_nodes: usize,
        #[arg(long, default_value_t = 5)]
        max_depth: usize,
        #[arg(long)]
        actionable: bool,
    },
    HitTest {
        x: i64,
        y: i64,
    },
    Find {
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        role: Option<String>,
        #[arg(long, conflicts_with = "name_regex")]
        name: Option<String>,
        #[arg(long)]
        name_regex: Option<String>,
        #[arg(long = "help-text", conflicts_with = "help_regex")]
        help_text: Option<String>,
        #[arg(long)]
        help_regex: Option<String>,
        #[arg(long)]
        framework: Option<String>,
        #[arg(long, value_name = "KEY=VALUE")]
        attribute: Vec<String>,
        #[arg(long)]
        relation: Option<String>,
        #[arg(long, requires = "relation")]
        relation_target: Option<String>,
        #[arg(long, value_parser = [
            "text", "value", "selection", "table", "document",
            "image", "hypertext", "scroll", "window", "transform"
        ])]
        facet: Option<String>,
        #[arg(long)]
        ancestor: Option<String>,
        #[arg(long)]
        action: Option<String>,
        #[arg(long)]
        state: Vec<String>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long, default_value_t = 500)]
        max_nodes: usize,
        /// Walk depth; defaults to 32 with --app and 8 for the whole desktop.
        #[arg(long)]
        max_depth: Option<usize>,
    },
    Invoke {
        reference: String,
        #[arg(long)]
        action: Option<String>,
    },
    SetText {
        reference: String,
        #[command(flatten)]
        text: Text,
    },
    ReadText {
        reference: String,
        #[arg(long, default_value_t = 4096)]
        max_chars: usize,
    },
    SetValue {
        reference: String,
        value: f64,
    },
    GetValue {
        reference: String,
    },
    Toggle {
        reference: String,
    },
    Expand {
        reference: String,
    },
    Select {
        reference: String,
        index: i32,
    },
}
#[derive(Subcommand, Debug)]
pub enum Input {
    Key {
        reference: String,
        keysym: u32,
    },
    Type {
        reference: String,
        #[command(flatten)]
        text: Text,
    },
}
#[derive(Subcommand, Debug)]
pub enum Pointer {
    Move {
        reference: String,
        dx: f64,
        dy: f64,
    },
    Click {
        reference: String,
        #[arg(long,default_value="left",value_parser=["left","middle","right"])]
        button: String,
    },
    Scroll {
        reference: String,
        dx: f64,
        dy: f64,
    },
}
#[derive(Subcommand, Debug)]
pub enum Portal {
    Start {
        #[arg(
            long,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true"
        )]
        keyboard: Option<bool>,
        #[arg(
            long,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true"
        )]
        pointer: Option<bool>,
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u32).range(0..=2))]
        persist_mode: u32,
        #[arg(long)]
        clipboard: bool,
    },
    Stop,
    Status,
    RestoreClear,
}
#[derive(Subcommand, Debug)]
pub enum Screen {
    Capture,
    /// Recognize text on screen (OCR) and list it as named elements with click points.
    ReadElements {
        /// Only return elements whose text matches.
        #[arg(long)]
        query: Option<String>,
        /// Require the whole element text to match the query.
        #[arg(long)]
        exact: bool,
        /// Read this window (a `win:` reference from `window list`) without the picker, where
        /// the backend supports it (Windows).
        #[arg(long = "ref", conflicts_with = "capture")]
        reference: Option<String>,
        /// Reuse an image returned earlier: a `cap:` id from `screen capture-window` or a path
        /// from `screen capture`.
        #[arg(long)]
        capture: Option<String>,
        /// Language tag to recognize (repeatable), for example en-US or es-MX.
        #[arg(long = "language")]
        languages: Vec<String>,
        #[arg(long, default_value_t = 0.0)]
        min_confidence: f64,
        #[arg(long, default_value_t = 200)]
        max_elements: u64,
    },
    StreamInfo,
    StreamStart {
        #[arg(long, default_value = "any")]
        source: String,
        #[arg(long)]
        multiple: bool,
        #[arg(long, default_value = "embedded")]
        cursor: String,
    },
    StreamCapture {
        #[arg(long, default_value_t = 0)]
        stream: usize,
        #[arg(long, default_value_t = 5_000)]
        timeout_ms: u64,
    },
    StreamStop,
}
#[derive(Subcommand, Debug)]
pub enum Clipboard {
    Read,
    Write {
        #[command(flatten)]
        text: Text,
    },
}
#[derive(Subcommand, Debug)]
pub enum Mcp {
    Upstream {
        #[command(subcommand)]
        command: McpUpstream,
    },
    /// Put an MCP server reached by URL behind Semwright in one step: add it, review its
    /// tools, and grant Semwright permission to use it. Restart the broker afterwards.
    Connect {
        /// Streamable HTTP endpoint, e.g. http://127.0.0.1:3845/mcp or https://host/mcp.
        url: String,
        /// Semwright name for the server (default: derived from the server's own name).
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        options: McpConnectOptions,
    },
    /// Find MCP servers reached by URL in your MCP clients' settings and put them behind
    /// Semwright. Without clients or --detected, lists what it finds and changes nothing.
    Import {
        #[arg(value_enum)]
        clients: Vec<connect::ClientKind>,
        /// Look in every supported client.
        #[arg(long, conflicts_with = "clients")]
        detected: bool,
        /// Import only these entries (by their name in the client).
        #[arg(long = "only", value_name = "NAME")]
        only: Vec<String>,
        #[command(flatten)]
        options: McpConnectOptions,
    },
}
#[derive(Args, Debug, Clone)]
pub struct McpConnectOptions {
    /// Read a bearer token from standard input.
    #[arg(long)]
    pub token_stdin: bool,
    /// Accept the suggested risk of every tool without asking.
    #[arg(long)]
    pub accept_suggested: bool,
    /// Grant Semwright permission to use the server (adds external-mcp:NAME to
    /// policy.allow) without asking.
    #[arg(long)]
    pub grant: bool,
    /// Replace an existing definition with the same name. For the same URL, its tool reviews
    /// and its stored token are kept unless you give a new token.
    #[arg(long)]
    pub replace: bool,
}
#[derive(Subcommand, Debug)]
pub enum McpUpstream {
    List,
    Inspect {
        slug: String,
    },
    Add {
        slug: String,
        program: PathBuf,
        #[arg(long = "arg", value_name = "ARG")]
        args: Vec<String>,
        #[arg(long)]
        sha256: Option<String>,
        #[arg(long)]
        expected_name: Option<String>,
        #[arg(long)]
        expected_version: Option<String>,
        #[arg(long, default_value_t = 30_000)]
        request_timeout_ms: u64,
        #[arg(long)]
        disabled: bool,
        #[arg(long)]
        replace: bool,
    },
    Enable {
        slug: String,
    },
    Disable {
        slug: String,
    },
    Remove {
        slug: String,
    },
    /// Launch the pinned executable, negotiate MCP and list its tools, then shut it down.
    Doctor {
        slug: String,
    },
    /// Add a remote MCP server reached over Streamable HTTP.
    AddRemote {
        slug: String,
        url: String,
        /// Read a bearer token from standard input and store it in an owner-only file.
        #[arg(long)]
        token_stdin: bool,
        #[arg(long)]
        expected_name: Option<String>,
        #[arg(long)]
        expected_version: Option<String>,
        #[arg(long, default_value_t = 30_000)]
        request_timeout_ms: u64,
        #[arg(long)]
        disabled: bool,
        #[arg(long)]
        replace: bool,
    },
    /// Replace or remove the stored bearer token of a remote server (read from stdin).
    Token {
        slug: String,
        #[arg(long)]
        remove: bool,
    },
    /// Connect, list the server's tools with their suggested and reviewed risk, disconnect.
    Tools {
        slug: String,
    },
    /// Let Semwright use a server that is already connected: adds external-mcp:SLUG to
    /// policy.allow. Its definition, reviews and token stay as they are.
    Grant {
        slug: String,
    },
    /// Record the risk of the server's tools. Reviewed read-only tools run without approval.
    Review {
        slug: String,
        /// Accept the suggested risk for every tool that has a suggestion.
        #[arg(long)]
        accept_suggested: bool,
        /// Set one tool's risk: TOOL=read_only|mutating_reversible|mutating|destructive|code_execution.
        #[arg(long = "set", value_name = "TOOL=RISK")]
        set: Vec<String>,
        /// Forget the review of a tool so it asks every time again.
        #[arg(long = "forget", value_name = "TOOL")]
        forget: Vec<String>,
    },
}
#[derive(Subcommand, Debug)]
pub enum Recipe {
    List,
    Validate {
        file: PathBuf,
    },
    Run {
        file: PathBuf,
        #[command(flatten)]
        inputs: JsonArgs,
    },
    Test {
        file: PathBuf,
        #[command(flatten)]
        inputs: JsonArgs,
    },
    Scaffold {
        name: String,
        output: PathBuf,
    },
}
#[derive(Subcommand, Debug)]
pub enum Skill {
    /// Pure static validation; never contacts the broker.
    Validate { path: PathBuf },
    /// Inspect manifest, resources and non-authoritative Semwright requirements.
    Inspect { path: PathBuf },
    /// Resolve declared requirements against the live capability catalog.
    Doctor { path: PathBuf },
    /// Create a minimal standard Skill plus optional Semwright requirements metadata.
    Scaffold { name: String, output: PathBuf },
    /// Generate a starter Skill around one existing capability or promoted Recipe.
    Export {
        capability: String,
        #[arg(long)]
        output: PathBuf,
    },
    /// Run objective static/catalog/schema conformance checks; never executes the Skill.
    Test { path: PathBuf },
    /// Pin current descriptor/provider/schema digests for reproducibility review.
    Lock { path: PathBuf },
    /// Produce a deterministic portable ZIP with one top-level Skill directory.
    Bundle { path: PathBuf, output: PathBuf },
}

#[derive(Subcommand, Debug)]
pub enum Workflow {
    Record {
        #[command(subcommand)]
        command: WorkflowRecord,
    },
    Traces,
    Show {
        trace_id: String,
    },
    DeleteTrace {
        trace_id: String,
    },
    Patterns {
        #[arg(long, default_value_t = 3)]
        min_occurrences: usize,
    },
    Pattern {
        pattern_id: String,
    },
    Suggestions {
        #[arg(long, default_value_t = 3)]
        min_occurrences: usize,
        #[arg(long)]
        include_dismissed: bool,
    },
    Suggestion {
        suggestion_id: String,
    },
    Dismiss {
        suggestion_id: String,
        #[arg(long)]
        permanent: bool,
    },
    Restore {
        suggestion_id: String,
    },
    Proposals {
        #[arg(long, default_value_t = 3)]
        min_occurrences: usize,
        #[arg(long)]
        include_dismissed: bool,
    },
    Proposal {
        proposal_id: String,
    },
    PlanProposal {
        proposal_id: String,
        #[command(flatten)]
        inputs: JsonArgs,
    },
    AcceptProposal {
        proposal_id: String,
    },
    DismissProposal {
        proposal_id: String,
        #[arg(long)]
        permanent: bool,
    },
    CompileSuggestion {
        suggestion_id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "")]
        description: String,
        /// Parameter hint NAME=STEP:/json/pointer. Repeat as needed.
        #[arg(long = "parameter")]
        parameters: Vec<String>,
    },
    Compile {
        name: String,
        #[arg(long = "trace", required = true)]
        trace_ids: Vec<String>,
        #[arg(long, default_value = "")]
        description: String,
        /// Parameter hint NAME=STEP:/json/pointer. Repeat as needed.
        #[arg(long = "parameter")]
        parameters: Vec<String>,
    },
    Candidates,
    Candidate {
        candidate_id: String,
    },
    DeleteCandidate {
        candidate_id: String,
    },
    Verify {
        candidate_id: String,
    },
    Replay {
        candidate_id: String,
        #[command(flatten)]
        inputs: JsonArgs,
    },
    Promote {
        candidate_id: String,
        slug: String,
    },
    List,
    Demote {
        slug: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum WorkflowRecord {
    Start {
        name: String,
        #[arg(long, default_value = "")]
        intent: String,
        #[arg(long)]
        capture_values: bool,
    },
    Stop {
        #[arg(long)]
        failed: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum Plugin {
    List,
    Describe {
        name: String,
    },
    Doctor {
        name: String,
    },
    Install {
        manifest: PathBuf,
    },
    Remove {
        name: String,
    },
    Scaffold {
        output: PathBuf,
        #[arg(long)]
        sdk_path: PathBuf,
    },
}
#[derive(Subcommand, Debug)]
pub enum DriverCommand {
    Validate {
        manifest: PathBuf,
    },
    Inspect {
        manifest: PathBuf,
    },
    /// Launch the pinned driver inside the production sandbox and verify protocol/health/shutdown.
    Conformance {
        manifest: PathBuf,
    },
    Scaffold {
        name: String,
        output: PathBuf,
        #[arg(long)]
        sdk_path: PathBuf,
    },
    /// Build or inspect the non-executing Semwright driver package format.
    Package {
        #[command(subcommand)]
        command: DriverPackageCommand,
    },
    /// Validate or search a static/local driver index.
    Index {
        #[command(subcommand)]
        command: DriverIndexCommand,
    },
    /// Install the selected compatible package without executing it or changing policy grants.
    Install {
        index: PathBuf,
        id: String,
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        application_version: Option<String>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        config_dir: Option<PathBuf>,
    },
    /// Resolve and install a newer compatible version; old version directories remain for rollback.
    Update {
        index: PathBuf,
        id: String,
        #[arg(long)]
        application_version: Option<String>,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        config_dir: Option<PathBuf>,
    },
    /// Remove one receipt-bound installed version. Policy is never edited automatically.
    Remove {
        id: String,
        version: String,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        config_dir: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum DriverPackageCommand {
    Create {
        manifest: PathBuf,
        output: PathBuf,
        /// SemVer requirement for compatible Semwright versions. Defaults to this build exactly.
        #[arg(long)]
        semwright: Option<String>,
        /// Explicit companion file mapping DEST=SOURCE. Repeat for each packaged file.
        #[arg(long = "companion", value_name = "DEST=SOURCE")]
        companion: Vec<String>,
        /// File containing one explicit DEST=SOURCE companion mapping per line.
        #[arg(long = "companion-list", value_name = "FILE")]
        companion_list: Vec<PathBuf>,
    },
    Inspect {
        package: PathBuf,
    },
}

#[derive(Subcommand, Debug)]
pub enum DriverIndexCommand {
    Validate {
        index: PathBuf,
    },
    Search {
        index: PathBuf,
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        application_version: Option<String>,
    },
}
#[derive(Subcommand, Debug)]
pub enum Audit {
    Tail {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Only operations that may have changed something or that a person was asked about.
        #[arg(long)]
        changes: bool,
    },
}

fn bounded(mut reader: impl Read, max: usize) -> Result<String> {
    let mut text = String::new();
    reader
        .by_ref()
        .take((max + 1) as u64)
        .read_to_string(&mut text)?;
    if text.len() > max {
        return Err(Error::invalid("Input exceeds its size budget"));
    }
    Ok(text)
}
pub fn read_file(path: &Path, max: usize) -> Result<String> {
    if path == Path::new("-") {
        return bounded(std::io::stdin().lock(), max);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(Error::invalid("Input must be a regular file or stdin"));
        }
        return bounded(file, max);
    }
    #[cfg(target_os = "windows")]
    {
        let metadata = std::fs::symlink_metadata(path)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(Error::invalid(
                "Input must be a regular non-link file or stdin",
            ));
        }
        return bounded(std::fs::OpenOptions::new().read(true).open(path)?, max);
    }
    #[allow(unreachable_code)]
    Err(Error::new(
        ErrorCode::Unsupported,
        "File input is unavailable on this platform",
    ))
}
impl JsonArgs {
    pub fn value(&self) -> Result<Value> {
        let text = match (&self.args_json, &self.args_file) {
            (Some(s), _) => s.clone(),
            (_, Some(p)) => read_file(p, 262144)?,
            _ => "{}".into(),
        };
        if text.len() > 262144 {
            return Err(Error::invalid("JSON input too large"));
        }
        let v: Value = serde_json::from_str(&text)?;
        if !v.is_object() {
            return Err(Error::invalid("Arguments must be a JSON object"));
        }
        Ok(v)
    }
}
impl Text {
    fn value(&self) -> Result<String> {
        if self.text_stdin {
            bounded(std::io::stdin().lock(), 65536)
        } else {
            let s = self
                .text
                .clone()
                .ok_or_else(|| Error::invalid("A text source is required"))?;
            if s.len() > 65536 {
                return Err(Error::invalid("Text exceeds budget"));
            }
            Ok(s)
        }
    }
}
fn read_manifest(path: &Path) -> Result<Value> {
    let text = read_file(path, 262144)?;
    let manifest: semwright_plugin_sdk::Manifest = if text.trim_start().starts_with('{') {
        serde_json::from_str(&text)?
    } else {
        toml::from_str(&text).map_err(|_| Error::invalid("Invalid plugin manifest TOML"))?
    };
    manifest.validate()?;
    serde_json::to_value(manifest).map_err(Into::into)
}
fn put(v: &mut Value, k: &str, s: &Option<String>) {
    if let Some(s) = s {
        v[k] = json!(s);
    }
}
fn workflow_parameter(value: &str) -> Result<Value> {
    let (name, location) = value
        .split_once('=')
        .ok_or_else(|| Error::invalid("Workflow parameter must be NAME=STEP:/json/pointer"))?;
    let (step, pointer) = location
        .split_once(':')
        .ok_or_else(|| Error::invalid("Workflow parameter must include STEP:/json/pointer"))?;
    let step: usize = step
        .parse()
        .map_err(|_| Error::invalid("Workflow parameter step must be an integer"))?;
    if name.is_empty() || step > 63 || (!pointer.is_empty() && !pointer.starts_with('/')) {
        return Err(Error::invalid("Workflow parameter hint is invalid"));
    }
    Ok(json!({"name":name,"step":step,"pointer":pointer,"secret":false}))
}
fn route_json(text: &str) -> Result<Value> {
    if text.len() > 262144 {
        return Err(Error::invalid("JSON input too large"));
    }
    Ok(serde_json::from_str(text)?)
}
fn route_candidates(commands: &[String], candidates_json: &Option<String>) -> Result<Value> {
    let candidates = match candidates_json {
        Some(text) => {
            let value = route_json(text)?;
            if !value.is_array() {
                return Err(Error::invalid("Route candidates must be a JSON array"));
            }
            value
        }
        None => json!(
            commands
                .iter()
                .map(|command| json!({"command":command}))
                .collect::<Vec<_>>()
        ),
    };
    Ok(json!({"candidates":candidates}))
}
fn route_plan_args(
    commands: &[String],
    candidates_json: &Option<String>,
    intent: &Option<String>,
    target_json: &Option<String>,
    value_json: &Option<String>,
) -> Result<Value> {
    let mut args = if commands.is_empty() && candidates_json.is_none() {
        json!({})
    } else {
        route_candidates(commands, candidates_json)?
    };
    if let Some(intent) = intent {
        args["intent"] = json!(intent);
        if let Some(text) = target_json {
            let target = route_json(text)?;
            if !target.is_object() {
                return Err(Error::invalid("Route target must be a JSON object"));
            }
            args["target"] = target;
        }
        if let Some(text) = value_json {
            args["value"] = route_json(text)?;
        }
    }
    Ok(args)
}
pub fn request(cli: &Cli) -> Result<Option<ExecuteRequest>> {
    let (cmd, args) = match &cli.command {
        Command::Doctor => ("doctor".into(), json!({})),
        Command::Capabilities { command } => match command {
            Capability::List => ("capabilities.list".into(), json!({})),
            Capability::Search {
                query,
                provider,
                app,
                category,
                risk,
                available,
                tag,
                object_type,
                limit,
                offset,
                revision,
            } => (
                "capabilities.search".into(),
                json!({"query":query,"provider":provider,"app":app,"category":category,"risk":risk,"available":available,"tags":tag,"object_types":object_type,"limit":limit,"offset":offset,"revision":revision}),
            ),
            Capability::Describe { name } => ("capabilities.describe".into(), json!({"name":name})),
            Capability::Execute { command, args } => (command.clone(), args.value()?),
        },
        Command::Commands {
            command: Discovery::Search { query, limit },
        } => (
            "commands.search".into(),
            json!({"query":query,"limit":limit}),
        ),
        Command::Commands {
            command: Discovery::Describe { name },
        } => ("commands.describe".into(), json!({"name":name})),
        Command::Route {
            command:
                Route::Plan {
                    commands,
                    candidates_json,
                    intent,
                    target_json,
                    value_json,
                },
        } => (
            "route.plan".into(),
            route_plan_args(commands, candidates_json, intent, target_json, value_json)?,
        ),
        Command::Permissions { command } => match command {
            Permissions::Check {
                commands,
                steps_json,
                intent,
                target_json,
                value_json,
            } => (
                "permissions.check".into(),
                permissions_check_args(commands, steps_json, intent, target_json, value_json)?,
            ),
            Permissions::Explain { command, args } => (
                "permissions.explain".into(),
                json!({"command":command,"args":args.value()?}),
            ),
            Permissions::List => ("permissions.list".into(), json!({})),
            Permissions::Use {
                project,
                name,
                root,
                read_only,
            } => {
                let mut args = json!({"project":project});
                put(&mut args, "name", name);
                if let Some(root) = root {
                    let root = std::path::absolute(root)
                        .map_err(|_| Error::invalid("The project folder cannot be resolved"))?;
                    args["root"] = json!(root.to_string_lossy());
                }
                if *read_only {
                    args["task_limit"] = json!({"read_only":true});
                }
                ("permissions.project.use".into(), args)
            }
            Permissions::Revoke { rules, suspend } => (
                "permissions.revoke".into(),
                json!({"rules":rules,"action":if *suspend {"suspend"} else {"revoke"}}),
            ),
        },
        Command::Execute { command, args } => (command.clone(), args.value()?),
        Command::App { command } => match command {
            App::List => ("app.list".into(), json!({})),
            App::Launch {
                application,
                foreground,
            } => {
                let mut args = json!({"application":application});
                if *foreground {
                    args["foreground"] = json!(true);
                }
                ("app.launch".into(), args)
            }
            App::Close { reference } => ("app.close".into(), json!({"ref":reference})),
        },
        Command::Window { command } => match command {
            Window::List => ("window.list".into(), json!({})),
            Window::Focus { reference } => ("window.focus".into(), json!({"ref":reference})),
            Window::Close { reference } => ("window.close".into(), json!({"ref":reference})),
            Window::Move { reference, x, y } => {
                ("window.move".into(), json!({"ref":reference,"x":x,"y":y}))
            }
            Window::Resize {
                reference,
                width,
                height,
            } => (
                "window.resize".into(),
                json!({"ref":reference,"width":width,"height":height}),
            ),
        },
        Command::Ui { command } => match command {
            Ui::Snapshot {
                app,
                max_nodes,
                max_depth,
                actionable,
            } => {
                let mut a =
                    json!({"max_nodes":max_nodes,"max_depth":max_depth,"actionable":actionable});
                put(&mut a, "app", app);
                ("ui.snapshot".into(), a)
            }
            Ui::HitTest { x, y } => ("ui.hit_test".into(), json!({"x":x,"y":y})),
            Ui::Find {
                app,
                role,
                name,
                name_regex,
                help_text,
                help_regex,
                framework,
                attribute,
                relation,
                relation_target,
                facet,
                ancestor,
                action,
                state,
                query,
                max_nodes,
                max_depth,
            } => {
                let mut s = json!({"states":state});
                for (k, v) in [
                    ("app", app),
                    ("role", role),
                    ("framework", framework),
                    ("facet", facet),
                    ("ancestor", ancestor),
                    ("action", action),
                    ("query", query),
                ] {
                    put(&mut s, k, v);
                }
                if let Some(name) = name {
                    s["name"] = json!({"op":"exact","value":name});
                }
                if let Some(name) = name_regex {
                    s["name"] = json!({"op":"regex","value":name});
                }
                if let Some(help) = help_text {
                    s["help"] = json!({"op":"exact","value":help});
                }
                if let Some(help) = help_regex {
                    s["help"] = json!({"op":"regex","value":help});
                }
                if !attribute.is_empty() {
                    let mut attributes = serde_json::Map::new();
                    for item in attribute {
                        let (key, value) = item
                            .split_once('=')
                            .ok_or_else(|| Error::invalid("--attribute must use KEY=VALUE"))?;
                        if key.is_empty() || key.len() > 128 || value.len() > 1024 {
                            return Err(Error::invalid(
                                "--attribute exceeds semantic selector bounds",
                            ));
                        }
                        attributes.insert(key.to_owned(), json!(value));
                    }
                    s["attributes"] = Value::Object(attributes);
                }
                if let Some(kind) = relation {
                    let mut r = json!({"kind":kind});
                    put(&mut r, "target", relation_target);
                    s["relation"] = r;
                }
                let mut find_args = json!({"selector":s,"max_nodes":max_nodes});
                if let Some(max_depth) = max_depth {
                    find_args["max_depth"] = json!(max_depth);
                }
                ("ui.find".into(), find_args)
            }
            Ui::Invoke { reference, action } => {
                let mut a = json!({"ref":reference});
                put(&mut a, "action", action);
                ("ui.invoke".into(), a)
            }
            Ui::SetText { reference, text } => (
                "ui.set_text".into(),
                json!({"ref":reference,"text":text.value()?}),
            ),
            Ui::ReadText {
                reference,
                max_chars,
            } => (
                "ui.read_text".into(),
                json!({"ref":reference,"max_chars":max_chars}),
            ),
            Ui::SetValue { reference, value } => (
                "ui.set_value".into(),
                json!({"ref":reference,"value":value}),
            ),
            Ui::GetValue { reference } => ("ui.get_value".into(), json!({"ref":reference})),
            Ui::Toggle { reference } => ("ui.toggle".into(), json!({"ref":reference})),
            Ui::Expand { reference } => ("ui.expand".into(), json!({"ref":reference})),
            Ui::Select { reference, index } => {
                ("ui.select".into(), json!({"ref":reference,"index":index}))
            }
        },
        Command::Input { command } => match command {
            Input::Key { reference, keysym } => {
                ("input.key".into(), json!({"ref":reference,"keysym":keysym}))
            }
            Input::Type { reference, text } => (
                "input.type".into(),
                json!({"ref":reference,"text":text.value()?}),
            ),
        },
        Command::Pointer { command } => match command {
            Pointer::Move { reference, dx, dy } => (
                "pointer.move".into(),
                json!({"ref":reference,"dx":dx,"dy":dy}),
            ),
            Pointer::Scroll { reference, dx, dy } => (
                "pointer.scroll".into(),
                json!({"ref":reference,"dx":dx,"dy":dy}),
            ),
            Pointer::Click { reference, button } => (
                "pointer.click".into(),
                json!({"ref":reference,"button":button}),
            ),
        },
        Command::Portal { command } => match command {
            Portal::Start {
                keyboard,
                pointer,
                persist_mode,
                clipboard,
            } => {
                let mut args = json!({"persist_mode":persist_mode,"clipboard":clipboard});
                if let Some(keyboard) = keyboard {
                    args["keyboard"] = json!(keyboard);
                }
                if let Some(pointer) = pointer {
                    args["pointer"] = json!(pointer);
                }
                ("portal.start".into(), args)
            }
            Portal::Stop => ("portal.stop".into(), json!({})),
            Portal::Status => ("portal.status".into(), json!({})),
            Portal::RestoreClear => ("portal.restore.clear".into(), json!({})),
        },
        Command::Screen { command } => match command {
            Screen::Capture => ("screen.capture".into(), json!({})),
            Screen::ReadElements {
                query,
                exact,
                reference,
                capture,
                languages,
                min_confidence,
                max_elements,
            } => {
                let mut args =
                    json!({"min_confidence": min_confidence, "max_elements": max_elements});
                if let Some(query) = query {
                    args["query"] = json!(query);
                    args["match"] = json!(if *exact { "exact" } else { "contains" });
                }
                if let Some(reference) = reference {
                    args["ref"] = json!(reference);
                }
                if let Some(capture) = capture {
                    args["capture"] = json!(capture);
                }
                if !languages.is_empty() {
                    args["languages"] = json!(languages);
                }
                ("screen.read_elements".into(), args)
            }
            Screen::StreamInfo => ("screen.stream_info".into(), json!({})),
            Screen::StreamStart {
                source,
                multiple,
                cursor,
            } => (
                "screen.stream.start".into(),
                json!({"source":source,"multiple":multiple,"cursor":cursor}),
            ),
            Screen::StreamCapture { stream, timeout_ms } => (
                "screen.stream.capture".into(),
                json!({"stream":stream,"timeout_ms":timeout_ms}),
            ),
            Screen::StreamStop => ("screen.stream.stop".into(), json!({})),
        },
        Command::Clipboard { command } => match command {
            Clipboard::Read => ("clipboard.read".into(), json!({})),
            Clipboard::Write { text } => ("clipboard.write".into(), json!({"text":text.value()?})),
        },
        Command::Recipe { command } => match command {
            Recipe::List => ("recipe.list".into(), json!({})),
            Recipe::Validate { file } => (
                "recipe.validate".into(),
                json!({"recipe":serde_json::to_value(semwright_recipes::parse(&read_file(file,262144)?)?)?}),
            ),
            Recipe::Run { file, inputs } | Recipe::Test { file, inputs } => (
                "recipe.run".into(),
                json!({"recipe":serde_json::to_value(semwright_recipes::parse(&read_file(file,262144)?)?)?,"inputs":inputs.value()?}),
            ),
            Recipe::Scaffold { .. } => return Ok(None),
        },
        Command::Skill { .. } => return Ok(None),
        Command::Workflow { command } => match command {
            Workflow::Record {
                command:
                    WorkflowRecord::Start {
                        name,
                        intent,
                        capture_values,
                    },
            } => (
                "workflow.record.start".into(),
                json!({"name":name,"intent":intent,"capture_values":capture_values}),
            ),
            Workflow::Record {
                command: WorkflowRecord::Stop { failed },
            } => ("workflow.record.stop".into(), json!({"successful":!failed})),
            Workflow::Traces => ("workflow.traces.list".into(), json!({})),
            Workflow::Show { trace_id } => {
                ("workflow.trace.get".into(), json!({"trace_id":trace_id}))
            }
            Workflow::DeleteTrace { trace_id } => {
                ("workflow.trace.delete".into(), json!({"trace_id":trace_id}))
            }
            Workflow::Patterns { min_occurrences } => (
                "workflow.patterns.list".into(),
                json!({"min_occurrences":min_occurrences}),
            ),
            Workflow::Pattern { pattern_id } => (
                "workflow.pattern.get".into(),
                json!({"pattern_id":pattern_id}),
            ),
            Workflow::Suggestions {
                min_occurrences,
                include_dismissed,
            } => (
                "workflow.suggestions.list".into(),
                json!({
                    "min_occurrences":min_occurrences,
                    "include_dismissed":include_dismissed
                }),
            ),
            Workflow::Suggestion { suggestion_id } => (
                "workflow.suggestion.get".into(),
                json!({"suggestion_id":suggestion_id}),
            ),
            Workflow::Dismiss {
                suggestion_id,
                permanent,
            } => (
                "workflow.suggestion.dismiss".into(),
                json!({"suggestion_id":suggestion_id,"permanent":permanent}),
            ),
            Workflow::Restore { suggestion_id } => (
                "workflow.suggestion.restore".into(),
                json!({"suggestion_id":suggestion_id}),
            ),
            Workflow::Proposals {
                min_occurrences,
                include_dismissed,
            } => (
                "workflow.proposals.list".into(),
                json!({
                    "min_occurrences":min_occurrences,
                    "include_dismissed":include_dismissed
                }),
            ),
            Workflow::Proposal { proposal_id } => (
                "workflow.proposal.get".into(),
                json!({"proposal_id":proposal_id}),
            ),
            Workflow::PlanProposal {
                proposal_id,
                inputs,
            } => (
                "workflow.proposal.plan".into(),
                json!({"proposal_id":proposal_id,"inputs":inputs.value()?}),
            ),
            Workflow::AcceptProposal { proposal_id } => (
                "workflow.proposal.accept".into(),
                json!({"proposal_id":proposal_id}),
            ),
            Workflow::DismissProposal {
                proposal_id,
                permanent,
            } => (
                "workflow.proposal.dismiss".into(),
                json!({"proposal_id":proposal_id,"permanent":permanent}),
            ),
            Workflow::CompileSuggestion {
                suggestion_id,
                name,
                description,
                parameters,
            } => (
                "workflow.suggestion.compile".into(),
                json!({
                    "suggestion_id":suggestion_id,
                    "name":name,
                    "description":description,
                    "parameters":parameters.iter()
                        .map(|value| workflow_parameter(value))
                        .collect::<Result<Vec<_>>>()?
                }),
            ),
            Workflow::Compile {
                name,
                trace_ids,
                description,
                parameters,
            } => (
                "workflow.compile".into(),
                json!({
                    "name":name,
                    "trace_ids":trace_ids,
                    "description":description,
                    "parameters":parameters.iter()
                        .map(|value| workflow_parameter(value))
                        .collect::<Result<Vec<_>>>()?
                }),
            ),
            Workflow::Candidates => ("workflow.candidates.list".into(), json!({})),
            Workflow::Candidate { candidate_id } => (
                "workflow.candidate.get".into(),
                json!({"candidate_id":candidate_id}),
            ),
            Workflow::DeleteCandidate { candidate_id } => (
                "workflow.candidate.delete".into(),
                json!({"candidate_id":candidate_id}),
            ),
            Workflow::Verify { candidate_id } => (
                "workflow.verify".into(),
                json!({"candidate_id":candidate_id}),
            ),
            Workflow::Replay {
                candidate_id,
                inputs,
            } => (
                "workflow.replay".into(),
                json!({"candidate_id":candidate_id,"inputs":inputs.value()?}),
            ),
            Workflow::Promote { candidate_id, slug } => (
                "workflow.promote".into(),
                json!({"candidate_id":candidate_id,"slug":slug}),
            ),
            Workflow::List => ("workflow.promotions.list".into(), json!({})),
            Workflow::Demote { slug } => ("workflow.demote".into(), json!({"slug":slug})),
        },
        Command::Plugin { command } => match command {
            Plugin::List => ("plugin.list".into(), json!({})),
            Plugin::Describe { name } => ("plugin.describe".into(), json!({"name":name})),
            Plugin::Doctor { name } => ("plugin.doctor".into(), json!({"name":name})),
            Plugin::Install { manifest } => (
                "plugin.install".into(),
                json!({"manifest":read_manifest(manifest)?}),
            ),
            Plugin::Remove { name } => ("plugin.remove".into(), json!({"name":name})),
            Plugin::Scaffold { .. } => return Ok(None),
        },
        Command::Audit {
            command: Audit::Tail { limit, changes },
        } => (
            "audit.tail".into(),
            if *changes {
                json!({"limit":limit,"changes":true})
            } else {
                json!({"limit":limit})
            },
        ),
        Command::Setup { .. }
        | Command::Connect { .. }
        | Command::Blender { .. }
        | Command::Godot { .. }
        | Command::Watch { .. }
        | Command::Driver { .. }
        | Command::Mcp { .. }
        | Command::Config { .. }
        | Command::Completions { .. }
        | Command::Man => return Ok(None),
    };
    Ok(Some(ExecuteRequest {
        command: cmd,
        args,
        dry_run: cli.dry_run,
        backend: cli.backend.clone(),
    }))
}
fn terminal_format_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Render untrusted human-facing fields without terminal controls or forged lines.
/// This is a presentation boundary, not a change to the underlying error or JSON value.
pub fn escape_terminal_text(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() || terminal_format_control(c) {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

pub fn print_result(value: &Value, machine: bool) -> Result<()> {
    use std::io::Write;
    let text = if machine {
        serde_json::to_string(value)?
    } else {
        serde_json::to_string_pretty(value)?
    };
    // JSON escapes C0 controls. Escape C1 and format controls without changing JSON values.
    let mut out = std::io::stdout().lock();
    for c in text.chars() {
        if matches!(c, '\u{007f}'..='\u{009f}') || terminal_format_control(c) {
            write!(out, "\\u{:04x}", c as u32)?;
        } else {
            write!(out, "{c}")?;
        }
    }
    writeln!(out)?;
    Ok(())
}
pub fn create(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(path)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    #[test]
    fn human_fields_escape_terminal_controls_and_preserve_unicode() {
        let raw = "\u{1b}]8;;https://example.invalid\u{7}label\r\nPASS\t\u{9b}2J\u{202e}abc\u{2066}def\u{061c}ghi\u{200f}j\u{2028}k";
        let escaped = escape_terminal_text(raw);
        assert!(!escaped.chars().any(char::is_control));
        assert!(!escaped.chars().any(terminal_format_control));
        assert!(escaped.contains("\\r\\nPASS\\t"));
        assert!(escaped.contains("\\u{1b}"));
        assert_eq!(escape_terminal_text("Málaga ✓ 漢字"), "Málaga ✓ 漢字");
    }

    #[test]
    fn clap_definitions_are_consistent() {
        Cli::command().debug_assert();
    }
    #[test]
    fn invoke_uses_registry_command() {
        let c = Cli::try_parse_from([
            "semwright",
            "--json",
            "ui",
            "invoke",
            "ui:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "--action",
            "click",
        ])
        .unwrap();
        let r = request(&c).unwrap().unwrap();
        assert_eq!(r.command, "ui.invoke");
        semwright_registry::Registry::builtin()
            .unwrap()
            .validate_input(&r.command, &r.args)
            .unwrap();
    }
    #[test]
    fn audit_tail_asks_for_changes_only_when_told_to() {
        for (flags, args) in [
            (&[][..], json!({"limit": 20})),
            (&["--changes"][..], json!({"limit": 20, "changes": true})),
        ] {
            let c =
                Cli::try_parse_from(["semwright", "audit", "tail"].iter().chain(flags)).unwrap();
            let r = request(&c).unwrap().unwrap();
            assert_eq!((r.command.as_str(), &r.args), ("audit.tail", &args));
            semwright_registry::Registry::builtin()
                .unwrap()
                .validate_input(&r.command, &r.args)
                .unwrap();
        }
    }
    #[test]
    fn read_elements_takes_a_window_reference() {
        let c = Cli::try_parse_from([
            "semwright",
            "--json",
            "screen",
            "read-elements",
            "--ref",
            "win:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "--query",
            "Save",
            "--exact",
        ])
        .unwrap();
        let r = request(&c).unwrap().unwrap();
        assert_eq!(r.command, "screen.read_elements");
        assert_eq!(r.args["ref"], "win:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(r.args["match"], "exact");
        semwright_registry::Registry::builtin()
            .unwrap()
            .validate_input(&r.command, &r.args)
            .unwrap();
        assert!(
            Cli::try_parse_from([
                "semwright",
                "screen",
                "read-elements",
                "--ref",
                "win:a",
                "--capture",
                "cap:b",
            ])
            .is_err()
        );
    }
    #[test]
    fn mcp_upstream_management_is_local_not_a_broker_request() {
        let c = Cli::try_parse_from([
            "semwright",
            "--json",
            "mcp",
            "upstream",
            "inspect",
            "playwright",
        ])
        .unwrap();
        assert!(request(&c).unwrap().is_none());
        assert!(matches!(
            c.command,
            Command::Mcp {
                command: Mcp::Upstream {
                    command: McpUpstream::Inspect { .. }
                }
            }
        ));
    }
    #[test]
    fn driver_management_is_local_not_a_broker_request() {
        let c = Cli::try_parse_from([
            "semwright",
            "--json",
            "driver",
            "validate",
            "/tmp/fixture-driver.json",
        ])
        .unwrap();
        assert!(request(&c).unwrap().is_none());
        assert!(matches!(
            c.command,
            Command::Driver {
                command: DriverCommand::Validate { .. }
            }
        ));
    }
    #[test]
    fn driver_distribution_commands_are_local_owner_tools() {
        for args in [
            vec![
                "semwright",
                "--json",
                "driver",
                "package",
                "inspect",
                "/tmp/fixture.swdp",
            ],
            vec![
                "semwright",
                "--json",
                "driver",
                "index",
                "validate",
                "/tmp/index.json",
            ],
            vec![
                "semwright",
                "--json",
                "--dry-run",
                "driver",
                "install",
                "/tmp/index.json",
                "fixture",
                "--application-version",
                "1",
            ],
        ] {
            let parsed = Cli::try_parse_from(args).unwrap();
            assert!(request(&parsed).unwrap().is_none());
        }
    }

    #[test]
    fn portal_start_preserves_backend_defaults_and_supports_explicit_scope() {
        let default = Cli::try_parse_from(["semwright", "portal", "start"]).unwrap();
        let default_request = request(&default).unwrap().unwrap();
        assert_eq!(default_request.command, "portal.start");
        assert_eq!(default_request.args["persist_mode"], 0);
        assert_eq!(default_request.args["clipboard"], false);
        assert!(default_request.args.get("keyboard").is_none());
        assert!(default_request.args.get("pointer").is_none());

        let scoped = Cli::try_parse_from([
            "semwright",
            "portal",
            "start",
            "--keyboard=false",
            "--pointer",
            "--persist-mode",
            "2",
            "--clipboard",
        ])
        .unwrap();
        let scoped_request = request(&scoped).unwrap().unwrap();
        assert_eq!(scoped_request.args["keyboard"], false);
        assert_eq!(scoped_request.args["pointer"], true);
        assert_eq!(scoped_request.args["persist_mode"], 2);
        assert_eq!(scoped_request.args["clipboard"], true);
        semwright_registry::Registry::builtin()
            .unwrap()
            .validate_input(&scoped_request.command, &scoped_request.args)
            .unwrap();

        let clear = Cli::try_parse_from(["semwright", "portal", "restore-clear"]).unwrap();
        assert_eq!(
            request(&clear).unwrap().unwrap().command,
            "portal.restore.clear"
        );
    }
    #[test]
    fn no_permission_upgrade_flags() {
        assert!(Cli::try_parse_from(["semwright", "--approve", "doctor"]).is_err());
    }
    #[test]
    fn ui_find_help_text_does_not_shadow_clap_help() {
        let parsed =
            Cli::try_parse_from(["semwright", "ui", "find", "--help-text", "tooltip"]).unwrap();
        let request = request(&parsed).unwrap().unwrap();
        assert_eq!(request.args["selector"]["help"]["op"], "exact");
        assert_eq!(request.args["selector"]["help"]["value"], "tooltip");

        let help = Cli::try_parse_from(["semwright", "ui", "find", "--help"]).unwrap_err();
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
    }
    #[test]
    fn setup_is_local_and_requires_no_broker() {
        let parsed = Cli::try_parse_from(["semwright", "setup"]).unwrap();
        assert!(request(&parsed).unwrap().is_none());
        assert!(matches!(parsed.command, Command::Setup { .. }));

        let dry = Cli::try_parse_from(["semwright", "--dry-run", "--json", "setup"]).unwrap();
        assert!(dry.dry_run);
        assert!(dry.json);
        assert!(request(&dry).unwrap().is_none());
    }

    #[test]
    fn known_examples_match_schemas() {
        for args in [
            vec!["semwright", "doctor"],
            vec!["semwright", "window", "list"],
            vec![
                "semwright",
                "ui",
                "find",
                "--role",
                "button",
                "--name",
                "Save",
            ],
            vec!["semwright", "ui", "snapshot", "--actionable"],
            vec![
                "semwright",
                "route",
                "plan",
                "blender.object.transform",
                "ui.invoke",
            ],
            vec![
                "semwright",
                "route",
                "plan",
                "--candidates-json",
                r#"[{"command":"blender.object.list","args":{}}]"#,
            ],
        ] {
            let c = Cli::try_parse_from(args).unwrap();
            let r = request(&c).unwrap().unwrap();
            semwright_registry::Registry::builtin()
                .unwrap()
                .validate_input(&r.command, &r.args)
                .unwrap();
        }
    }

    #[test]
    fn skill_commands_are_tooling_not_direct_broker_capabilities() {
        for args in [
            vec!["semwright", "skill", "validate", "/tmp/skill"],
            vec!["semwright", "skill", "inspect", "/tmp/skill"],
            vec!["semwright", "skill", "doctor", "/tmp/skill"],
            vec!["semwright", "skill", "scaffold", "fixture", "/tmp/fixture"],
            vec![
                "semwright",
                "skill",
                "export",
                "capabilities.describe",
                "--output",
                "/tmp/exported",
            ],
            vec!["semwright", "skill", "test", "/tmp/skill"],
            vec!["semwright", "skill", "lock", "/tmp/skill"],
            vec![
                "semwright",
                "skill",
                "bundle",
                "/tmp/skill",
                "/tmp/skill.zip",
            ],
        ] {
            let parsed = Cli::try_parse_from(args).unwrap();
            assert!(request(&parsed).unwrap().is_none());
            assert!(matches!(parsed.command, Command::Skill { .. }));
        }
    }

    #[test]
    fn permissions_commands_build_valid_broker_requests() {
        let registry = semwright_registry::Registry::builtin().unwrap();
        for (args, command) in [
            (
                vec![
                    "semwright",
                    "permissions",
                    "check",
                    "blender.light.add",
                    "ui.invoke",
                ],
                "permissions.check",
            ),
            (
                vec![
                    "semwright",
                    "permissions",
                    "check",
                    "--steps-json",
                    r#"[{"command":"blender.object.list","args":{},"optional":true}]"#,
                ],
                "permissions.check",
            ),
            (
                vec![
                    "semwright",
                    "permissions",
                    "check",
                    "--intent",
                    "text.set",
                    "--value-json",
                    r#""hello""#,
                ],
                "permissions.check",
            ),
            (
                vec![
                    "semwright",
                    "permissions",
                    "explain",
                    "window.focus",
                    "--args-json",
                    r#"{"ref":"win:00000000000000000000000000000000"}"#,
                ],
                "permissions.explain",
            ),
            (vec!["semwright", "permissions", "list"], "permissions.list"),
            (
                vec![
                    "semwright",
                    "permissions",
                    "use",
                    "robotgame",
                    "--read-only",
                ],
                "permissions.project.use",
            ),
            (
                vec![
                    "semwright",
                    "permissions",
                    "revoke",
                    "r1",
                    "r2",
                    "--suspend",
                ],
                "permissions.revoke",
            ),
        ] {
            let parsed = Cli::try_parse_from(&args).unwrap();
            let built = request(&parsed).unwrap().unwrap();
            assert_eq!(built.command, command, "{args:?}");
            registry
                .validate_input(&built.command, &built.args)
                .unwrap();
        }
        let check = request(
            &Cli::try_parse_from(["semwright", "permissions", "check", "a.b", "c.d"]).unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(check.args["steps"][1]["command"], "c.d");
        let intent = request(
            &Cli::try_parse_from(["semwright", "permissions", "check", "--intent", "app.open"])
                .unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(intent.args["plan"]["intent"], "app.open");
        let revoke =
            request(&Cli::try_parse_from(["semwright", "permissions", "revoke", "r1"]).unwrap())
                .unwrap()
                .unwrap();
        assert_eq!(revoke.args["action"], "revoke");
        assert!(Cli::try_parse_from(["semwright", "permissions", "revoke"]).is_err());
        let empty = Cli::try_parse_from(["semwright", "permissions", "check"]).unwrap();
        assert!(request_is_invalid(&empty));
    }

    #[test]
    fn no_permissions_subcommand_can_widen_a_policy() {
        // The owner widens a policy in a Semwright window only. Guard the CLI surface so an
        // allow, resume, remember or confirm subcommand cannot slip in unnoticed.
        use clap::CommandFactory;
        let cli = Cli::command();
        let permissions = cli
            .get_subcommands()
            .find(|command| command.get_name() == "permissions")
            .unwrap();
        let names: Vec<&str> = permissions
            .get_subcommands()
            .map(|command| command.get_name())
            .collect();
        assert_eq!(names, ["check", "explain", "list", "use", "revoke"]);
    }

    #[test]
    fn route_plan_requires_candidates_and_keeps_caller_order() {
        assert!(Cli::try_parse_from(["semwright", "route", "plan"]).is_err());
        let parsed = Cli::try_parse_from([
            "semwright",
            "route",
            "plan",
            "ui.invoke",
            "blender.object.transform",
        ])
        .unwrap();
        let request = request(&parsed).unwrap().unwrap();
        assert_eq!(request.command, "route.plan");
        assert_eq!(request.args["candidates"][0]["command"], "ui.invoke");
        assert_eq!(
            request.args["candidates"][1]["command"],
            "blender.object.transform"
        );
        let object = Cli::try_parse_from([
            "semwright",
            "route",
            "plan",
            "--candidates-json",
            r#"{"command":"ui.invoke"}"#,
        ])
        .unwrap();
        assert!(request_is_invalid(&object));
    }

    #[test]
    fn route_plan_accepts_an_intent_instead_of_candidates() {
        let parsed = Cli::try_parse_from([
            "semwright",
            "route",
            "plan",
            "--intent",
            "text.set",
            "--target-json",
            r#"{"app":"figma","node_id":"1:2"}"#,
            "--value-json",
            r#""Launch day""#,
        ])
        .unwrap();
        let request = request(&parsed).unwrap().unwrap();
        assert_eq!(request.command, "route.plan");
        assert_eq!(request.args["intent"], "text.set");
        assert_eq!(request.args["target"]["node_id"], "1:2");
        assert_eq!(request.args["value"], "Launch day");
        assert!(request.args.get("candidates").is_none());
        // A target without an intent is meaningless and rejected by the parser.
        assert!(
            Cli::try_parse_from(["semwright", "route", "plan", "--target-json", "{}"]).is_err()
        );
        let list = Cli::try_parse_from([
            "semwright",
            "route",
            "plan",
            "--intent",
            "text.set",
            "--target-json",
            "[]",
        ])
        .unwrap();
        assert!(request_is_invalid(&list));
    }
    fn request_is_invalid(cli: &Cli) -> bool {
        request(cli).is_err_and(|error| error.code == ErrorCode::InvalidArgument)
    }
}
