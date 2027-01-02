//! Owner-started unattended runs.
//!
//! A run changes what happens when an operation would put a question in front of a person:
//! instead of opening the approval window and waiting for someone who is not there, the broker
//! answers at once with a structured deferral and records a pending item for the owner. A run
//! never adds authority. Everything that ran without a question before the run still runs, and
//! everything that needed one still does not, until the owner approves it in Semwright.
//!
//! Only the owner starts a run: `run.start` is privilege-sensitive, so it always goes to the
//! broker's own approval surface and a client can at most decline it. The limits the owner
//! approved (absolute duration, operation budget, consecutive failures) are mandatory. When a run
//! ends on a limit it keeps holding: changes are refused until the owner closes it, so the
//! budget bounds the whole night and not only the part before it ran out.
use semwright_types::{Deferral, Error, ErrorCode, Result, Risk};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Longest run an owner can approve.
pub(crate) const MAX_RUN_SECONDS: u64 = 12 * 3600;
const MAX_RUN_OPERATIONS: u64 = 100_000;
const MAX_RUN_FAILURES: u64 = 100;
/// A run keeps at most this many pending items and failures; later ones are only counted.
const MAX_LISTED: usize = 500;
/// `report.md` shows at most this many characters of a request; `report.json` keeps all of it.
const MAX_SHOWN_REQUEST: usize = 300;
/// Shown to the owner with the `run.start` question, before the arguments. It names the one
/// thing a run extends.
pub(crate) const START_NOTICE: &str = "Start an unattended run for every session on this broker. \
Questions are set aside for you instead of waiting, and nothing runs that would not run without \
the run. While it lasts, session permissions you already gave do not expire when idle; their end \
time, operation budget and rate limit still apply.";
/// Report files are rewritten at most this often while a run collects deferrals, refusals and
/// failures. A change of state (start, end, stop, close) and `run.report` write at once.
const REPORT_INTERVAL: Duration = Duration::from_secs(2);
/// Commands that act on the interactive desktop. While the input desktop is locked they cannot
/// do what they say (input goes nowhere, captures are blank), so a run sets their changes aside.
const DESKTOP_PREFIXES: [&str; 6] = [
    "window.",
    "ui.",
    "screen.",
    "input.",
    "pointer.",
    "clipboard.",
];

pub(crate) fn needs_interactive_desktop(command: &str) -> bool {
    DESKTOP_PREFIXES
        .iter()
        .any(|prefix| command.starts_with(prefix))
}

/// Commands that manage the run itself. They are never counted, gated or deferred by it.
pub(crate) fn is_run_command(command: &str) -> bool {
    matches!(
        command,
        "run.start" | "run.status" | "run.report" | "run.stop" | "run.close"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct RunLimits {
    pub max_seconds: u64,
    pub max_operations: u64,
    pub max_consecutive_failures: u64,
}
impl RunLimits {
    /// Every limit is required: an unattended run without a deadline or a budget is refused.
    pub(crate) fn from_args(args: &Value) -> Result<Self> {
        let field = |name: &str, max: u64| -> Result<u64> {
            match args.get(name).and_then(Value::as_u64) {
                Some(value) if (1..=max).contains(&value) => Ok(value),
                _ => Err(Error::invalid(format!(
                    "Unattended runs require {name} between 1 and {max}"
                ))),
            }
        };
        let minutes = field("max_minutes", MAX_RUN_SECONDS / 60)?;
        Ok(Self {
            max_seconds: minutes * 60,
            max_operations: field("max_operations", MAX_RUN_OPERATIONS)?,
            max_consecutive_failures: field("max_consecutive_failures", MAX_RUN_FAILURES)?,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
struct PendingItem {
    id: String,
    at: String,
    session: String,
    request_id: String,
    command: String,
    risk: Risk,
    reason: &'static str,
    /// The broker's redacted summary of the request, as an approval window would show it.
    summary: String,
}

#[derive(Debug, Clone, Serialize)]
struct FailureItem {
    at: String,
    command: String,
    code: ErrorCode,
    outcome_known: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Active,
    Ended { reason: &'static str, at: u64 },
}

struct Run {
    id: String,
    started_unix: u64,
    deadline: Instant,
    deadline_unix: u64,
    limits: RunLimits,
    state: State,
    operations: u64,
    consecutive_failures: u64,
    done: u64,
    failed: u64,
    refused: u64,
    deferred: u64,
    pending: Vec<PendingItem>,
    failures: Vec<FailureItem>,
}

/// What the run says about one operation before it runs.
#[derive(Debug)]
pub(crate) enum Admission {
    /// No run, or the operation is not affected by it.
    Unaffected,
    /// Counted against the active run's budget.
    Counted,
    /// Must not run; the error says why.
    Refused(Error),
}

/// What the run says about one operation that would ask a person.
#[derive(Debug)]
pub(crate) enum Question {
    /// No active run: ask as usual.
    Ask,
    /// Set aside; return this error.
    Deferred(Error),
}

#[derive(Default)]
pub(crate) struct Unattended {
    run: Option<Run>,
    reports: Option<PathBuf>,
    /// The report on disk is behind the run.
    dirty: bool,
    written_at: Option<Instant>,
}

fn unix(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// RFC 3339 UTC timestamp from Unix seconds.
pub(crate) fn timestamp(seconds: u64) -> String {
    let (hour, minute, second) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    // Civil-from-days (H. Hinnant), restricted to non-negative day counts.
    let z = seconds / 86_400 + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_owned()
}

impl Run {
    fn end(&mut self, reason: &'static str, now: SystemTime) {
        if self.state == State::Active {
            self.state = State::Ended {
                reason,
                at: unix(now),
            };
        }
    }
    /// End the run on its deadline, whenever it is first observed past it.
    fn check_deadline(&mut self, now: Instant, wall: SystemTime) {
        if self.state == State::Active && now >= self.deadline {
            self.end("deadline", wall);
        }
    }
    fn ended_error(&self) -> Error {
        let reason = match self.state {
            State::Ended { reason, .. } => reason,
            State::Active => "active",
        };
        Error::new(
            ErrorCode::PolicyDenied,
            format!(
                "Unattended run {} ended ({reason}); changes wait until the owner closes it in Semwright",
                self.id
            ),
        )
    }
    fn report(&self) -> Value {
        let (state, end_reason, ended_at) = match self.state {
            State::Active => ("active", None, None),
            State::Ended { reason, at } => ("ended", Some(reason), Some(timestamp(at))),
        };
        json!({
            "run": self.id,
            "state": state,
            "started_at": timestamp(self.started_unix),
            "deadline_at": timestamp(self.deadline_unix),
            "ended_at": ended_at,
            "end_reason": end_reason,
            "limits": {
                "max_minutes": self.limits.max_seconds / 60,
                "max_operations": self.limits.max_operations,
                "max_consecutive_failures": self.limits.max_consecutive_failures,
            },
            "counts": {
                "operations": self.operations,
                "done": self.done,
                "failed": self.failed,
                "refused": self.refused,
                "deferred": self.deferred,
            },
            "pending": self.pending,
            "failures": self.failures,
            "listed_limit": MAX_LISTED,
            "outside_semwright": "Only operations that went through Semwright are in this report. Anything the agent did with other tools, such as its own shell or other MCP servers, is not governed or recorded here.",
            "approvals": "Approve pending items only in Semwright. Approving gives permission; the agent runs the item again when it resumes. This report is never read as an approval.",
        })
    }
}

/// What the broker wrote before the request in an approval summary, and the request: the command
/// and its arguments, which are the first JSON object outside a quoted name.
fn split_summary(command: &str, summary: &str) -> (String, String) {
    let (mut quoted, mut escape) = (false, false);
    for (at, character) in summary.char_indices() {
        match character {
            _ if escape => escape = false,
            '\\' if quoted => escape = true,
            '"' => quoted = !quoted,
            '{' if !quoted => {
                let before = summary[..at].trim_end();
                let question = before
                    .strip_suffix(&json!(command).to_string())
                    .unwrap_or(before);
                return (question.to_owned(), format!("{command} {}", &summary[at..]));
            }
            _ => {}
        }
    }
    (String::new(), summary.to_owned())
}

/// Punctuation outside ASCII and emoji, all visible: the ranges leave out spaces, joiners, soft
/// hyphens, line separators and text-direction controls.
fn visible_symbol(character: char) -> bool {
    matches!(
        character,
        '\u{a1}'..='\u{ac}'
            | '\u{ae}'..='\u{bf}'
            | '\u{d7}'
            | '\u{f7}'
            | '\u{2010}'..='\u{2027}'
            | '\u{1f300}'..='\u{1f6ff}'
            | '\u{1f900}'..='\u{1f9ff}'
    )
}

/// Characters that count as letters but show nothing.
fn blank_letter(character: char) -> bool {
    matches!(
        character,
        '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{3164}' | '\u{ffa0}'
    )
}

/// Text from a request or a document, safe inside a Markdown code span: on one line, and without
/// the characters that end the span or reorder what is shown.
fn plain(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '`' => "'".to_owned(),
            ' '..='~' => character.to_string(),
            other if other.is_alphanumeric() && !blank_letter(other) => other.to_string(),
            other if visible_symbol(other) => other.to_string(),
            other => other.escape_unicode().to_string(),
        })
        .collect()
}

/// A request as a Markdown code span, cut when it is long.
fn code(request: &str) -> String {
    let shown: String = request.chars().take(MAX_SHOWN_REQUEST).collect();
    if shown.len() < request.len() {
        format!("`{}...` (complete in `report.json`)", plain(&shown))
    } else {
        format!("`{}`", plain(&shown))
    }
}

/// The broker's question, with each quoted name as a code span so that no name is read as
/// Markdown.
fn prose(question: &str) -> String {
    let mut out = String::new();
    let (mut name, mut quoted, mut escape) = (String::new(), false, false);
    for character in question.chars() {
        match character {
            '"' if !escape => {
                if quoted {
                    out.push_str(&format!("`{}`", plain(&std::mem::take(&mut name))));
                }
                quoted = !quoted;
            }
            _ if quoted => name.push(character),
            _ => out.push_str(&plain(&character.to_string())),
        }
        escape = quoted && character == '\\' && !escape;
    }
    if quoted {
        out.push_str(&format!("`{}`", plain(&name)));
    }
    out
}

fn markdown(report: &Value) -> String {
    let text = |value: &Value| value.as_str().unwrap_or("").to_owned();
    let counts = &report["counts"];
    let mut out = format!(
        "# Unattended run {}\n\n- State: {}{}\n- Started: {}\n- Deadline: {}\n- Operations: {} (done {}, failed {}, refused {}, deferred {})\n\n",
        text(&report["run"]),
        text(&report["state"]),
        report["end_reason"]
            .as_str()
            .map(|reason| format!(" ({reason}, {})", text(&report["ended_at"])))
            .unwrap_or_default(),
        text(&report["started_at"]),
        text(&report["deadline_at"]),
        counts["operations"],
        counts["done"],
        counts["failed"],
        counts["refused"],
        counts["deferred"],
    );
    out.push_str("## Pending\n\n");
    let pending = report["pending"].as_array().cloned().unwrap_or_default();
    if pending.is_empty() {
        out.push_str("Nothing is waiting for you.\n\n");
    } else {
        for (number, item) in pending.iter().enumerate() {
            let (question, request) =
                split_summary(&text(&item["command"]), &text(&item["summary"]));
            let question = match question.trim() {
                "" if item["reason"] == "desktop_locked" => "The screen was locked.".to_owned(),
                "" => "This needs your approval.".to_owned(),
                question => prose(question),
            };
            // Five spaces keep the details inside the item for numbers of one to three digits.
            out.push_str(&format!(
                "{}. {question}\n     - Request: {}\n     - Set aside at {}, id `{}`\n",
                number + 1,
                code(&request),
                text(&item["at"]),
                text(&item["id"]),
            ));
        }
        out.push('\n');
    }
    out.push_str("## Failed\n\n");
    let failures = report["failures"].as_array().cloned().unwrap_or_default();
    if failures.is_empty() {
        out.push_str("No operation failed.\n\n");
    } else {
        out.push_str("| Time | Command | Error | Outcome known |\n|---|---|---|---|\n");
        for item in &failures {
            out.push_str(&format!(
                "| {} | `{}` | {} | {} |\n",
                text(&item["at"]),
                text(&item["command"]).replace('|', "\\|"),
                item["code"].as_str().unwrap_or(""),
                item["outcome_known"],
            ));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "## Outside Semwright\n\n{}\n\n{}\n",
        text(&report["outside_semwright"]),
        text(&report["approvals"])
    ));
    out
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, path)
}

impl Unattended {
    /// Keep each run's report under `directory` (a private broker state directory).
    pub(crate) fn configure_reports(&mut self, directory: PathBuf) {
        self.reports = Some(directory);
    }
    pub(crate) fn active(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.state == State::Active)
    }
    /// Whether `pending_id` was issued by the current run. A deferral from anywhere else
    /// (a provider's error, for one) is not the broker's and is dropped.
    pub(crate) fn owns(&self, deferral: &Deferral) -> bool {
        self.run.as_ref().is_some_and(|run| {
            run.id == deferral.run
                && run
                    .pending
                    .iter()
                    .any(|item| item.id == deferral.pending_id)
        })
    }
    /// Write the report soon: now if the last write is older than `REPORT_INTERVAL`, otherwise
    /// with the next write or the next operation the run gates.
    fn persist_batched(&mut self) {
        let recent = self
            .written_at
            .is_some_and(|at| at.elapsed() < REPORT_INTERVAL);
        if recent {
            self.dirty = true;
        } else {
            self.persist();
        }
    }
    /// Write a report that is behind the run, as when the broker shuts down.
    pub(crate) fn flush(&mut self) {
        if self.dirty {
            self.persist();
        }
    }
    fn persist(&mut self) {
        self.dirty = false;
        self.written_at = Some(Instant::now());
        let (Some(directory), Some(run)) = (&self.reports, &self.run) else {
            return;
        };
        let report = run.report();
        let directory = directory.join(&run.id);
        let written = std::fs::create_dir_all(&directory)
            .and_then(|()| {
                write_atomic(
                    &directory.join("report.json"),
                    serde_json::to_string_pretty(&report)
                        .unwrap_or_default()
                        .as_bytes(),
                )
            })
            .and_then(|()| {
                write_atomic(&directory.join("report.md"), markdown(&report).as_bytes())
            });
        if let Err(error) = written {
            tracing_free_warning(&error);
        }
    }
    /// Start a run the owner approved. A run that is still active must be stopped first; an
    /// ended one is closed by this start, its report kept.
    pub(crate) fn start(
        &mut self,
        limits: RunLimits,
        now: Instant,
        wall: SystemTime,
    ) -> Result<Value> {
        if self.active() {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "An unattended run is already active; stop it before starting another",
            ));
        }
        let started_unix = unix(wall);
        self.run = Some(Run {
            id: short_id(),
            started_unix,
            deadline: now + Duration::from_secs(limits.max_seconds),
            deadline_unix: started_unix + limits.max_seconds,
            limits,
            state: State::Active,
            operations: 0,
            consecutive_failures: 0,
            done: 0,
            failed: 0,
            refused: 0,
            deferred: 0,
            pending: Vec::new(),
            failures: Vec::new(),
        });
        self.persist();
        Ok(self.status(now, wall))
    }
    pub(crate) fn status(&mut self, now: Instant, wall: SystemTime) -> Value {
        if self.dirty {
            self.persist_batched();
        }
        match &mut self.run {
            None => json!({"state":"none"}),
            Some(run) => {
                run.check_deadline(now, wall);
                let mut report = run.report();
                if let Some(report) = report.as_object_mut() {
                    report.remove("pending");
                    report.remove("failures");
                    report.insert("pending_count".into(), json!(run.pending.len()));
                    report.insert(
                        "remaining_seconds".into(),
                        json!(run.deadline.saturating_duration_since(now).as_secs()),
                    );
                }
                report
            }
        }
    }
    pub(crate) fn report(&mut self, now: Instant, wall: SystemTime) -> Value {
        match &mut self.run {
            None => json!({"state":"none"}),
            Some(run) => {
                run.check_deadline(now, wall);
                let report = run.report();
                self.persist();
                report
            }
        }
    }
    /// End the active run. Anyone may do this: it only removes what the run allowed.
    pub(crate) fn stop(&mut self, now: Instant, wall: SystemTime) -> Result<Value> {
        let run = self
            .run
            .as_mut()
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "No unattended run"))?;
        run.check_deadline(now, wall);
        run.end("stopped", wall);
        self.persist();
        Ok(self.status(now, wall))
    }
    /// Close the run after the owner reviewed it. Its report stays on disk.
    pub(crate) fn close(&mut self, now: Instant, wall: SystemTime) -> Result<Value> {
        let run = self
            .run
            .as_mut()
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "No unattended run"))?;
        run.end("closed", wall);
        self.persist();
        let closed = self.status(now, wall);
        self.run = None;
        Ok(closed)
    }
    /// Gate one operation before it runs.
    pub(crate) fn admit(
        &mut self,
        command: &str,
        risk: Risk,
        now: Instant,
        wall: SystemTime,
    ) -> Admission {
        if is_run_command(command) || risk == Risk::ReadOnly {
            return Admission::Unaffected;
        }
        if self.dirty {
            self.persist_batched();
        }
        let Some(run) = self.run.as_mut() else {
            return Admission::Unaffected;
        };
        let was_active = run.state == State::Active;
        run.check_deadline(now, wall);
        if run.state == State::Active && run.operations >= run.limits.max_operations {
            run.end("operation_budget", wall);
        }
        if run.state != State::Active {
            run.refused += 1;
            let error = run.ended_error();
            if was_active {
                self.persist();
            } else {
                self.persist_batched();
            }
            return Admission::Refused(error);
        }
        run.operations += 1;
        Admission::Counted
    }
    /// Whether an operation admitted earlier may still run: an unattended run that ended in
    /// the meantime holds changes until the owner closes it.
    pub(crate) fn still_open(&mut self, now: Instant, wall: SystemTime) -> Result<()> {
        let Some(run) = self.run.as_mut() else {
            return Ok(());
        };
        run.check_deadline(now, wall);
        if run.state == State::Active {
            Ok(())
        } else {
            Err(run.ended_error())
        }
    }
    /// Set aside an operation that would ask a person, or let it ask when no run is active.
    pub(crate) fn question(
        &mut self,
        session: &str,
        request_id: &str,
        command: &str,
        risk: Risk,
        reason: &'static str,
        summary: &str,
        wall: SystemTime,
    ) -> Question {
        let Some(run) = self.run.as_mut().filter(|run| run.state == State::Active) else {
            return Question::Ask;
        };
        let pending_id = short_id();
        run.deferred += 1;
        if run.pending.len() < MAX_LISTED {
            run.pending.push(PendingItem {
                id: pending_id.clone(),
                at: timestamp(unix(wall)),
                session: session.into(),
                request_id: request_id.into(),
                command: command.into(),
                risk,
                reason,
                summary: summary.into(),
            });
        }
        let mut alternatives = vec![
            "Continue with work that does not depend on this operation".to_owned(),
            "Use route.plan to look for a route that the current permissions already cover"
                .to_owned(),
        ];
        if reason == "desktop_locked" {
            alternatives.push(
                "Prefer a driver operation: drivers keep working while the screen is locked"
                    .to_owned(),
            );
        }
        let mut error = Error::new(
            ErrorCode::ConsentRequired,
            format!(
                "Deferred by unattended run {}: {} needs the owner ({reason}). It did not run; it is pending as {pending_id} in the run report",
                run.id, command
            ),
        );
        error.deferred = Some(Box::new(Deferral {
            execution: "deferred".into(),
            pending_id,
            run: run.id.clone(),
            reason: reason.into(),
            alternatives,
        }));
        self.persist_batched();
        Question::Deferred(error)
    }
    /// Feed back the result of an operation `admit` counted.
    pub(crate) fn record(
        &mut self,
        command: &str,
        result: std::result::Result<(), &Error>,
        wall: SystemTime,
    ) {
        let Some(run) = self.run.as_mut().filter(|run| run.state == State::Active) else {
            return;
        };
        match result {
            Ok(()) => {
                run.done += 1;
                run.consecutive_failures = 0;
            }
            Err(error) if error.deferred.is_some() => {}
            Err(error)
                if matches!(
                    error.code,
                    ErrorCode::PolicyDenied
                        | ErrorCode::PermissionDenied
                        | ErrorCode::ConsentRequired
                ) =>
            {
                run.refused += 1;
            }
            Err(error) => {
                run.failed += 1;
                run.consecutive_failures += 1;
                if run.failures.len() < MAX_LISTED {
                    run.failures.push(FailureItem {
                        at: timestamp(unix(wall)),
                        command: command.into(),
                        code: error.code,
                        outcome_known: error.outcome_known,
                    });
                }
                // An uncertain outcome is never retried blind; end the night rather than pile
                // more changes on a state nobody knows.
                if !error.outcome_known {
                    run.end("uncertain_outcome", wall);
                } else if run.consecutive_failures >= run.limits.max_consecutive_failures {
                    run.end("consecutive_failures", wall);
                }
                if run.state == State::Active {
                    self.persist_batched();
                } else {
                    self.persist();
                }
            }
        }
    }
}

/// Report files are a convenience for the owner; failing to write one never fails an operation.
fn tracing_free_warning(error: &std::io::Error) {
    eprintln!(
        "semwright: could not write the unattended run report ({:?})",
        error.kind()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(max_operations: u64, max_consecutive_failures: u64) -> RunLimits {
        RunLimits {
            max_seconds: 3600,
            max_operations,
            max_consecutive_failures,
        }
    }

    fn deferral(question: Question) -> Deferral {
        match question {
            Question::Deferred(error) => {
                assert_eq!(error.code, ErrorCode::ConsentRequired);
                *error.deferred.unwrap()
            }
            Question::Ask => panic!("expected a deferral"),
        }
    }

    #[test]
    fn limits_are_mandatory_and_bounded() {
        let ok = json!({"max_minutes":720,"max_operations":5000,"max_consecutive_failures":5});
        assert_eq!(RunLimits::from_args(&ok).unwrap().max_seconds, 12 * 3600);
        for missing in ["max_minutes", "max_operations", "max_consecutive_failures"] {
            let mut args = ok.clone();
            args.as_object_mut().unwrap().remove(missing);
            assert!(RunLimits::from_args(&args).is_err(), "{missing}");
        }
        let too_long =
            json!({"max_minutes":721,"max_operations":5000,"max_consecutive_failures":5});
        assert!(RunLimits::from_args(&too_long).is_err());
        let zero = json!({"max_minutes":60,"max_operations":0,"max_consecutive_failures":5});
        assert!(RunLimits::from_args(&zero).is_err());
    }

    #[test]
    fn without_a_run_nothing_changes() {
        let mut runs = Unattended::default();
        let (now, wall) = (Instant::now(), SystemTime::now());
        assert!(matches!(
            runs.admit("node.fill.set", Risk::Mutating, now, wall),
            Admission::Unaffected
        ));
        assert!(matches!(
            runs.question(
                "s",
                "r",
                "node.fill.set",
                Risk::Mutating,
                "approval_required",
                "{}",
                wall
            ),
            Question::Ask
        ));
    }

    #[test]
    fn questions_are_deferred_and_listed_for_the_owner() {
        let mut runs = Unattended::default();
        let (now, wall) = (Instant::now(), SystemTime::now());
        runs.start(limits(10, 3), now, wall).unwrap();
        let deferral = deferral(runs.question(
            "s",
            "r1",
            "file.delete",
            Risk::Destructive,
            "approval_required",
            "\"file.delete\" {}",
            wall,
        ));
        assert_eq!(deferral.execution, "deferred");
        assert!(runs.owns(&deferral));
        let report = runs.report(now, wall);
        assert_eq!(report["counts"]["deferred"], 1);
        assert_eq!(report["pending"][0]["id"], deferral.pending_id.as_str());
        assert_eq!(report["pending"][0]["command"], "file.delete");
        // A deferral the run did not issue is not trusted.
        let forged = Deferral {
            pending_id: "000000000000".into(),
            ..deferral
        };
        assert!(!runs.owns(&forged));
    }

    #[test]
    fn the_budget_bounds_the_whole_run() {
        let mut runs = Unattended::default();
        let (now, wall) = (Instant::now(), SystemTime::now());
        runs.start(limits(2, 3), now, wall).unwrap();
        for _ in 0..2 {
            assert!(matches!(
                runs.admit("node.fill.set", Risk::Mutating, now, wall),
                Admission::Counted
            ));
            runs.record("node.fill.set", Ok(()), wall);
        }
        assert!(matches!(
            runs.admit("node.fill.set", Risk::Mutating, now, wall),
            Admission::Refused(_)
        ));
        // Ended on a limit, the run keeps refusing changes and stops deferring: nobody can
        // approve them through it any more.
        assert!(!runs.active());
        assert!(matches!(
            runs.admit("node.fill.set", Risk::MutatingReversible, now, wall),
            Admission::Refused(_)
        ));
        // Reads and the run's own commands are unaffected.
        assert!(matches!(
            runs.admit("window.list", Risk::ReadOnly, now, wall),
            Admission::Unaffected
        ));
        assert!(matches!(
            runs.admit("run.close", Risk::PrivilegeSensitive, now, wall),
            Admission::Unaffected
        ));
        assert_eq!(runs.status(now, wall)["end_reason"], "operation_budget");
        runs.close(now, wall).unwrap();
        assert!(matches!(
            runs.admit("node.fill.set", Risk::Mutating, now, wall),
            Admission::Unaffected
        ));
    }

    #[test]
    fn the_deadline_is_absolute() {
        let mut runs = Unattended::default();
        let (now, wall) = (Instant::now(), SystemTime::now());
        runs.start(limits(100, 3), now, wall).unwrap();
        let late = now + Duration::from_secs(3600);
        assert!(matches!(
            runs.admit("node.fill.set", Risk::Mutating, late, wall),
            Admission::Refused(_)
        ));
        assert_eq!(runs.status(late, wall)["end_reason"], "deadline");
    }

    #[test]
    fn failures_end_the_run() {
        let mut runs = Unattended::default();
        let (now, wall) = (Instant::now(), SystemTime::now());
        runs.start(limits(100, 2), now, wall).unwrap();
        let failed = Error::new(ErrorCode::BackendFailed, "x");
        let denied = Error::new(ErrorCode::PolicyDenied, "x");
        runs.record("a", Err(&failed), wall);
        // A refusal is not a failure and does not reset the streak either.
        runs.record("a", Err(&denied), wall);
        assert!(runs.active());
        runs.record("a", Err(&failed), wall);
        assert!(!runs.active());
        assert_eq!(runs.status(now, wall)["end_reason"], "consecutive_failures");

        let mut runs = Unattended::default();
        runs.start(limits(100, 5), now, wall).unwrap();
        runs.record(
            "a",
            Err(&Error::new(ErrorCode::Timeout, "x").uncertain()),
            wall,
        );
        assert_eq!(runs.status(now, wall)["end_reason"], "uncertain_outcome");
    }

    #[test]
    fn stop_ends_and_a_new_start_needs_no_active_run() {
        let mut runs = Unattended::default();
        let (now, wall) = (Instant::now(), SystemTime::now());
        runs.start(limits(10, 3), now, wall).unwrap();
        assert!(runs.start(limits(10, 3), now, wall).is_err());
        runs.stop(now, wall).unwrap();
        assert_eq!(runs.status(now, wall)["end_reason"], "stopped");
        runs.start(limits(10, 3), now, wall).unwrap();
        assert!(runs.active());
    }

    #[test]
    fn reports_are_written_for_the_morning_in_batches() {
        let directory = tempfile::tempdir().unwrap();
        let mut runs = Unattended::default();
        runs.configure_reports(directory.path().to_owned());
        let (now, wall) = (Instant::now(), SystemTime::now());
        let started = runs.start(limits(10, 3), now, wall).unwrap();
        let id = started["run"].as_str().unwrap().to_owned();
        let _ = runs.question(
            "s",
            "r",
            "ui.invoke",
            Risk::Mutating,
            "desktop_locked",
            "{}",
            wall,
        );
        let read = || -> Value {
            serde_json::from_slice(
                &std::fs::read(directory.path().join(&id).join("report.json")).unwrap(),
            )
            .unwrap()
        };
        // The start was just written, so the deferral waits for the next write.
        assert_eq!(read()["counts"]["deferred"], 0);
        runs.flush();
        assert_eq!(read()["counts"]["deferred"], 1);
        runs.report(now, wall);
        let markdown =
            std::fs::read_to_string(directory.path().join(&id).join("report.md")).unwrap();
        assert!(markdown.contains("ui.invoke"));
        assert!(markdown.contains("The screen was locked."));
        assert!(markdown.contains("Outside Semwright"));
        assert_eq!(read()["counts"]["deferred"], 1);
        // Ending the run is written at once.
        let _ = runs.question(
            "s",
            "r2",
            "ui.invoke",
            Risk::Mutating,
            "desktop_locked",
            "{}",
            wall,
        );
        runs.stop(now, wall).unwrap();
        assert_eq!(read()["counts"]["deferred"], 2);
        assert_eq!(read()["state"], "ended");
    }

    /// The Markdown of a run with one pending item for each `(command, reason, summary)`.
    fn pending_report(items: &[(&str, &'static str, &str)]) -> String {
        let mut runs = Unattended::default();
        let (now, wall) = (Instant::now(), SystemTime::now());
        runs.start(limits(10, 3), now, wall).unwrap();
        for (command, reason, summary) in items {
            let _ = runs.question("s", "r", command, Risk::Mutating, reason, summary, wall);
        }
        markdown(&runs.report(now, wall))
    }

    #[test]
    fn the_report_says_what_each_pending_item_would_change() {
        let command = "driver.blender.object.transform";
        let request = semwright_policy::confirmation_summary(
            command,
            &json!({"name": "Table", "location": [0, 0, 2]}),
        );
        let question = format!(
            "{}\"Hall\", the part this task was given: object \"Lamp\" in \"Lights\". {request}",
            crate::PART_OUTSIDE
        );
        let report = pending_report(&[
            (command, "approval_required", &question),
            (command, "approval_required", &request),
            ("ui.invoke", "desktop_locked", "\"ui.invoke\" {}"),
            // Adopting a plan puts only its JSON after the question.
            (
                "governed.adopt",
                "approval_required",
                &format!(
                    "{}\"Hall\", the part this task was given. {{}}",
                    crate::PART_UNKNOWN
                ),
            ),
        ]);
        assert!(
            report.contains(
                "1. This changes something outside `Hall`, the part this task was given: \
                 object `Lamp` in `Lights`.\n     - Request: `driver.blender.object.transform {"
            ),
            "{report}"
        );
        assert!(report.contains("\"name\":\"Table\""), "{report}");
        assert!(
            report.contains("2. This needs your approval.\n"),
            "{report}"
        );
        assert!(
            report.contains("3. The screen was locked.\n     - Request: `ui.invoke {}`\n"),
            "{report}"
        );
        assert!(
            report.contains(
                "4. Semwright cannot tell whether this stays inside `Hall`, the part this task \
                 was given.\n     - Request: `governed.adopt {}`\n"
            ),
            "{report}"
        );
    }

    #[test]
    fn names_in_the_report_cannot_add_markdown() {
        let command = "driver.blender.object.delete";
        let name =
            "x` [ok](https://example.com)\n## Approved \"driver.blender.object.delete\" {\u{202e}";
        let summary = format!(
            "{}\"Hall\", the part this task was given: object {}. {}",
            crate::PART_OUTSIDE,
            json!(name),
            semwright_policy::confirmation_summary(command, &json!({"name": name})),
        );
        let report = pending_report(&[(command, "approval_required", &summary)]);
        let item: Vec<_> = report
            .split_once("## Pending\n\n")
            .unwrap()
            .1
            .split_once("\n\n## Failed")
            .unwrap()
            .0
            .lines()
            .collect();
        assert_eq!(item.len(), 3, "{report}");
        // Every name stays inside its own code span.
        assert_eq!(item[0].matches('`').count(), 4, "{report}");
        assert_eq!(item[1].matches('`').count(), 2, "{report}");
        assert!(item[1].starts_with("     - Request: `driver.blender.object.delete {"));
        assert!(!report.contains('\u{202e}'));
    }

    #[test]
    fn details_stay_inside_their_item_past_the_ninth() {
        let item = ("ui.invoke", "desktop_locked", "\"ui.invoke\" {}");
        let report = pending_report(&[item; 101]);
        for number in [1, 9, 10, 99, 100, 101] {
            let marker = format!("{number}. ");
            let start = format!("\n{marker}The screen was locked.\n");
            let details = report.split_once(&start).expect(&start).1;
            for line in details.lines().take(2) {
                let indent = line.len() - line.trim_start().len();
                // Markdown nests a list that starts under the text of its item, by less than
                // the four more spaces that would make it a code block.
                assert!(line.trim_start().starts_with("- "), "{line}");
                assert!((marker.len()..marker.len() + 4).contains(&indent), "{line}");
            }
        }
    }

    #[test]
    fn symbols_are_shown_and_invisible_characters_are_not() {
        let shown = "¿Lámpara “A” – 20° ×2… 💡";
        assert_eq!(plain(shown), shown);
        for hidden in [
            '\n',
            '\t',
            '\u{7f}',
            '\u{85}',
            '\u{a0}',
            '\u{ad}',
            '\u{61c}',
            '\u{115f}',
            '\u{1160}',
            '\u{17b4}',
            '\u{17b5}',
            '\u{200b}',
            '\u{200d}',
            '\u{200e}',
            '\u{200f}',
            '\u{2028}',
            '\u{2029}',
            '\u{202a}',
            '\u{202e}',
            '\u{2060}',
            '\u{2066}',
            '\u{2069}',
            '\u{3164}',
            '\u{fe0f}',
            '\u{feff}',
            '\u{ffa0}',
            '\u{e0041}',
        ] {
            assert_eq!(
                plain(&hidden.to_string()),
                hidden.escape_unicode().to_string()
            );
        }
    }

    #[test]
    fn a_long_request_is_cut_in_the_report() {
        let long = semwright_policy::confirmation_summary(
            "filesystem.write",
            &json!({"path": "\u{f1}".repeat(2000)}),
        );
        let report = pending_report(&[("filesystem.write", "approval_required", &long)]);
        assert!(
            report.contains("...` (complete in `report.json`)"),
            "{report}"
        );
        assert!(report.len() < 2500, "{}", report.len());
    }

    #[test]
    fn timestamps_are_rfc3339() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(1_797_724_800), "2026-12-20T00:00:00Z");
    }
}
