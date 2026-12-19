//! `app.launch` for macOS and Windows: start an owner-configured, digest-pinned
//! application by key. The agent names a key; it never supplies an executable, argv,
//! environment or working directory. Linux keeps its pidfd-based `System` backend.
use crate::{Application, is_command_host};
use async_trait::async_trait;
use semwright_backend_api::{Backend, Context, feature};
use semwright_types::{
    Error, ErrorCode, Feature, NativeTarget, Result, arg_str, target_marker, unique_id,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, process::Stdio};
use tokio::process::Command;

/// Environment variables a desktop application needs from the user session. Everything
/// else the broker inherited (tokens, proxies, debugging switches) is withheld.
#[cfg(target_os = "windows")]
const SESSION_ENVIRONMENT: &[&str] = &[
    "SystemRoot",
    "SystemDrive",
    "windir",
    "PATH",
    "PATHEXT",
    "USERPROFILE",
    "USERNAME",
    "USERDOMAIN",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "PUBLIC",
    "TEMP",
    "TMP",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
];
#[cfg(target_os = "macos")]
const SESSION_ENVIRONMENT: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TMPDIR",
    "__CF_USER_TEXT_ENCODING",
];

pub struct Launcher {
    applications: BTreeMap<String, Application>,
}

impl Launcher {
    pub fn new(applications: BTreeMap<String, Application>) -> Result<Self> {
        for app in applications.values() {
            if !app.executable.is_absolute() || app.args.len() > 64 {
                return Err(Error::invalid(
                    "Application launch configuration requires an absolute executable and at most 64 arguments",
                ));
            }
            if app.args.iter().any(|arg| arg.len() > 8192) {
                return Err(Error::invalid("Configured application argument too long"));
            }
            if is_command_host(&app.executable) {
                return Err(Error::invalid(
                    "Shells, script hosts and privilege helpers are not application-launch targets",
                ));
            }
            #[cfg(target_os = "macos")]
            {
                let canonical = std::fs::canonicalize(&app.executable).map_err(|_| {
                    Error::unavailable("Configured application executable not found")
                })?;
                if canonical != app.executable {
                    return Err(Error::new(
                        ErrorCode::PermissionDenied,
                        "Application executable path must already be canonical",
                    ));
                }
            }
            semwright_platform_services::verify_application_executable(
                &app.executable,
                &app.sha256,
            )?;
        }
        Ok(Self { applications })
    }

    async fn launch(&self, ctx: &Context, key: &str) -> Result<Value> {
        let app = self.applications.get(key).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Application key is not on the owner-controlled launch allowlist",
            )
        })?;
        // Re-verify at use: the file may have been replaced since the broker started.
        semwright_platform_services::verify_application_executable(&app.executable, &app.sha256)?;
        let mut command = Command::new(&app.executable);
        command.args(app.launch_args()).env_clear();
        for name in SESSION_ENVIRONMENT {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        #[cfg(target_os = "macos")]
        command.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        if let Some(cwd) = &app.cwd {
            command.current_dir(cwd);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(false);
        detach(&mut command);
        ctx.check_cancelled()?;
        let child = command.spawn()?;
        let pid = child.id().ok_or_else(|| {
            Error::new(ErrorCode::BackendFailed, "Launched process has no PID").uncertain()
        })?;
        // The application outlives this request; dropping the handle neither kills nor
        // waits for it (Tokio reaps it in the background on macOS).
        drop(child);
        Ok(json!({
            "launched": true,
            "process_ref": target_marker(NativeTarget {
                kind: "process".into(),
                identity: unique_id(),
                revision: 0,
                fingerprint: pid.to_string(),
                app: key.into(),
            }),
            "pid": pid
        }))
    }
}

/// A launched application must not share the broker's console or terminal: in
/// foreground approval mode that console carries the operator prompt.
#[cfg(target_os = "windows")]
fn detach(command: &mut Command) {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}

#[cfg(target_os = "macos")]
fn detach(command: &mut Command) {
    // SAFETY: setsid is async-signal-safe and touches no memory shared with the parent.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[async_trait]
impl Backend for Launcher {
    fn name(&self) -> &'static str {
        "system"
    }
    fn supports(&self, command: &str) -> bool {
        command == "app.launch"
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| command.to_owned())
    }
    async fn probe(&self) -> Vec<Feature> {
        vec![feature(
            self.name(),
            "app.launch",
            !self.applications.is_empty(),
            "Only explicitly configured, digest-pinned launch keys are available",
            "Configure a canonical application executable, SHA-256 and fixed arguments in owner configuration",
        )]
    }
    async fn execute(&self, ctx: &Context, command: &str, args: &Value) -> Result<Value> {
        ctx.check_cancelled()?;
        match command {
            "app.launch" => self.launch(ctx, arg_str(args, "application")?).await,
            _ => Err(Error::new(
                ErrorCode::Unsupported,
                "System operation is not implemented on this platform",
            )),
        }
    }
}
