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
use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::process::Stdio;
#[cfg(target_os = "macos")]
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

    async fn launch(&self, ctx: &Context, key: &str, foreground: bool) -> Result<Value> {
        let app = self.applications.get(key).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Application key is not on the owner-controlled launch allowlist",
            )
        })?;
        // Re-verify at use: the file may have been replaced since the broker started.
        semwright_platform_services::verify_application_executable(&app.executable, &app.sha256)?;
        ctx.check_cancelled()?;
        let (pid, activation) = spawn(app, foreground)?;
        Ok(json!({
            "launched": true,
            "process_ref": target_marker(NativeTarget {
                kind: "process".into(),
                identity: unique_id(),
                revision: 0,
                fingerprint: pid.to_string(),
                app: key.into(),
            }),
            "pid": pid,
            "activation": activation
        }))
    }
}

fn session_environment() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    SESSION_ENVIRONMENT
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| ((*name).into(), value)))
        .collect()
}

/// Windows starts the application behind the person's current window unless the agent
/// asked for the foreground: `std::process::Command` cannot pass a show state.
#[cfg(target_os = "windows")]
fn spawn(app: &Application, foreground: bool) -> Result<(u32, &'static str)> {
    let args = app.launch_args();
    let pid = semwright_platform_windows_sys::app_launch::spawn(
        &semwright_platform_windows_sys::app_launch::DesktopLaunch {
            executable: &app.executable,
            args: &args,
            environment: session_environment(),
            cwd: app.cwd.as_deref(),
            foreground,
        },
    )?;
    Ok((
        pid,
        if foreground {
            "foreground"
        } else {
            "background_requested"
        },
    ))
}

/// macOS applications activate themselves when they start; the launcher cannot ask
/// otherwise when it executes the binary directly, so it reports that honestly.
#[cfg(target_os = "macos")]
fn spawn(app: &Application, _foreground: bool) -> Result<(u32, &'static str)> {
    let mut command = Command::new(&app.executable);
    command.args(app.launch_args()).env_clear();
    command.envs(session_environment());
    command.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    if let Some(cwd) = &app.cwd {
        command.current_dir(cwd);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(false);
    // A launched application must not share the broker's terminal: in foreground
    // approval mode that terminal carries the operator prompt.
    // SAFETY: setsid is async-signal-safe and touches no memory shared with the parent.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    let pid = child.id().ok_or_else(|| {
        Error::new(ErrorCode::BackendFailed, "Launched process has no PID").uncertain()
    })?;
    // The application outlives this request; dropping the handle neither kills nor
    // waits for it (Tokio reaps it in the background).
    drop(child);
    Ok((pid, "not_controlled"))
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
            "app.launch" => {
                let foreground = match args.get("foreground") {
                    None => false,
                    Some(Value::Bool(value)) => *value,
                    Some(_) => return Err(Error::invalid("foreground must be a boolean")),
                };
                self.launch(ctx, arg_str(args, "application")?, foreground)
                    .await
            }
            _ => Err(Error::new(
                ErrorCode::Unsupported,
                "System operation is not implemented on this platform",
            )),
        }
    }
}
