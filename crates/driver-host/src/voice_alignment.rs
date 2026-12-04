//! Bind an alignment receipt to the typed request and stdout of its Host child.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use semwright_driver_sdk::{RuntimeToolArg, RuntimeToolCwd, RuntimeToolJobStatus};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

pub(super) const COMMAND: &str = "driver.audio-analysis.voice.align";
const TOOL: &str = "audio-alignment-launcher";
const MAX_STDIN: usize = 65_536;
const MAX_STDOUT: usize = 245_760;
const MAX_STDERR: usize = 1_024;
const TIMEOUT_MS: u64 = 180_000;

pub(super) struct Observation {
    request_id: String,
    stdin: Vec<u8>,
    request_sha256: String,
    argv: Vec<RuntimeToolArg>,
    state: Mutex<State>,
}

enum State {
    Pending,
    LaunchAccepted,
    Started(String),
    Collected(Terminal),
    Rejected,
}

struct Terminal {
    job_id: String,
    stdout_sha256: String,
    stdout_size: usize,
    candidate_sha256: String,
    execution_sha256: String,
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn checked_sha(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| {
            text.len() == 64
                && text
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
        .map(str::to_owned)
}

fn invocation_args(file_name: &str, request_id: &str) -> Vec<RuntimeToolArg> {
    let literal = |value: &str| RuntimeToolArg::Literal {
        value: value.into(),
    };
    let mount = |name: &str| RuntimeToolArg::MountPath {
        mount: name.into(),
        relative: String::new(),
    };
    vec![
        literal("-I"),
        literal("-B"),
        mount("alignment-profile"),
        literal("--input-root"),
        mount("analysis-input"),
        literal("--work-root"),
        mount("analysis-work"),
        literal("--checkpoint-root"),
        mount("alignment-checkpoint"),
        literal("--file-name"),
        literal(file_name),
        literal("--request-id"),
        literal(request_id),
    ]
}

impl Observation {
    pub(super) fn new(args: &Value) -> Option<Self> {
        let fields = args.as_object()?;
        if fields.len() != 2 {
            return None;
        }
        let file_name = args["file_name"].as_str()?;
        let request = args["request"].as_object()?;
        let request_id = request.get("request_id")?.as_str()?;
        if request.get("schema")?.as_str()? != "motionwright.alignment-request/1"
            || request_id.len() != 36
            || !request_id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() || c == b'-')
            || !file_name.ends_with(".wav")
            || file_name.len() > 200
            || file_name.starts_with('.')
            || file_name.contains("..")
            || !file_name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        {
            return None;
        }
        let argv = invocation_args(file_name, request_id);
        let request_id = request_id.to_owned();
        let mut value = Value::Object(request.clone());
        value.sort_all_objects();
        let stdin = serde_json::to_vec(&value).ok()?;
        if stdin.len() > MAX_STDIN {
            return None;
        }
        Some(Self {
            request_id,
            request_sha256: sha256(&stdin),
            stdin,
            argv,
            state: Mutex::new(State::Pending),
        })
    }

    pub(super) fn start(
        &self,
        name: &str,
        args: &[RuntimeToolArg],
        stdin: &[u8],
        timeout_ms: u64,
        cwd: Option<&RuntimeToolCwd>,
    ) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let allowed = matches!(*state, State::Pending)
            && name == TOOL
            && args == self.argv
            && stdin == self.stdin
            && timeout_ms == TIMEOUT_MS
            && cwd.is_none();
        *state = if allowed {
            State::LaunchAccepted
        } else {
            State::Rejected
        };
        allowed
    }

    pub(super) fn bind_job(&self, job_id: &str) {
        if let Ok(mut state) = self.state.lock() {
            *state = if matches!(*state, State::LaunchAccepted) {
                State::Started(job_id.to_owned())
            } else {
                State::Rejected
            };
        }
    }

    pub(super) fn reject(&self) {
        if let Ok(mut state) = self.state.lock() {
            *state = State::Rejected;
        }
    }

    pub(super) fn collect(&self, job_id: &str, status: &RuntimeToolJobStatus) {
        if !status.terminal() {
            return;
        }
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if !matches!(&*state, State::Started(expected) if expected == job_id) {
            *state = State::Rejected;
            return;
        }
        *state = self
            .checked_terminal(job_id, status)
            .map_or(State::Rejected, State::Collected);
    }

    fn checked_terminal(&self, job_id: &str, status: &RuntimeToolJobStatus) -> Option<Terminal> {
        let RuntimeToolJobStatus::Succeeded { output } = status else {
            return None;
        };
        if output.exit_code != 0
            || output.stdout.len() > MAX_STDOUT
            || output.stderr.len() > MAX_STDERR
        {
            return None;
        }
        let envelope: Value = serde_json::from_slice(&output.stdout).ok()?;
        if envelope["schema"] != "motionwright.alignment-runtime-envelope/2"
            || envelope["request_sha256"] != self.request_sha256
        {
            return None;
        }
        Some(Terminal {
            job_id: job_id.to_owned(),
            stdout_sha256: sha256(&output.stdout),
            stdout_size: output.stdout.len(),
            candidate_sha256: checked_sha(&envelope["candidate_file"]["sha256"])?,
            execution_sha256: checked_sha(&envelope["execution_file"]["sha256"])?,
        })
    }

    pub(super) fn matches_result(&self, result: &Value) -> bool {
        let Ok(state) = self.state.lock() else {
            return false;
        };
        let State::Collected(original) = &*state else {
            return false;
        };
        let output = &result["runtime_output"];
        if result.as_object().is_none_or(|fields| fields.len() != 2)
            || result["runtime_job"]
                != json!({
                    "id": original.job_id, "status": "succeeded", "tool_name": TOOL,
                    "request_id": self.request_id, "request_sha256": self.request_sha256,
                    "candidate_sha256": original.candidate_sha256, "execution_sha256": original.execution_sha256,
                })
            || output.as_object().is_none_or(|fields| fields.len() != 4)
            || output["encoding"] != "base64"
            || output["sha256"] != original.stdout_sha256
            || output["size_bytes"].as_u64() != Some(original.stdout_size as u64)
        {
            return false;
        }
        output["data"].as_str().is_some_and(|data| {
            data.len() == original.stdout_size.div_ceil(3) * 4
                && STANDARD.decode(data).is_ok_and(|bytes| {
                    bytes.len() == original.stdout_size && sha256(&bytes) == original.stdout_sha256
                })
        })
    }
}

pub(super) fn authorize_tool_job(
    observation: Option<&Observation>,
    name: &str,
    args: &[RuntimeToolArg],
    stdin: &[u8],
    timeout_ms: u64,
    cwd: Option<&RuntimeToolCwd>,
) -> bool {
    match observation {
        Some(trace) => trace.start(name, args, stdin, timeout_ms, cwd),
        None => is_ordinary_tool(name),
    }
}

pub(super) fn is_ordinary_tool(name: &str) -> bool {
    name != TOOL
}

pub(super) fn same_operation(
    original: Option<&Arc<Observation>>,
    caller: Option<&Arc<Observation>>,
) -> bool {
    match (original, caller) {
        (None, None) => true,
        (Some(original), Some(caller)) => Arc::ptr_eq(original, caller),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_driver_sdk::ToolExecutionOutput;

    const REQUEST: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const JOB: &str = "tool-job-original";

    fn fixture() -> (Value, Vec<RuntimeToolArg>, Vec<u8>, Vec<u8>, Value) {
        let name = format!("{REQUEST}.wav");
        let request = json!({"request_id": REQUEST, "schema": "motionwright.alignment-request/1"});
        let args = json!({"file_name": name, "request": request});
        let stdin = serde_json::to_vec(&request).unwrap();
        let argv = invocation_args(&name, REQUEST);
        let candidate_number = "a".repeat(64);
        let execution_number = "b".repeat(64);
        let mut stdout = serde_json::to_vec(&json!({
            "schema":"motionwright.alignment-runtime-envelope/2",
            "request_sha256": sha256(&stdin),
            "candidate_file":{"sha256":candidate_number},
            "execution_file":{"sha256":execution_number}
        }))
        .unwrap();
        stdout.push(b'\n');
        let response = json!({
            "runtime_job":{
                "id":JOB, "status":"succeeded", "tool_name":TOOL, "request_id":REQUEST,
                "request_sha256":sha256(&stdin), "candidate_sha256":candidate_number,
                "execution_sha256":execution_number
            },
            "runtime_output":{
                "encoding":"base64", "data":STANDARD.encode(&stdout),
                "sha256":sha256(&stdout), "size_bytes":stdout.len()
            }
        });
        (args, argv, stdin, stdout, response)
    }

    fn terminal(stdout: Vec<u8>, exit_code: i32) -> RuntimeToolJobStatus {
        RuntimeToolJobStatus::Succeeded {
            output: ToolExecutionOutput {
                exit_code,
                stdout,
                stderr: vec![],
            },
        }
    }

    #[test]
    fn alignment_launcher_requires_the_original_typed_work() {
        let (args, argv, stdin, ..) = fixture();
        assert!(!authorize_tool_job(
            None, TOOL, &argv, &stdin, 180_000, None
        ));
        assert!(authorize_tool_job(None, "audio-meter", &[], &[], 1, None));
        let original = Observation::new(&args).unwrap();
        assert!(authorize_tool_job(
            Some(&original),
            TOOL,
            &argv,
            &stdin,
            180_000,
            None
        ));
        assert!(!authorize_tool_job(
            Some(&original),
            TOOL,
            &argv,
            &stdin,
            180_000,
            None
        ));

        let other_tool = Observation::new(&args).unwrap();
        assert!(!authorize_tool_job(
            Some(&other_tool),
            "audio-meter",
            &argv,
            &stdin,
            180_000,
            None
        ));
    }

    #[test]
    fn one_execute_cannot_collect_or_cancel_another_executes_alignment_job() {
        let (args, ..) = fixture();
        let original = Arc::new(Observation::new(&args).unwrap());
        let other_execute = Arc::new(Observation::new(&args).unwrap());
        assert!(same_operation(None, None));
        assert!(same_operation(Some(&original), Some(&original.clone())));
        assert!(!same_operation(Some(&original), Some(&other_execute)));
        assert!(!same_operation(None, Some(&original)));
        assert!(!same_operation(Some(&original), None));
    }

    #[test]
    fn matches_only_the_host_child_and_its_original_stdout() {
        let (args, argv, stdin, stdout, response) = fixture();
        let observation = Observation::new(&args).unwrap();
        assert!(!observation.matches_result(&response));
        assert!(observation.start(TOOL, &argv, &stdin, 180_000, None));
        observation.bind_job(JOB);
        observation.collect(JOB, &RuntimeToolJobStatus::Running);
        assert!(!observation.matches_result(&response));
        observation.collect(JOB, &terminal(stdout.clone(), 0));
        assert!(observation.matches_result(&response));

        let mut forged_stdout = stdout;
        forged_stdout[0] = b'[';
        let mut forged = response.clone();
        forged["runtime_output"]["data"] = json!(STANDARD.encode(forged_stdout));
        assert!(!observation.matches_result(&forged));

        for (object, field) in [
            ("runtime_job", "id"),
            ("runtime_job", "request_sha256"),
            ("runtime_job", "candidate_sha256"),
            ("runtime_job", "execution_sha256"),
            ("runtime_output", "data"),
            ("runtime_output", "sha256"),
            ("runtime_output", "size_bytes"),
        ] {
            let mut altered = response.clone();
            altered[object][field] = json!("different");
            assert!(!observation.matches_result(&altered), "{object}.{field}");
        }
    }

    #[test]
    fn rejects_swapped_args_stdin_timeout_and_duplicate_launcher() {
        let (args, argv, stdin, stdout, response) = fixture();
        let mut wrong_argv = argv.clone();
        wrong_argv[7] = RuntimeToolArg::Literal {
            value: "wrong".into(),
        };
        let mut wrong_stdin = stdin.clone();
        wrong_stdin.push(b' ');
        for (argv, stdin, timeout) in [
            (&wrong_argv, &stdin, 180_000),
            (&argv, &wrong_stdin, 180_000),
            (&argv, &stdin, 179_999),
        ] {
            let observation = Observation::new(&args).unwrap();
            assert!(!observation.start(TOOL, argv, stdin, timeout, None));
            observation.collect(JOB, &terminal(stdout.clone(), 0));
            assert!(!observation.matches_result(&response));
        }
        let duplicate = Observation::new(&args).unwrap();
        assert!(duplicate.start(TOOL, &argv, &stdin, 180_000, None));
        assert!(!duplicate.start(TOOL, &argv, &stdin, 180_000, None));
        duplicate.collect(JOB, &terminal(stdout, 0));
        assert!(!duplicate.matches_result(&response));
    }

    #[test]
    fn failure_and_a_terminal_without_the_original_job_cannot_be_substituted() {
        let (args, argv, stdin, stdout, response) = fixture();
        for state in [
            terminal(stdout.clone(), 2),
            terminal(b"{}".to_vec(), 0),
            RuntimeToolJobStatus::Cancelled,
        ] {
            let observation = Observation::new(&args).unwrap();
            assert!(observation.start(TOOL, &argv, &stdin, 180_000, None));
            observation.bind_job(JOB);
            observation.collect(JOB, &state);
            assert!(!observation.matches_result(&response));
        }
        let swapped = Observation::new(&args).unwrap();
        assert!(swapped.start(TOOL, &argv, &stdin, 180_000, None));
        swapped.bind_job(JOB);
        swapped.collect("tool-job-different", &terminal(stdout.clone(), 0));
        assert!(!swapped.matches_result(&response));
        let cancelled = Observation::new(&args).unwrap();
        assert!(cancelled.start(TOOL, &argv, &stdin, 180_000, None));
        cancelled.bind_job(JOB);
        cancelled.reject();
        cancelled.collect(JOB, &terminal(stdout, 0));
        assert!(!cancelled.matches_result(&response));
    }
}
