//! Corroboration from the original Host-owned MLT child, scoped to one Execute.
use semwright_driver_sdk::{RuntimeToolArg, RuntimeToolCwd, RuntimeToolJobStatus};
use serde_json::{Value, json};
use std::sync::Mutex;

pub(super) const COMMAND: &str = "driver.mlt-video.av.mux";
pub(super) const TOOLS: [&str; 4] = ["mlt-runner", "melt", "ffprobe", "ffmpeg"];
const MAX_MUX_REPLY_BYTES: usize = 64 * 1024;

pub(super) struct Observation {
    request: Value,
    state: Mutex<State>,
}

#[derive(Default)]
enum State {
    #[default]
    Pending,
    Started,
    Collected(Value),
    Rejected,
}

fn invocation_args() -> [RuntimeToolArg; 15] {
    let literal = |value: &str| RuntimeToolArg::Literal {
        value: value.into(),
    };
    let mount = |name: &str| RuntimeToolArg::MountPath {
        mount: name.into(),
        relative: String::new(),
    };
    let tool = |name: &str| RuntimeToolArg::ToolPath { tool: name.into() };
    [
        literal("av-operation"),
        literal("--runtime-root"),
        mount("mlt-runtime"),
        literal("--melt-sealed"),
        tool("melt"),
        literal("--ffprobe-sealed"),
        tool("ffprobe"),
        literal("--ffmpeg-sealed"),
        tool("ffmpeg"),
        literal("--project-root"),
        mount("project"),
        literal("--media-root"),
        mount("media"),
        literal("--output-root"),
        mount("output"),
    ]
}

impl Observation {
    pub(super) fn new(descriptor: &str, args: &Value) -> Self {
        Self {
            request: json!({"command":COMMAND,"descriptor_sha256":descriptor,"args":args}),
            state: Mutex::new(State::Pending),
        }
    }

    pub(super) fn start(
        &self,
        name: &str,
        args: &[RuntimeToolArg],
        stdin: &[u8],
        cwd: Option<&RuntimeToolCwd>,
    ) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if !matches!(*state, State::Pending)
            || name != TOOLS[0]
            || cwd.is_some()
            || args != invocation_args()
            || stdin.len() > 65_536
            // The in-tree runner serializes precisely this closed request. Compare
            // bytes to rule out duplicate JSON keys and alternative interpretations.
            || !serde_json::to_vec(&self.request).is_ok_and(|expected| expected == stdin)
        {
            *state = State::Rejected;
            return false;
        }
        *state = State::Started;
        true
    }

    pub(super) fn collect(&self, status: &RuntimeToolJobStatus) {
        if !status.terminal() {
            return;
        }
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if !matches!(*state, State::Started) {
            return;
        }
        *state = match status {
            RuntimeToolJobStatus::Succeeded { output }
                if output.exit_code == 0 && output.stdout.len() <= MAX_MUX_REPLY_BYTES =>
            {
                serde_json::from_slice(&output.stdout).map_or(State::Rejected, State::Collected)
            }
            _ => State::Rejected,
        };
    }

    pub(super) fn matches_result(&self, response: &Value) -> bool {
        self.state.lock().is_ok_and(
            |state| matches!(&*state, State::Collected(original) if original == response),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_driver_sdk::ToolExecutionOutput;

    #[test]
    fn only_the_original_successful_typed_mux_child_can_corroborate_a_result() {
        let args = json!({"video_sha256":"a".repeat(64)});
        let result = json!({"artifact":{"sha256":"b".repeat(64)}});
        let start = || Observation::new("descriptor", &args);
        let output = |exit_code| RuntimeToolJobStatus::Succeeded {
            output: ToolExecutionOutput {
                exit_code,
                stdout: serde_json::to_vec(&result).unwrap(),
                stderr: vec![],
            },
        };
        let original = start();
        let stdin = serde_json::to_vec(&original.request).unwrap();
        assert!(original.start(TOOLS[0], &invocation_args(), &stdin, None));
        original.collect(&RuntimeToolJobStatus::Running);
        assert!(!original.matches_result(&result));
        original.collect(&output(0));
        assert!(original.matches_result(&result));
        assert!(!original.matches_result(&json!({"artifact":{"sha256":"c".repeat(64)}})));
        let duplicate = start();
        assert!(duplicate.start(TOOLS[0], &invocation_args(), &stdin, None));
        assert!(!duplicate.start(TOOLS[0], &invocation_args(), &stdin, None));
        duplicate.collect(&output(0));
        assert!(!duplicate.matches_result(&result));
        let failed = start();
        assert!(failed.start(TOOLS[0], &invocation_args(), &stdin, None));
        failed.collect(&output(1));
        assert!(!failed.matches_result(&result));
        let swapped = start();
        let mut argv = invocation_args();
        argv[8] = RuntimeToolArg::ToolPath {
            tool: "ffprobe".into(),
        };
        assert!(!swapped.start(TOOLS[0], &argv, &stdin, None));
        let wrong = Observation::new("other-descriptor", &args);
        assert!(!wrong.start(TOOLS[0], &invocation_args(), &stdin, None));
    }
}
