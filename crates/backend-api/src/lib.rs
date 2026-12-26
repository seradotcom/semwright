//! Backends know Linux/application protocols, never MCP or caller authorization.
pub mod provider;
use async_trait::async_trait;
pub use provider::{
    NativeProvider, ProvidedCapability, Provider, ProviderInterfaces, ProviderSignal,
};
use semwright_types::{Error, ErrorCode, Feature, NativeTarget, Result, Selector};
use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct Context {
    pub session: String,
    pub request_id: String,
    pub cancellation: CancellationToken,
}
impl Context {
    pub fn check_cancelled(&self) -> Result<()> {
        if self.cancellation.is_cancelled() {
            Err(Error::new(ErrorCode::Cancelled, "Command cancelled"))
        } else {
            Ok(())
        }
    }
}
/// What a backend reports about the control a UI reference points to, for approvals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiActionTarget {
    /// One run of the app the control belongs to, such as `pid:1234@133500000000000000`
    /// (process id and start time). A restarted app, or a new process that reuses the id,
    /// gets a different value.
    pub process: String,
    /// The control's accessible name as the app reports it. Only used to add caution.
    pub name: String,
    /// The control is web content, or belongs to a web browser. Its process hosts pages from
    /// any origin, so one approval for the process would cover all of them: such a control
    /// never gets an app permission.
    pub web_content: bool,
}
/// What a backend reports about the running application behind an `app` value it issued, for
/// a permission that covers working in that application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRun {
    /// Same format as [`UiActionTarget::process`].
    pub process: String,
    /// The process shows content of other origins or applications: a web browser, an
    /// application that is built on or embeds a web engine, or a system host for other
    /// programs' windows. One answer for the process would cover all of them, so none is
    /// offered.
    pub shared: bool,
    /// What is typed or opened in the program can run (a terminal, the shell). Typing there and
    /// pressing a control ask every time.
    pub runs_input: bool,
}

/// A file that is already where a command is about to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingFile {
    /// The contents the backend saw, handed back as `_replace` when the broker lets the
    /// command replace the file. A file that changed in the meantime is not replaced.
    pub fingerprint: String,
    /// The same session wrote these exact contents, so replacing them loses no one's work.
    pub own: bool,
    /// The backend cannot read the contents, so replacing the file also loses what someone
    /// saves there before the owner answers.
    pub unseen: bool,
}

#[async_trait]
pub trait Backend: Send + Sync {
    fn name(&self) -> &'static str;
    fn supports(&self, command: &str) -> bool;
    async fn probe(&self) -> Vec<Feature>;
    /// The exact probe key required by an operation. Unknown mappings fail closed.
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| command.to_owned())
    }
    /// Only trusted native providers may emit internal object-reference markers.
    fn emits_native_refs(&self) -> bool {
        true
    }
    /// Optional bounded signal stream for native semantic events/progress.
    /// Backends remain unable to assign provider authority; the runtime binds provenance.
    fn events(&self) -> Option<broadcast::Receiver<provider::ProviderSignal>> {
        None
    }

    /// Optional backend-side candidate reduction for `ui.find`.
    ///
    /// The returned payload must use the same bounded snapshot envelope as `ui.snapshot`.
    /// It is only an optimization: the broker always reapplies the portable Selector before
    /// returning results. Implementations must return a superset of all portable matches for
    /// the selector predicates they choose to push down; return `None` when that cannot be
    /// proven without changing semantics.
    async fn find_ui_candidates(
        &self,
        _ctx: &Context,
        _selector: &Selector,
        _max_nodes: usize,
        _max_depth: usize,
    ) -> Result<Option<Value>> {
        Ok(None)
    }

    async fn execute(&self, ctx: &Context, command: &str, args: &Value) -> Result<Value>;
    /// Must reject changed/reused identities immediately before side effects.
    async fn validate(&self, _target: &NativeTarget) -> Result<()> {
        Err(Error::new(
            ErrorCode::Unsupported,
            "Backend does not validate this target type",
        ))
    }
    /// The running program behind a window or UI reference: its executable or package, process
    /// id and start time. `None` (the default) when the backend cannot name it. The reference
    /// is validated first, so the answer is about the process the reference was issued for.
    async fn app_identity(
        &self,
        _target: &NativeTarget,
    ) -> Result<Option<semwright_types::AppIdentity>> {
        Ok(None)
    }
    /// The running program an `app` argument names, for reads that are scoped to one
    /// application without a reference. `None` (the default) when the backend cannot tell
    /// which program that is; the read then counts as one that may reach every application.
    async fn app_named(&self, _app: &str) -> Result<Option<semwright_types::AppIdentity>> {
        Ok(None)
    }
    /// The running application an `app` value of this backend stands for. `None` (the default)
    /// keeps one approval per operation.
    async fn app_run(&self, _app: &str) -> Result<Option<AppRun>> {
        Ok(None)
    }
    /// The app process and name of the control behind a UI reference, so that a per-app
    /// session permission can be pinned to that process. `None` (the default) keeps one
    /// approval per operation.
    async fn ui_action_target(&self, _target: &NativeTarget) -> Result<Option<UiActionTarget>> {
        Ok(None)
    }
    /// The file `command` would replace if it ran now, or `None` when it would create a new
    /// one or writes no named file. A backend that answers for a command must also refuse to
    /// replace a file unless its `_replace` argument, which only the broker can set, carries
    /// the fingerprint given here.
    async fn existing_file(
        &self,
        _ctx: &Context,
        _command: &str,
        _args: &Value,
    ) -> Result<Option<ExistingFile>> {
        Ok(None)
    }
    /// Conservative by default: input is forbidden unless a backend can prove focus.
    async fn is_focused(&self, _target: &NativeTarget) -> Result<bool> {
        Ok(false)
    }
    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }
}
pub fn feature(
    backend: &str,
    capability: &str,
    available: bool,
    reason: &str,
    remedy: &str,
) -> Feature {
    Feature {
        backend: backend.into(),
        capability: capability.into(),
        status: if available {
            semwright_types::CapabilityStatus::Supported
        } else {
            semwright_types::CapabilityStatus::Unavailable
        },
        reason: reason.into(),
        remediation: remedy.into(),
    }
}
