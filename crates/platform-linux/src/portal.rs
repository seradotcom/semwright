//! XDG portal RemoteDesktop and Screenshot clients with native consent and RAII revocation.
//! Prefers the portal's EIS transport when negotiated; Notify* remains the pre-EIS fallback.
//! ScreenCast PipeWire capture and RemoteDesktop clipboard/persistence remain separately consented.
use crate::{
    eis::{EisClient, Requested as EisRequested},
    pipewire_capture::{StreamTarget, capture_one, write_png_create_new},
    portal_state::{RestoreRecord, RestoreStatus, RestoreStore},
};
use async_trait::async_trait;
use futures_util::StreamExt;
use semwright_backend_api::{Backend, Context};
use semwright_protocol::private_directory;
use semwright_types::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap, os::unix::net::UnixStream, path::PathBuf, sync::Arc, time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Mutex, OnceCell, oneshot},
};
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedFd as ZOwnedFd, OwnedObjectPath, OwnedValue, Value as DValue},
};
const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const REMOTE: &str = "org.freedesktop.portal.RemoteDesktop";
const CLIPBOARD: &str = "org.freedesktop.portal.Clipboard";
const SCREENCAST: &str = "org.freedesktop.portal.ScreenCast";
const PORTAL_NOTIFY_TEXT_BATCH_SIZE: usize = 4;
const PORTAL_NOTIFY_TEXT_BATCH_INTERVAL: Duration = Duration::from_millis(8);
type Options = HashMap<String, OwnedValue>;
fn error<T>(r: zbus::Result<T>) -> Result<T> {
    r.map_err(|_| Error::new(ErrorCode::BackendFailed, "Portal D-Bus operation failed"))
}
fn option<T>(value: T) -> OwnedValue
where
    T: Into<DValue<'static>>,
{
    OwnedValue::try_from(value.into()).expect("owned static portal option")
}
#[derive(Debug, Clone, Copy, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConsentState {
    NotRequested,
    Pending,
    Granted,
    Denied,
    Expired,
}
/// Unit-tested transition rules used by the live lifecycle.
pub fn transition(state: ConsentState, event: &str) -> Result<ConsentState> {
    match (state, event) {
        (ConsentState::NotRequested | ConsentState::Denied | ConsentState::Expired, "request") => {
            Ok(ConsentState::Pending)
        }
        (ConsentState::Pending, "grant") => Ok(ConsentState::Granted),
        (ConsentState::Pending, "deny") => Ok(ConsentState::Denied),
        (_, "close") => Ok(ConsentState::Expired),
        _ => Err(Error::new(
            ErrorCode::Conflict,
            "Invalid portal consent transition",
        )),
    }
}
struct Session {
    connection: Connection,
    path: OwnedObjectPath,
    owner: String,
    devices: u32,
    persist_mode: u32,
    restore_saved: bool,
    restore_attempted: bool,
    clipboard_enabled: bool,
    clipboard_data: Arc<Mutex<Option<Vec<u8>>>>,
    armed: bool,
    closed: Arc<std::sync::atomic::AtomicBool>,
    eis: Option<EisClient>,
    watch: Option<tokio::task::JoinHandle<()>>,
    eis_watch: Option<tokio::task::JoinHandle<()>>,
    clipboard_watch: Option<tokio::task::JoinHandle<()>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.take() {
            watch.abort();
        }
        if let Some(watch) = self.eis_watch.take() {
            watch.abort();
        }
        if let Some(watch) = self.clipboard_watch.take() {
            watch.abort();
        }
        if self.armed {
            let connection = self.connection.clone();
            let path = self.path.clone();
            // Cancellation drops this guard too. Cleanup does not retain the broker.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if let Ok(proxy) = Proxy::new(
                        &connection,
                        DEST,
                        path.as_str(),
                        "org.freedesktop.portal.Session",
                    )
                    .await
                    {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            proxy.call::<_, _, ()>("Close", &()),
                        )
                        .await;
                    }
                });
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ScreenCastStream {
    node_id: u32,
    target: StreamTarget,
    mapping_id: Option<String>,
    source_type: Option<u32>,
    position: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
}
impl ScreenCastStream {
    fn value(&self, index: usize) -> Value {
        let (target_kind, target_id) = match self.target {
            StreamTarget::Serial(value) => ("pipewire_serial", value),
            StreamTarget::LegacyNode(value) => ("legacy_node", u64::from(value)),
        };
        json!({
            "index":index,
            "node_id":self.node_id,
            "target_kind":target_kind,
            "target_id":target_id,
            "stable_identity":self.target.stable_identity(),
            "mapping_id":self.mapping_id,
            "source_type":self.source_type,
            "position":self.position,
            "logical_size":self.logical_size
        })
    }
}
struct ScreenCastSession {
    connection: Connection,
    path: OwnedObjectPath,
    owner: String,
    streams: Vec<ScreenCastStream>,
    armed: bool,
    closed: Arc<std::sync::atomic::AtomicBool>,
    watch: Option<tokio::task::JoinHandle<()>>,
}
impl Drop for ScreenCastSession {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.take() {
            watch.abort();
        }
        if self.armed {
            let connection = self.connection.clone();
            let path = self.path.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if let Ok(proxy) = Proxy::new(
                        &connection,
                        DEST,
                        path.as_str(),
                        "org.freedesktop.portal.Session",
                    )
                    .await
                    {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            proxy.call::<_, _, ()>("Close", &()),
                        )
                        .await;
                    }
                });
            }
        }
    }
}
fn option_u64(options: &Options, key: &str) -> Option<u64> {
    options
        .get(key)?
        .try_clone()
        .ok()
        .and_then(|value| u64::try_from(value).ok())
}
fn option_u32(options: &Options, key: &str) -> Option<u32> {
    options
        .get(key)?
        .try_clone()
        .ok()
        .and_then(|value| u32::try_from(value).ok())
}
fn option_string(options: &Options, key: &str) -> Option<String> {
    options
        .get(key)?
        .try_clone()
        .ok()
        .and_then(|value| String::try_from(value).ok())
}
fn option_pair_i32(options: &Options, key: &str) -> Option<(i32, i32)> {
    options
        .get(key)?
        .try_clone()
        .ok()
        .and_then(|value| <(i32, i32)>::try_from(value).ok())
}
fn parse_screencast_streams(results: &Options) -> Result<Vec<ScreenCastStream>> {
    let value = results
        .get("streams")
        .ok_or_else(|| Error::new(ErrorCode::BackendFailed, "ScreenCast omitted streams"))?
        .try_clone()
        .map_err(|_| Error::new(ErrorCode::BackendFailed, "Invalid ScreenCast streams value"))?;
    let rows: Vec<(u32, Options)> = value.try_into().map_err(|_| {
        Error::new(
            ErrorCode::BackendFailed,
            "Invalid ScreenCast streams signature",
        )
    })?;
    if rows.is_empty() || rows.len() > 16 {
        return Err(Error::new(
            ErrorCode::BackendFailed,
            "ScreenCast returned an invalid stream count",
        ));
    }
    rows.into_iter()
        .map(|(node_id, properties)| {
            let target = option_u64(&properties, "pipewire-serial")
                .filter(|value| *value != 0)
                .map(StreamTarget::Serial)
                .unwrap_or(StreamTarget::LegacyNode(node_id))
                .validate()?;
            Ok(ScreenCastStream {
                node_id,
                target,
                mapping_id: option_string(&properties, "mapping_id"),
                source_type: option_u32(&properties, "source_type"),
                position: option_pair_i32(&properties, "position"),
                logical_size: option_pair_i32(&properties, "size")
                    .or_else(|| option_pair_i32(&properties, "logical_size")),
            })
        })
        .collect()
}
struct PendingRequest {
    connection: Connection,
    path: String,
    armed: bool,
}
impl Drop for PendingRequest {
    fn drop(&mut self) {
        if self.armed {
            let c = self.connection.clone();
            let p = self.path.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if let Ok(proxy) =
                        Proxy::new(&c, DEST, p.as_str(), "org.freedesktop.portal.Request").await
                    {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            proxy.call::<_, _, ()>("Close", &()),
                        )
                        .await;
                    }
                });
            }
        }
    }
}
struct PendingConsent {
    consent: Arc<Mutex<ConsentState>>,
    armed: bool,
}
impl Drop for PendingConsent {
    fn drop(&mut self) {
        if self.armed {
            let c = self.consent.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let mut current = c.lock().await;
                    if *current == ConsentState::Pending {
                        *current = ConsentState::Expired;
                    }
                });
            }
        }
    }
}
const TESSERACT_NOT_CONFIGURED: &str = "Text recognition on Linux runs an owner-pinned Tesseract; set text_recognition.tesseract (executable and sha256) in daemon.toml";
pub struct Portal {
    connection: OnceCell<Connection>,
    session: Mutex<Option<Session>>,
    consent: Arc<Mutex<ConsentState>>,
    screencast: Mutex<Option<ScreenCastSession>>,
    screencast_consent: Arc<Mutex<ConsentState>>,
    artifacts: PathBuf,
    restore_store: RestoreStore,
    transient_restore: Mutex<Option<RestoreRecord>>,
    bus_address: Option<String>,
    /// Owner-pinned recognizer for `screen.read_elements`; never discovered on `PATH`.
    tesseract: Option<PinnedTesseract>,
}
/// Canonical absolute path plus the SHA-256 the owner pinned; re-verified before every run.
#[derive(Clone, Debug)]
struct PinnedTesseract {
    executable: PathBuf,
    sha256: String,
}
impl PinnedTesseract {
    fn verify(&self) -> Result<()> {
        semwright_platform_services::verify_application_executable(&self.executable, &self.sha256)
    }
}
impl Portal {
    pub fn new(artifacts: PathBuf, state: PathBuf) -> Result<Self> {
        private_directory(&artifacts)?;
        Ok(Self {
            connection: OnceCell::new(),
            session: Mutex::new(None),
            consent: Arc::new(Mutex::new(ConsentState::NotRequested)),
            screencast: Mutex::new(None),
            screencast_consent: Arc::new(Mutex::new(ConsentState::NotRequested)),
            artifacts,
            restore_store: RestoreStore::new(state)?,
            transient_restore: Mutex::new(None),
            bus_address: None,
            tesseract: None,
        })
    }
    /// Pins the recognizer from owner configuration. The path must already be canonical and the
    /// digest must match now; it is checked again before each recognition.
    pub fn with_tesseract(
        mut self,
        tesseract: Option<semwright_platform_common::Application>,
    ) -> Result<Self> {
        let Some(app) = tesseract else {
            return Ok(self);
        };
        if !app.args.is_empty() || app.cwd.is_some() || app.chromium_accessibility {
            return Err(Error::invalid(
                "text_recognition.tesseract takes only executable and sha256; Semwright sets the arguments",
            ));
        }
        let canonical = std::fs::canonicalize(&app.executable)
            .map_err(|_| Error::unavailable("Configured Tesseract executable not found"))?;
        if canonical != app.executable {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                "Tesseract executable path must already be canonical",
            ));
        }
        let pinned = PinnedTesseract {
            executable: app.executable,
            sha256: app.sha256,
        };
        pinned.verify()?;
        self.tesseract = Some(pinned);
        Ok(self)
    }
    #[cfg(test)]
    fn new_for_test(artifacts: PathBuf, state: PathBuf, bus_address: String) -> Result<Self> {
        let mut portal = Self::new(artifacts, state)?;
        portal.bus_address = Some(bus_address);
        Ok(portal)
    }
    async fn connection(&self) -> Result<&Connection> {
        self.connection
            .get_or_try_init(|| async {
                if let Some(address) = self.bus_address.as_deref() {
                    let builder = zbus::connection::Builder::address(address).map_err(|_| {
                        Error::unavailable("Private portal test bus address is invalid")
                    })?;
                    error(builder.build().await)
                } else {
                    error(Connection::session().await)
                }
            })
            .await
    }
    async fn proxy(&self, interface: &'static str) -> Result<Proxy<'_>> {
        error(Proxy::new(self.connection().await?, DEST, PATH, interface).await)
    }
    async fn version(&self, interface: &'static str) -> u32 {
        match self.proxy(interface).await {
            Ok(p) => p.get_property("version").await.unwrap_or(0),
            Err(_) => 0,
        }
    }
    fn start_options(args: &Value) -> Result<(u32, bool)> {
        let persist_mode = args
            .get("persist_mode")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if persist_mode > 2 {
            return Err(Error::invalid("persist_mode must be 0, 1 or 2"));
        }
        let clipboard = args
            .get("clipboard")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok((persist_mode as u32, clipboard))
    }

    async fn take_restore(
        &self,
        persist_mode: u32,
        devices: u32,
        clipboard: bool,
    ) -> Result<Option<RestoreRecord>> {
        match persist_mode {
            0 => Ok(None),
            1 => {
                let mut token = self.transient_restore.lock().await;
                if token
                    .as_ref()
                    .is_some_and(|record| record.matches(1, devices, clipboard))
                {
                    Ok(token.take())
                } else {
                    Ok(None)
                }
            }
            2 => self.restore_store.take_matching(2, devices, clipboard),
            _ => Err(Error::invalid("persist_mode must be 0, 1 or 2")),
        }
    }

    async fn save_restore(&self, record: RestoreRecord) -> Result<()> {
        match record.persist_mode {
            1 => {
                record.validate()?;
                *self.transient_restore.lock().await = Some(record);
                Ok(())
            }
            2 => self.restore_store.save(&record),
            _ => Err(Error::invalid(
                "Only persistent portal sessions can store restore tokens",
            )),
        }
    }

    async fn clear_restore(&self) -> Result<Value> {
        let transient = self.transient_restore.lock().await.take().is_some();
        let durable = self.restore_store.clear()?;
        Ok(json!({
            "cleared": transient || durable,
            "process_token_cleared": transient,
            "durable_token_cleared": durable,
            "portal_permission_revoked": false,
            "note": "Local restore state was forgotten; revoke persistent permission in desktop settings if needed"
        }))
    }

    async fn clipboard_target(
        &self,
        ctx: &Context,
    ) -> Result<(Connection, OwnedObjectPath, Arc<Mutex<Option<Vec<u8>>>>)> {
        let guard = self.session.lock().await;
        let session = guard
            .as_ref()
            .filter(|session| session.owner == ctx.session)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::ConsentRequired,
                    "Clipboard portal access belongs to another or no broker session",
                )
            })?;
        if session.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::new(
                ErrorCode::ConsentRequired,
                "Portal session was revoked or closed",
            ));
        }
        if !session.clipboard_enabled {
            return Err(Error::new(
                ErrorCode::ConsentRequired,
                "Start the portal session with clipboard=true and approve clipboard access",
            ));
        }
        Ok((
            session.connection.clone(),
            session.path.clone(),
            session.clipboard_data.clone(),
        ))
    }

    async fn start_clipboard_watch(session: &mut Session) -> Result<()> {
        let connection = session.connection.clone();
        let session_path = session.path.clone();
        let data = session.clipboard_data.clone();
        let closed = session.closed.clone();
        let (ready_tx, ready_rx) = oneshot::channel::<Result<()>>();
        let handle = tokio::spawn(async move {
            let proxy = match Proxy::new(&connection, DEST, PATH, CLIPBOARD).await {
                Ok(proxy) => proxy,
                Err(_) => {
                    let _ = ready_tx.send(Err(Error::new(
                        ErrorCode::BackendFailed,
                        "Clipboard portal proxy unavailable",
                    )));
                    return;
                }
            };
            let mut transfers = match proxy.receive_signal("SelectionTransfer").await {
                Ok(transfers) => transfers,
                Err(_) => {
                    let _ = ready_tx.send(Err(Error::new(
                        ErrorCode::BackendFailed,
                        "Clipboard transfer signal unavailable",
                    )));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(()));
            while let Some(message) = transfers.next().await {
                if closed.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let Ok((path, mime_type, serial)) = message
                    .body()
                    .deserialize::<(OwnedObjectPath, String, u32)>()
                else {
                    continue;
                };
                if path != session_path {
                    continue;
                }
                let payload = if matches!(
                    mime_type.as_str(),
                    "text/plain;charset=utf-8" | "text/plain"
                ) {
                    data.lock().await.clone()
                } else {
                    None
                };
                let mut success = false;
                if let Some(bytes) = payload {
                    let fd: zbus::Result<ZOwnedFd> =
                        proxy.call("SelectionWrite", &(&session_path, serial)).await;
                    if let Ok(fd) = fd {
                        let fd: std::os::fd::OwnedFd = fd.into();
                        let mut output = tokio::fs::File::from_std(std::fs::File::from(fd));
                        if output.write_all(&bytes).await.is_ok() && output.flush().await.is_ok() {
                            success = true;
                        }
                    }
                }
                let _ = proxy
                    .call::<_, _, ()>("SelectionWriteDone", &(&session_path, serial, success))
                    .await;
            }
        });
        match ready_rx.await {
            Ok(result) => result?,
            Err(_) => {
                return Err(Error::new(
                    ErrorCode::BackendFailed,
                    "Clipboard transfer watcher failed to initialize",
                ));
            }
        }
        session.clipboard_watch = Some(handle);
        Ok(())
    }

    async fn clipboard_read(&self, ctx: &Context, args: &Value) -> Result<Value> {
        ctx.check_cancelled()?;
        let (connection, path, _) = self.clipboard_target(ctx).await?;
        let proxy = error(Proxy::new(&connection, DEST, PATH, CLIPBOARD).await)?;
        let mut selected = None;
        for mime_type in ["text/plain;charset=utf-8", "text/plain"] {
            let fd: zbus::Result<ZOwnedFd> = proxy.call("SelectionRead", &(&path, mime_type)).await;
            if let Ok(fd) = fd {
                selected = Some((fd, mime_type));
                break;
            }
        }
        let (fd, mime_type) = selected.ok_or_else(|| {
            Error::unavailable("Portal clipboard does not currently expose UTF-8 text")
        })?;
        let fd: std::os::fd::OwnedFd = fd.into();
        let file = tokio::fs::File::from_std(std::fs::File::from(fd));
        let limit = args
            .get("max_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(1_048_576)
            .min(1_048_576);
        let mut bytes = vec![];
        let mut limited = file.take(limit + 1);
        tokio::select! {
            _ = ctx.cancellation.cancelled() => {
                return Err(Error::new(ErrorCode::Cancelled, "Clipboard read cancelled"));
            }
            result = limited.read_to_end(&mut bytes) => {
                result?;
            }
        }
        if bytes.len() > limit as usize {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Clipboard exceeds read budget",
            ));
        }
        let text =
            String::from_utf8(bytes).map_err(|_| Error::invalid("Clipboard is not UTF-8 text"))?;
        Ok(json!({
            "text": text,
            "backend_route": "portal",
            "mime_type": mime_type
        }))
    }

    async fn clipboard_write(&self, ctx: &Context, args: &Value) -> Result<Value> {
        ctx.check_cancelled()?;
        let text = arg_str(args, "text")?;
        if text.len() > 65_536 {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Clipboard write exceeds text budget",
            ));
        }
        let (connection, path, data) = self.clipboard_target(ctx).await?;
        *data.lock().await = Some(text.as_bytes().to_vec());
        let proxy = error(Proxy::new(&connection, DEST, PATH, CLIPBOARD).await)?;
        let mut options = Options::new();
        options.insert(
            "mime_types".into(),
            option(vec![
                "text/plain;charset=utf-8".to_owned(),
                "text/plain".to_owned(),
            ]),
        );
        if let Err(error_value) = proxy
            .call::<_, _, ()>("SetSelection", &(&path, options))
            .await
        {
            *data.lock().await = None;
            return error(Err(error_value));
        }
        Ok(json!({
            "written": true,
            "bytes": text.len(),
            "lifetime": "portal_session",
            "backend_route": "portal"
        }))
    }

    async fn start_screencast(&self, ctx: &Context, args: &Value) -> Result<Value> {
        let mut guard = self.screencast.lock().await;
        if guard
            .as_ref()
            .is_some_and(|session| session.closed.load(std::sync::atomic::Ordering::SeqCst))
        {
            guard.take();
            *self.screencast_consent.lock().await = ConsentState::Expired;
        }
        if let Some(existing) = guard.as_ref() {
            if existing.owner != ctx.session {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "ScreenCast is already bound to another broker session",
                ));
            }
            return Ok(json!({
                "consent":"granted",
                "active":true,
                "already_active":true,
                "persistent":false,
                "streams":existing.streams.iter().enumerate().map(|(index,stream)|stream.value(index)).collect::<Vec<_>>()
            }));
        }

        let current = *self.screencast_consent.lock().await;
        *self.screencast_consent.lock().await = transition(current, "request")?;
        let mut pending = PendingConsent {
            consent: self.screencast_consent.clone(),
            armed: true,
        };
        let result = self.start_screencast_inner(ctx, args).await;
        pending.armed = false;
        match result {
            Ok(session) => {
                let streams = session
                    .streams
                    .iter()
                    .enumerate()
                    .map(|(index, stream)| stream.value(index))
                    .collect::<Vec<_>>();
                let mut consent = self.screencast_consent.lock().await;
                if session.closed.load(std::sync::atomic::Ordering::SeqCst) {
                    *consent = ConsentState::Expired;
                    return Err(Error::new(
                        ErrorCode::ConsentRequired,
                        "ScreenCast session was revoked while consent was pending",
                    ));
                }
                *consent = transition(*consent, "grant")?;
                *guard = Some(session);
                Ok(json!({
                    "consent":"granted",
                    "active":true,
                    "already_active":false,
                    "persistent":false,
                    "streams":streams
                }))
            }
            Err(error) => {
                let mut consent = self.screencast_consent.lock().await;
                if *consent == ConsentState::Pending {
                    *consent = ConsentState::Denied;
                }
                Err(error)
            }
        }
    }

    async fn start_screencast_inner(
        &self,
        ctx: &Context,
        args: &Value,
    ) -> Result<ScreenCastSession> {
        let version = self.version(SCREENCAST).await;
        if version == 0 {
            return Err(Error::new(
                ErrorCode::Unavailable,
                "ScreenCast portal is unavailable",
            ));
        }
        let proxy = self.proxy(SCREENCAST).await?;
        let available_sources: u32 = error(proxy.get_property("AvailableSourceTypes").await)?;
        let requested_sources = match args["source"].as_str().unwrap_or("any") {
            "monitor" => 1,
            "window" => 2,
            "any" => 1 | 2,
            _ => return Err(Error::invalid("Unknown ScreenCast source selector")),
        };
        let selected_sources = requested_sources & available_sources;
        if selected_sources == 0 {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Requested ScreenCast source type is unavailable",
            ));
        }
        let multiple = args["multiple"].as_bool().unwrap_or(false);
        let cursor_name = args["cursor"].as_str().unwrap_or("embedded");
        let cursor_mode = match cursor_name {
            "hidden" => 1,
            "embedded" => 2,
            _ => return Err(Error::invalid("Unsupported ScreenCast cursor mode")),
        };
        if version < 2 && cursor_name != "embedded" {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "This ScreenCast portal version cannot select cursor mode",
            ));
        }
        if version >= 2 {
            let available_cursor: u32 = error(proxy.get_property("AvailableCursorModes").await)?;
            if available_cursor & cursor_mode == 0 {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Requested ScreenCast cursor mode is unavailable",
                ));
            }
        }

        let results = self
            .request(ctx, SCREENCAST, "CreateSession", |mut options| {
                options.insert(
                    "session_handle_token".into(),
                    option(format!("sw{}", uuid::Uuid::new_v4().simple())),
                );
                RequestBody::Options(options)
            })
            .await?;
        let value = results.get("session_handle").ok_or_else(|| {
            Error::new(
                ErrorCode::BackendFailed,
                "ScreenCast omitted session handle",
            )
        })?;
        let raw = String::try_from(value.try_clone().map_err(|_| {
            Error::new(
                ErrorCode::BackendFailed,
                "Invalid ScreenCast session handle",
            )
        })?)
        .or_else(|_| {
            value
                .try_clone()
                .and_then(OwnedObjectPath::try_from)
                .map(|path| path.to_string())
        })
        .map_err(|_| {
            Error::new(
                ErrorCode::BackendFailed,
                "Invalid ScreenCast session handle type",
            )
        })?;
        let path = OwnedObjectPath::try_from(raw)
            .map_err(|_| Error::new(ErrorCode::BackendFailed, "Invalid ScreenCast session path"))?;

        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let session_proxy = error(
            Proxy::new(
                self.connection().await?,
                DEST,
                path.as_str(),
                "org.freedesktop.portal.Session",
            )
            .await,
        )?;
        let mut closed_signals = error(session_proxy.receive_signal("Closed").await)?;
        let closed_flag = closed.clone();
        let consent = self.screencast_consent.clone();
        let watch = tokio::spawn(async move {
            let _ = closed_signals.next().await;
            closed_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            *consent.lock().await = ConsentState::Expired;
        });
        let mut session = ScreenCastSession {
            connection: self.connection().await?.clone(),
            path: path.clone(),
            owner: ctx.session.clone(),
            streams: vec![],
            armed: true,
            closed,
            watch: Some(watch),
        };

        self.request(ctx, SCREENCAST, "SelectSources", |mut options| {
            options.insert("types".into(), option(selected_sources));
            options.insert("multiple".into(), option(multiple));
            if version >= 2 {
                options.insert("cursor_mode".into(), option(cursor_mode));
            }
            RequestBody::Session(path.clone(), options)
        })
        .await?;
        ctx.check_cancelled()?;
        let results = self
            .request(ctx, SCREENCAST, "Start", |options| {
                RequestBody::Start(path.clone(), options)
            })
            .await?;
        if session.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::new(
                ErrorCode::ConsentRequired,
                "ScreenCast session was revoked while consent was pending",
            ));
        }
        session.streams = parse_screencast_streams(&results)?;
        Ok(session)
    }

    async fn stop_screencast(&self, owner: Option<&str>) -> Result<Value> {
        let mut guard = self.screencast.lock().await;
        if let Some(session) = guard.as_ref()
            && owner.is_some_and(|candidate| candidate != session.owner)
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Cannot close another broker session's ScreenCast grant",
            ));
        }
        if let Some(mut session) = guard.take() {
            let proxy = error(
                Proxy::new(
                    &session.connection,
                    DEST,
                    session.path.as_str(),
                    "org.freedesktop.portal.Session",
                )
                .await,
            )?;
            error(proxy.call::<_, _, ()>("Close", &()).await)?;
            session.armed = false;
        }
        *self.screencast_consent.lock().await = ConsentState::Expired;
        Ok(json!({"active":false,"consent":"expired"}))
    }

    async fn screencast_info(&self, owner: &str) -> Value {
        let version = self.version(SCREENCAST).await;
        let (available_sources, available_cursor_modes) = match self.proxy(SCREENCAST).await {
            Ok(proxy) if version > 0 => (
                proxy
                    .get_property::<u32>("AvailableSourceTypes")
                    .await
                    .unwrap_or(0),
                if version >= 2 {
                    proxy
                        .get_property::<u32>("AvailableCursorModes")
                        .await
                        .unwrap_or(0)
                } else {
                    0
                },
            ),
            _ => (0, 0),
        };
        let guard = self.screencast.lock().await;
        let active = guard
            .as_ref()
            .is_some_and(|session| !session.closed.load(std::sync::atomic::Ordering::SeqCst));
        let owned = guard.as_ref().is_some_and(|session| session.owner == owner);
        let streams = guard
            .as_ref()
            .filter(|_| owned && active)
            .map(|session| {
                session
                    .streams
                    .iter()
                    .enumerate()
                    .map(|(index, stream)| stream.value(index))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        json!({
            "screencast_version":version,
            "pixel_stream":if version > 0 {"available"} else {"unavailable"},
            "active":active,
            "owned_by_session":owned,
            "consent":*self.screencast_consent.lock().await,
            "persistent_tokens":false,
            "available_source_types":available_sources,
            "available_cursor_modes":available_cursor_modes,
            "streams":streams
        })
    }

    async fn open_pipewire_remote(&self, path: &OwnedObjectPath) -> Result<std::os::fd::OwnedFd> {
        let proxy = self.proxy(SCREENCAST).await?;
        let options = Options::new();
        let fd: ZOwnedFd = error(proxy.call("OpenPipeWireRemote", &(path, options)).await)?;
        Ok(fd.into())
    }

    async fn capture_screencast_frame(&self, ctx: &Context, args: &Value) -> Result<Value> {
        let index = args["stream"]
            .as_u64()
            .map(usize::try_from)
            .transpose()
            .map_err(|_| Error::invalid("ScreenCast stream index is too large"))?
            .unwrap_or(0);
        let timeout_ms = args["timeout_ms"].as_u64().unwrap_or(5_000);
        if !(100..=30_000).contains(&timeout_ms) {
            return Err(Error::invalid("PipeWire capture timeout is outside bounds"));
        }
        let (path, stream, closed) = {
            let guard = self.screencast.lock().await;
            let session = guard.as_ref().ok_or_else(|| {
                Error::new(
                    ErrorCode::ConsentRequired,
                    "Start a ScreenCast session before capturing frames",
                )
            })?;
            if session.owner != ctx.session {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "ScreenCast belongs to another broker session",
                ));
            }
            if session.closed.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(Error::new(
                    ErrorCode::ConsentRequired,
                    "ScreenCast session was revoked or closed",
                ));
            }
            let stream = session
                .streams
                .get(index)
                .cloned()
                .ok_or_else(|| Error::invalid("ScreenCast stream index is out of range"))?;
            (session.path.clone(), stream, session.closed.clone())
        };
        ctx.check_cancelled()?;
        let remote = self.open_pipewire_remote(&path).await?;
        let destination = self
            .artifacts
            .join(format!("stream-{}.png", uuid::Uuid::new_v4().simple()));
        let artifact = destination.clone();
        let cancellation = ctx.cancellation.clone();
        let target = stream.target;
        let frame = tokio::task::spawn_blocking(move || -> Result<(u32, u32, String)> {
            let frame = capture_one(
                remote,
                target,
                Duration::from_millis(timeout_ms),
                cancellation,
            )?;
            let format = match frame.format {
                crate::pipewire_capture::PixelFormat::Rgba => "rgba",
                crate::pipewire_capture::PixelFormat::Bgra => "bgra",
                crate::pipewire_capture::PixelFormat::Rgbx => "rgbx",
                crate::pipewire_capture::PixelFormat::Bgrx => "bgrx",
                crate::pipewire_capture::PixelFormat::Rgb => "rgb",
                crate::pipewire_capture::PixelFormat::Bgr => "bgr",
            };
            let dimensions = (frame.width, frame.height, format.to_owned());
            write_png_create_new(&frame, &artifact)?;
            Ok(dimensions)
        })
        .await
        .map_err(|_| Error::new(ErrorCode::BackendFailed, "PipeWire capture worker failed"))??;
        if closed.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = tokio::fs::remove_file(&destination).await;
            return Err(Error::new(
                ErrorCode::ConsentRequired,
                "ScreenCast session closed during capture",
            ));
        }
        let cleanup = destination.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(300)).await;
            let _ = tokio::fs::remove_file(cleanup).await;
        });
        Ok(json!({
            "artifact":destination,
            "expires_in_seconds":300,
            "mime_type":"image/png",
            "width":frame.0,
            "height":frame.1,
            "source_format":frame.2,
            "stream":stream.value(index),
            "warning":"ScreenCast frames may contain sensitive content; image bytes are never audited"
        }))
    }

    async fn connect_eis(
        &self,
        path: &OwnedObjectPath,
        requested: EisRequested,
    ) -> Result<Option<EisClient>> {
        if self.version(REMOTE).await < 2 {
            return Ok(None);
        }
        let proxy = self.proxy(REMOTE).await?;
        let options = Options::new();
        let fd: ZOwnedFd = match proxy.call("ConnectToEIS", &(path, options)).await {
            Ok(fd) => fd,
            Err(_) => return Ok(None),
        };
        let fd: std::os::fd::OwnedFd = fd.into();
        let stream = UnixStream::from(fd);
        EisClient::connect(stream, requested).await.map(Some)
    }
    async fn request<B>(
        &self,
        ctx: &Context,
        interface: &'static str,
        method: &str,
        build: B,
    ) -> Result<Options>
    where
        B: FnOnce(Options) -> RequestBody,
    {
        let c = self.connection().await?;
        let sender = c
            .unique_name()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::BackendFailed,
                    "Portal connection has no unique bus name",
                )
            })?
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let token = format!("sw{}", uuid::Uuid::new_v4().simple());
        let request_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
        let request = error(
            Proxy::new(
                c,
                DEST,
                request_path.as_str(),
                "org.freedesktop.portal.Request",
            )
            .await,
        )?;
        let mut responses = error(request.receive_signal("Response").await)?;
        let mut pending = PendingRequest {
            connection: c.clone(),
            path: request_path.clone(),
            armed: true,
        };
        let mut options = Options::new();
        options.insert("handle_token".into(), option(token));
        let proxy = self.proxy(interface).await?;
        let path: OwnedObjectPath = match build(options) {
            RequestBody::Options(opts) => error(proxy.call(method, &(opts,)).await)?,
            RequestBody::Session(path, opts) => error(proxy.call(method, &(path, opts)).await)?,
            RequestBody::Start(path, opts) => error(proxy.call(method, &(path, "", opts)).await)?,
            RequestBody::Screenshot(opts) => error(proxy.call(method, &("", opts)).await)?,
        };
        if path.as_str() != request_path {
            // Never miss a response by reconnecting after the call. An unexpected
            // path indicates a non-conforming backend and fails closed.
            return Err(Error::new(
                ErrorCode::BackendFailed,
                "Portal returned an unexpected request path",
            ));
        }
        let response = tokio::select! {
            _=ctx.cancellation.cancelled()=>{let _=request.call::<_,_,()>("Close",&()).await;return Err(Error::new(ErrorCode::Cancelled,"Portal request cancelled"));},
            reply=tokio::time::timeout(Duration::from_secs(110),responses.next())=>reply,
        };
        let message = match response {
            Ok(Some(signal)) => signal,
            _ => {
                let _ = request.call::<_, _, ()>("Close", &()).await;
                return Err(Error::new(
                    ErrorCode::Timeout,
                    "Portal consent response did not arrive",
                ));
            }
        };
        let (status, results): (u32, Options) = message.body().deserialize().map_err(|_| {
            Error::new(
                ErrorCode::BackendFailed,
                "Invalid portal response signature",
            )
        })?;
        pending.armed = false;
        match status {
            0 => Ok(results),
            1 => Err(Error::new(
                ErrorCode::ConsentRequired,
                "User cancelled portal consent",
            )),
            _ => Err(Error::new(
                ErrorCode::PermissionDenied,
                "Portal denied the request",
            )),
        }
    }
    async fn start(&self, ctx: &Context, args: &Value) -> Result<Value> {
        let mut guard = self.session.lock().await;
        if guard
            .as_ref()
            .is_some_and(|s| s.closed.load(std::sync::atomic::Ordering::SeqCst))
        {
            guard.take();
            *self.consent.lock().await = ConsentState::Expired;
        }
        if let Some(existing) = guard.as_ref() {
            return if existing.owner == ctx.session {
                let route = if existing.eis.is_some() {
                    "eis"
                } else {
                    "portal_notify"
                };
                Ok(json!({
                    "consent":"granted",
                    "already_active":true,
                    "devices":existing.devices,
                    "ephemeral":existing.persist_mode == 0 || !existing.restore_saved,
                    "input_route":route,
                    "eis":existing.eis.is_some(),
                    "persist_mode":existing.persist_mode,
                    "restore_saved":existing.restore_saved,
                    "restore_attempted":existing.restore_attempted,
                    "clipboard_enabled":existing.clipboard_enabled
                }))
            } else {
                Err(Error::new(
                    ErrorCode::Conflict,
                    "Remote input is already bound to another broker session",
                ))
            };
        }
        let current = *self.consent.lock().await;
        *self.consent.lock().await = transition(current, "request")?;
        let mut pending = PendingConsent {
            consent: self.consent.clone(),
            armed: true,
        };
        let result = self.start_inner(ctx, args).await;
        pending.armed = false;
        match result {
            Ok(session) => {
                let devices = session.devices;
                let eis = session.eis.is_some();
                let route = if eis { "eis" } else { "portal_notify" };
                let persist_mode = session.persist_mode;
                let restore_saved = session.restore_saved;
                let restore_attempted = session.restore_attempted;
                let clipboard_enabled = session.clipboard_enabled;
                let mut consent = self.consent.lock().await;
                if session.closed.load(std::sync::atomic::Ordering::SeqCst) {
                    *consent = ConsentState::Expired;
                    return Err(Error::new(
                        ErrorCode::ConsentRequired,
                        "Portal input session was revoked while consent was pending",
                    ));
                }
                *consent = transition(*consent, "grant")?;
                *guard = Some(session);
                Ok(json!({
                    "consent":"granted",
                    "devices":devices,
                    "ephemeral":persist_mode == 0 || !restore_saved,
                    "persist_mode":persist_mode,
                    "restore_saved":restore_saved,
                    "restore_attempted":restore_attempted,
                    "clipboard_enabled":clipboard_enabled,
                    "input_route":route,
                    "eis":eis
                }))
            }
            Err(e) => {
                let mut consent = self.consent.lock().await;
                if *consent == ConsentState::Pending {
                    *consent = ConsentState::Denied;
                }
                Err(e)
            }
        }
    }

    async fn start_inner(&self, ctx: &Context, args: &Value) -> Result<Session> {
        let keyboard = args["keyboard"].as_bool().unwrap_or(true);
        let pointer = args["pointer"].as_bool().unwrap_or(true);
        let types = (if keyboard { 1 } else { 0 }) | (if pointer { 2 } else { 0 });
        if types == 0 {
            return Err(Error::invalid("Select at least one remote device"));
        }
        let (persist_mode, clipboard_requested) = Self::start_options(args)?;
        let remote_version = self.version(REMOTE).await;
        if persist_mode > 0 && remote_version < 2 {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "RemoteDesktop persistence requires portal interface version 2",
            ));
        }
        if clipboard_requested && (remote_version < 2 || self.version(CLIPBOARD).await == 0) {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "This portal backend does not support RemoteDesktop clipboard integration",
            ));
        }
        let available: u32 = error(
            self.proxy(REMOTE)
                .await?
                .get_property("AvailableDeviceTypes")
                .await,
        )?;
        if types & available != types {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Requested devices are not exposed by this portal backend",
            ));
        }

        // Restore tokens are single-use. Remove a matching token from local state before
        // SelectDevices so a crash cannot cause reuse after the portal has consumed it.
        let restore = self
            .take_restore(persist_mode, types, clipboard_requested)
            .await?;
        let restore_attempted = restore.is_some();
        let restore_token = restore.map(|record| record.restore_token);

        let results = self
            .request(ctx, REMOTE, "CreateSession", |mut opts| {
                opts.insert(
                    "session_handle_token".into(),
                    option(format!("sw{}", uuid::Uuid::new_v4().simple())),
                );
                RequestBody::Options(opts)
            })
            .await?;
        let value = results
            .get("session_handle")
            .ok_or_else(|| Error::new(ErrorCode::BackendFailed, "Portal omitted session handle"))?;
        // The historical portal session_handle is a string despite its path semantics.
        let raw = String::try_from(
            value
                .try_clone()
                .map_err(|_| Error::new(ErrorCode::BackendFailed, "Invalid session handle"))?,
        )
        .or_else(|_| {
            value
                .try_clone()
                .and_then(OwnedObjectPath::try_from)
                .map(|p| p.to_string())
        })
        .map_err(|_| Error::new(ErrorCode::BackendFailed, "Invalid session handle type"))?;
        let path = OwnedObjectPath::try_from(raw)
            .map_err(|_| Error::new(ErrorCode::BackendFailed, "Invalid portal session path"))?;
        let mut session = Session {
            connection: self.connection().await?.clone(),
            path: path.clone(),
            owner: ctx.session.clone(),
            devices: 0,
            persist_mode,
            restore_saved: false,
            restore_attempted,
            clipboard_enabled: false,
            clipboard_data: Arc::new(Mutex::new(None)),
            armed: true,
            closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            eis: None,
            watch: None,
            eis_watch: None,
            clipboard_watch: None,
        };
        let closed = session.closed.clone();
        let consent = self.consent.clone();
        let session_proxy = error(
            Proxy::new(
                &session.connection,
                DEST,
                session.path.as_str(),
                "org.freedesktop.portal.Session",
            )
            .await,
        )?;
        let mut signals = error(session_proxy.receive_signal("Closed").await)?;
        session.watch = Some(tokio::spawn(async move {
            let _ = signals.next().await;
            closed.store(true, std::sync::atomic::Ordering::SeqCst);
            *consent.lock().await = ConsentState::Expired;
        }));

        self.request(ctx, REMOTE, "SelectDevices", |mut opts| {
            opts.insert("types".into(), option(types));
            if persist_mode > 0 {
                opts.insert("persist_mode".into(), option(persist_mode));
                if let Some(token) = restore_token.clone() {
                    opts.insert("restore_token".into(), option(token));
                }
            }
            RequestBody::Session(path.clone(), opts)
        })
        .await?;

        if clipboard_requested {
            let clipboard = self.proxy(CLIPBOARD).await?;
            let options = Options::new();
            error(
                clipboard
                    .call::<_, _, ()>("RequestClipboard", &(&path, options))
                    .await,
            )?;
        }

        let results = self
            .request(ctx, REMOTE, "Start", |opts| RequestBody::Start(path, opts))
            .await?;
        if session.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::new(
                ErrorCode::ConsentRequired,
                "Portal input session was revoked while consent was pending",
            ));
        }
        let devices = results
            .get("devices")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        if devices & types != types {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                "Portal did not grant all requested devices",
            ));
        }
        session.devices = devices;

        let clipboard_enabled = results
            .get("clipboard_enabled")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        if clipboard_requested && !clipboard_enabled {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                "Portal did not grant requested clipboard access",
            ));
        }
        session.clipboard_enabled = clipboard_enabled;

        if persist_mode > 0 {
            let new_restore = results
                .get("restore_token")
                .and_then(|value| value.try_clone().ok())
                .and_then(|value| String::try_from(value).ok());
            if let Some(restore_token) = new_restore {
                self.save_restore(RestoreRecord {
                    version: 1,
                    restore_token,
                    persist_mode,
                    devices: types,
                    clipboard: clipboard_requested,
                })
                .await?;
                session.restore_saved = true;
            }
        }

        if session.clipboard_enabled {
            Self::start_clipboard_watch(&mut session).await?;
        }

        if let Some(eis) = self
            .connect_eis(&session.path, EisRequested { keyboard, pointer })
            .await?
        {
            let watched = eis.clone();
            let connection = session.connection.clone();
            let path = session.path.clone();
            let closed = session.closed.clone();
            let consent = self.consent.clone();
            session.eis_watch = Some(tokio::spawn(async move {
                watched.wait_closed().await;
                if !closed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    if let Ok(proxy) = Proxy::new(
                        &connection,
                        DEST,
                        path.as_str(),
                        "org.freedesktop.portal.Session",
                    )
                    .await
                    {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            proxy.call::<_, _, ()>("Close", &()),
                        )
                        .await;
                    }
                    *consent.lock().await = ConsentState::Expired;
                }
            }));
            session.eis = Some(eis);
        }
        Ok(session)
    }
    async fn stop(&self, owner: Option<&str>) -> Result<Value> {
        let mut guard = self.session.lock().await;
        if let Some(session) = guard.as_ref()
            && owner.is_some_and(|o| o != session.owner)
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Cannot close another broker session's remote-input grant",
            ));
        }
        if let Some(mut session) = guard.take() {
            session.clipboard_data.lock().await.take();
            if let Some(eis) = session.eis.take() {
                let _ = eis.stop().await;
            }
            let proxy = error(
                Proxy::new(
                    &session.connection,
                    DEST,
                    session.path.as_str(),
                    "org.freedesktop.portal.Session",
                )
                .await,
            )?;
            error(proxy.call::<_, _, ()>("Close", &()).await)?;
            session.armed = false;
        }
        *self.consent.lock().await = ConsentState::Expired;
        Ok(json!({"consent":"expired"}))
    }
    async fn send_eis_input(
        eis: &EisClient,
        ctx: &Context,
        command: &str,
        args: &Value,
    ) -> Result<Value> {
        match command {
            "input.key" => {
                semwright_platform_common::keys::require_no_modifiers(args, "portal")?;
                let raw = args["keysym"]
                    .as_u64()
                    .ok_or_else(|| Error::invalid("keysym required"))?;
                let keysym =
                    u32::try_from(raw).map_err(|_| Error::invalid("keysym exceeds EIS range"))?;
                eis.keysym(keysym).await?;
            }
            "input.type" => {
                eis.type_text_cancellable(arg_str(args, "text")?, ctx.cancellation.clone())
                    .await?;
            }
            "pointer.move" => {
                eis.motion(
                    args["dx"]
                        .as_f64()
                        .ok_or_else(|| Error::invalid("dx required"))?,
                    args["dy"]
                        .as_f64()
                        .ok_or_else(|| Error::invalid("dy required"))?,
                )
                .await?;
            }
            "pointer.click" => {
                let button = match arg_str(args, "button")? {
                    "left" => 272,
                    "right" => 273,
                    "middle" => 274,
                    _ => return Err(Error::invalid("Unknown pointer button")),
                };
                eis.click(button).await?;
            }
            "pointer.scroll" => {
                eis.scroll(
                    args["dx"]
                        .as_f64()
                        .ok_or_else(|| Error::invalid("dx required"))?,
                    args["dy"]
                        .as_f64()
                        .ok_or_else(|| Error::invalid("dy required"))?,
                )
                .await?;
            }
            _ => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Unknown remote-input command",
                ));
            }
        }
        Ok(json!({
            "sent":true,
            "backend_route":"eis",
            "coordinate_space":"relative_logical_delta"
        }))
    }
    async fn notify(&self, ctx: &Context, command: &str, args: &Value) -> Result<Value> {
        let guard = self.session.lock().await;
        let session = guard
            .as_ref()
            .filter(|s| s.owner == ctx.session)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::ConsentRequired,
                    "Run portal.start and approve the desktop consent dialog first",
                )
            })?;
        if session.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::new(
                ErrorCode::ConsentRequired,
                "Portal input session was revoked or closed",
            ));
        }
        ctx.check_cancelled()?;
        if command.starts_with("input.") && session.devices & 1 == 0 {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                "Keyboard was not granted",
            ));
        }
        if command.starts_with("pointer.") && session.devices & 2 == 0 {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                "Pointer was not granted",
            ));
        }
        if let Some(eis) = session.eis.as_ref() {
            if eis.is_closed() {
                return Err(Error::new(
                    ErrorCode::ConsentRequired,
                    "EIS transport was disconnected; start a new portal session",
                ));
            }
            return Self::send_eis_input(eis, ctx, command, args).await;
        }
        let p = self.proxy(REMOTE).await?;
        let path = &session.path;
        let empty = Options::new();
        match command {
            "input.key" => {
                semwright_platform_common::keys::require_no_modifiers(args, "portal")?;
                let key = args["keysym"]
                    .as_u64()
                    .ok_or_else(|| Error::invalid("keysym required"))?
                    as i32;
                error(
                    p.call::<_, _, ()>("NotifyKeyboardKeysym", &(path, &empty, key, 1u32))
                        .await,
                )
                .map_err(Error::uncertain)?;
                error(
                    p.call::<_, _, ()>("NotifyKeyboardKeysym", &(path, &empty, key, 0u32))
                        .await,
                )
                .map_err(Error::uncertain)?;
            }
            "input.type" => {
                let mut batch_started = std::time::Instant::now();
                for (index, character) in arg_str(args, "text")?.chars().enumerate() {
                    ctx.check_cancelled()?;
                    let code = character as u32;
                    let keysym = match character {
                        '\n' => 0xff0d,
                        '\t' => 0xff09,
                        _ if code <= 0xff => code,
                        _ => 0x01000000 | code,
                    } as i32;
                    error(
                        p.call::<_, _, ()>("NotifyKeyboardKeysym", &(path, &empty, keysym, 1u32))
                            .await,
                    )
                    .map_err(Error::uncertain)?;
                    error(
                        p.call::<_, _, ()>("NotifyKeyboardKeysym", &(path, &empty, keysym, 0u32))
                            .await,
                    )
                    .map_err(Error::uncertain)?;
                    if (index + 1) % PORTAL_NOTIFY_TEXT_BATCH_SIZE == 0 {
                        ctx.check_cancelled()?;
                        let elapsed = batch_started.elapsed();
                        if elapsed < PORTAL_NOTIFY_TEXT_BATCH_INTERVAL {
                            tokio::time::sleep(PORTAL_NOTIFY_TEXT_BATCH_INTERVAL - elapsed).await;
                        }
                        ctx.check_cancelled()?;
                        batch_started = std::time::Instant::now();
                    }
                }
            }
            "pointer.move" => error(
                p.call::<_, _, ()>(
                    "NotifyPointerMotion",
                    &(
                        path,
                        &empty,
                        args["dx"]
                            .as_f64()
                            .ok_or_else(|| Error::invalid("dx required"))?,
                        args["dy"]
                            .as_f64()
                            .ok_or_else(|| Error::invalid("dy required"))?,
                    ),
                )
                .await,
            )
            .map_err(Error::uncertain)?,
            "pointer.click" => {
                let button = match arg_str(args, "button")? {
                    "left" => 272i32,
                    "right" => 273,
                    "middle" => 274,
                    _ => return Err(Error::invalid("Unknown pointer button")),
                };
                error(
                    p.call::<_, _, ()>("NotifyPointerButton", &(path, &empty, button, 1u32))
                        .await,
                )
                .map_err(Error::uncertain)?;
                error(
                    p.call::<_, _, ()>("NotifyPointerButton", &(path, &empty, button, 0u32))
                        .await,
                )
                .map_err(Error::uncertain)?;
            }
            "pointer.scroll" => {
                let mut opts = Options::new();
                opts.insert("finish".into(), option(true));
                error(
                    p.call::<_, _, ()>(
                        "NotifyPointerAxis",
                        &(
                            path,
                            opts,
                            args["dx"]
                                .as_f64()
                                .ok_or_else(|| Error::invalid("dx required"))?,
                            args["dy"]
                                .as_f64()
                                .ok_or_else(|| Error::invalid("dy required"))?,
                        ),
                    )
                    .await,
                )
                .map_err(Error::uncertain)?;
            }
            _ => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Unknown remote-input command",
                ));
            }
        }
        Ok(
            json!({"sent":true,"backend_route":"portal_notify","coordinate_space":"relative_logical_delta"}),
        )
    }
    async fn status(&self) -> Value {
        let remote = self.version(REMOTE).await;
        let clipboard_version = self.version(CLIPBOARD).await;
        let guard = self.session.lock().await;
        let active = guard
            .as_ref()
            .is_some_and(|session| !session.closed.load(std::sync::atomic::Ordering::SeqCst));
        let eis = guard
            .as_ref()
            .and_then(|session| session.eis.as_ref())
            .is_some_and(|eis| !eis.is_closed());
        let clipboard_enabled = guard
            .as_ref()
            .is_some_and(|session| active && session.clipboard_enabled);
        let persist_mode = guard.as_ref().map_or(0, |session| session.persist_mode);
        let route = if !active {
            "none"
        } else if eis {
            "eis"
        } else {
            "portal_notify"
        };
        let durable_restore = self.restore_store.status();
        let process_restore = self.transient_restore.lock().await.is_some();
        json!({
            "consent":*self.consent.lock().await,
            "remote_desktop_version":remote,
            "clipboard_version":clipboard_version,
            "restore_token_state":durable_restore,
            "process_restore_token":process_restore,
            "persistent_tokens":matches!(durable_restore, RestoreStatus::Available),
            "session_active":active,
            "persist_mode":persist_mode,
            "clipboard_enabled":clipboard_enabled,
            "eis":if eis { "connected" } else if active { "not_connected" } else { "inactive" },
            "input_route":route
        })
    }
    async fn capture(&self, ctx: &Context) -> Result<Value> {
        let result = self
            .request(
                ctx,
                "org.freedesktop.portal.Screenshot",
                "Screenshot",
                |mut opts| {
                    opts.insert("interactive".into(), option(true));
                    RequestBody::Screenshot(opts)
                },
            )
            .await?;
        let uri = result
            .get("uri")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| String::try_from(v).ok())
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::BackendFailed,
                    "Screenshot portal did not return a URI",
                )
            })?;
        let source = url::Url::parse(&uri)
            .ok()
            .filter(|u| u.scheme() == "file")
            .and_then(|u| u.to_file_path().ok())
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::PermissionDenied,
                    "Only local screenshot file URIs are accepted",
                )
            })?;
        let destination = self
            .artifacts
            .join(format!("capture-{}.png", uuid::Uuid::new_v4().simple()));
        copy_screenshot(&source, &destination)?;
        let cleanup = destination.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(300)).await;
            let _ = tokio::fs::remove_file(cleanup).await;
        });
        Ok(
            json!({"artifact":destination,"expires_in_seconds":300,"mime_type":"image/png","scope":"user_selected_by_portal","coordinate_space":"unknown_until_image_decoded","warning":"The selected capture may include sensitive content; image bytes are never audited"}),
        )
    }
}
impl Portal {
    /// Recognizes text in a portal screenshot and returns it as named elements.
    async fn read_elements(&self, ctx: &Context, args: &Value) -> Result<Value> {
        use semwright_screen_text::{ReadOptions, build_elements, raster::Raster, tesseract};
        let Some(pinned) = self.tesseract.clone() else {
            return Err(Error::unavailable(TESSERACT_NOT_CONFIGURED));
        };
        let options = ReadOptions::from_args(args)?;
        if args.get("ref").is_some() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Capturing a window by reference is not available through the screenshot portal; omit ref and choose the window in the portal dialog",
            ));
        }
        // The bytes on disk must still be the ones the owner pinned.
        pinned.verify()?;
        let program = pinned.executable;
        let keep_image = args
            .get("keep_image")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (path, caller_owned) = match args.get("capture").and_then(Value::as_str) {
            Some(given) => (
                semwright_screen_text::owned_capture_path(
                    &self.artifacts,
                    given,
                    &["capture-", "stream-"],
                )?,
                true,
            ),
            None => {
                let captured = self.capture(ctx).await?;
                let path = captured["artifact"]
                    .as_str()
                    .map(PathBuf::from)
                    .ok_or_else(|| Error::new(ErrorCode::Internal, "Capture path missing"))?;
                (path, false)
            }
        };
        let read_path = path.clone();
        let raster = tokio::task::spawn_blocking(move || Raster::from_png_file(&read_path))
            .await
            .map_err(|_| Error::new(ErrorCode::Internal, "Image decoder stopped unexpectedly"))??;
        let cleanup = |path: PathBuf| async move {
            if !caller_owned && !keep_image {
                let _ = tokio::fs::remove_file(path).await;
            }
        };
        if let Err(error) = ctx.check_cancelled() {
            cleanup(path).await;
            return Err(error);
        }
        let recognition = tokio::select! {
            result = tesseract::recognize(&program, &raster, &options.languages, Duration::from_secs(60)) => result,
            _ = ctx.cancellation.cancelled() => Err(Error::new(ErrorCode::Cancelled, "Text recognition cancelled")),
        };
        let recognition = match recognition {
            Ok(recognition) => recognition,
            Err(error) => {
                cleanup(path).await;
                return Err(error);
            }
        };
        let mut result = build_elements(&recognition, Some(&raster), &options);
        if caller_owned || keep_image {
            result["capture"] = json!({"artifact": path});
        } else {
            cleanup(path).await;
        }
        result["scope"] = json!(if caller_owned {
            "caller_supplied_capture"
        } else {
            "user_selected_by_portal"
        });
        Ok(result)
    }
}

enum RequestBody {
    Options(Options),
    Session(OwnedObjectPath, Options),
    Start(OwnedObjectPath, Options),
    Screenshot(Options),
}
fn copy_screenshot(source: &std::path::Path, destination: &std::path::Path) -> Result<()> {
    use std::io::{Read, Write};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)?;
    let metadata = file.metadata()?;
    // SAFETY: getuid has no pointer arguments or other preconditions.
    if !metadata.is_file()
        || metadata.uid() != semwright_protocol::current_uid()
        || metadata.len() > 33_554_432
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Unsafe screenshot artifact",
        ));
    }
    let mut signature = [0u8; 8];
    file.read_exact(&mut signature)?;
    if signature != *b"\x89PNG\r\n\x1a\n" {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "This artifact path accepts PNG screenshots only",
        ));
    }
    let mut output = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(destination)?;
    output.write_all(&signature)?;
    let copied = std::io::copy(&mut file.take(33_554_432), &mut output)?;
    if copied + 8 > 33_554_432 {
        let _ = std::fs::remove_file(destination);
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Screenshot grew beyond budget",
        ));
    }
    output.sync_all()?;
    Ok(())
}
#[async_trait]
impl Backend for Portal {
    fn name(&self) -> &'static str {
        "portal"
    }
    fn supports(&self, c: &str) -> bool {
        matches!(
            c,
            "portal.start"
                | "portal.stop"
                | "portal.status"
                | "portal.restore.clear"
                | "clipboard.read"
                | "clipboard.write"
                | "input.key"
                | "input.type"
                | "pointer.move"
                | "pointer.click"
                | "pointer.scroll"
                | "screen.capture"
                | "screen.read_elements"
                | "screen.stream_info"
                | "screen.stream.start"
                | "screen.stream.capture"
                | "screen.stream.stop"
        )
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        if !self.supports(command) {
            return None;
        }
        Some(
            match command {
                "screen.capture" => "screen.capture",
                "screen.read_elements" => "screen.read_elements",
                "clipboard.read" | "clipboard.write" => "clipboard.portal",
                "screen.stream_info"
                | "screen.stream.start"
                | "screen.stream.capture"
                | "screen.stream.stop" => "screen.stream",
                "portal.status" | "portal.stop" | "portal.restore.clear" => "portal.status",
                _ => "input.consented",
            }
            .into(),
        )
    }
    async fn probe(&self) -> Vec<Feature> {
        let remote = self.version(REMOTE).await;
        let screenshot = self.version("org.freedesktop.portal.Screenshot").await;
        let clipboard_version = self.version(CLIPBOARD).await;
        let screencast = self.version(SCREENCAST).await;
        vec![
            Feature {
                backend: self.name().into(),
                capability: "input.consented".into(),
                status: if remote > 0 {
                    CapabilityStatus::SupportedWithConsent
                } else {
                    CapabilityStatus::Unavailable
                },
                reason: format!(
                    "RemoteDesktop interface version {remote}; input requires a live owner-consented session and version 2 can negotiate EIS"
                ),
                remediation:
                    "Install a matching portal backend and explicitly approve portal.start".into(),
            },
            Feature {
                backend: self.name().into(),
                capability: "screen.capture".into(),
                status: if screenshot > 0 {
                    CapabilityStatus::SupportedWithConsent
                } else {
                    CapabilityStatus::Unavailable
                },
                reason: format!(
                    "Screenshot portal version {screenshot}; distinct from RemoteDesktop availability"
                ),
                remediation: "A user-facing screenshot chooser is required".into(),
            },
            Feature {
                backend: self.name().into(),
                capability: "screen.read_elements".into(),
                status: match (screenshot > 0, &self.tesseract) {
                    (true, Some(_)) => CapabilityStatus::SupportedWithConsent,
                    _ => CapabilityStatus::Unavailable,
                },
                reason: if self.tesseract.is_none() {
                    TESSERACT_NOT_CONFIGURED.into()
                } else {
                    format!(
                        "Tesseract recognizes text in screenshot portal captures (portal version {screenshot}); results are inferred from pixels"
                    )
                },
                remediation:
                    "Install the tesseract-ocr package (plus language data for non-English text) and set text_recognition.tesseract executable and sha256 in daemon.toml"
                        .into(),
            },
            Feature {
                backend: self.name().into(),
                capability: "screen.stream".into(),
                status: if screencast > 0 {
                    CapabilityStatus::SupportedWithConsent
                } else {
                    CapabilityStatus::Unavailable
                },
                reason: format!(
                    "ScreenCast interface version {screencast}; pixel frames are decoded through the portal-restricted PipeWire remote"
                ),
                remediation:
                    "Install a ScreenCast-capable portal backend and approve screen.stream.start"
                        .into(),
            },
            Feature {
                backend: self.name().into(),
                capability: "clipboard.portal".into(),
                status: if remote >= 2 && clipboard_version > 0 {
                    CapabilityStatus::SupportedWithConsent
                } else {
                    CapabilityStatus::Unavailable
                },
                reason: if clipboard_version == 0 {
                    "Clipboard portal interface is unavailable".into()
                } else if remote < 2 {
                    "RemoteDesktop portal version 2 is required for clipboard integration".into()
                } else {
                    format!(
                        "Clipboard portal version {clipboard_version}; use an owner-consented RemoteDesktop session"
                    )
                },
                remediation:
                    "Use portal.start with clipboard=true and grant clipboard.read/clipboard.write separately in Semwright policy"
                        .into(),
            },
            Feature {
                backend: self.name().into(),
                capability: "portal.status".into(),
                status: CapabilityStatus::Supported,
                reason:
                    "Diagnostic/session-stop operations do not imply pixel-stream or input support"
                        .into(),
                remediation: String::new(),
            },
        ]
    }
    async fn execute(&self, ctx: &Context, c: &str, args: &Value) -> Result<Value> {
        match c {
            "portal.start" => self.start(ctx, args).await,
            "portal.stop" => self.stop(Some(&ctx.session)).await,
            "portal.status" => Ok(self.status().await),
            "portal.restore.clear" => self.clear_restore().await,
            "clipboard.read" => self.clipboard_read(ctx, args).await,
            "clipboard.write" => self.clipboard_write(ctx, args).await,
            "screen.capture" => self.capture(ctx).await,
            "screen.read_elements" => self.read_elements(ctx, args).await,
            "screen.stream_info" => Ok(self.screencast_info(&ctx.session).await),
            "screen.stream.start" => self.start_screencast(ctx, args).await,
            "screen.stream.capture" => self.capture_screencast_frame(ctx, args).await,
            "screen.stream.stop" => self.stop_screencast(Some(&ctx.session)).await,
            c if c.starts_with("input.") || c.starts_with("pointer.") => {
                self.notify(ctx, c, args).await
            }
            _ => Err(Error::new(ErrorCode::Unsupported, "Unknown portal command")),
        }
    }
    async fn shutdown(&self) -> Result<()> {
        self.stop_screencast(None).await?;
        self.stop(None).await.map(|_| ())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    include!("portal_fixture_tests.rs");

    fn fake_tesseract(dir: &std::path::Path) -> (PathBuf, String) {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("tesseract");
        let bytes = b"\x7fELF fixture bytes, never executed";
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (
            std::fs::canonicalize(&path).unwrap(),
            hex::encode(Sha256::digest(bytes)),
        )
    }
    fn pinned(executable: PathBuf, sha256: String) -> semwright_platform_common::Application {
        semwright_platform_common::Application {
            executable,
            sha256,
            args: vec![],
            cwd: None,
            chromium_accessibility: false,
        }
    }
    #[test]
    fn tesseract_is_used_only_when_the_owner_pins_it() {
        let root = tempfile::tempdir().unwrap();
        let portal = Portal::new(root.path().join("a"), root.path().join("s")).unwrap();
        assert!(
            portal.tesseract.is_none(),
            "no PATH discovery without configuration"
        );
        let (path, digest) = fake_tesseract(root.path());
        let portal = Portal::new(root.path().join("a"), root.path().join("s"))
            .unwrap()
            .with_tesseract(Some(pinned(path.clone(), digest.clone())))
            .unwrap();
        portal.tesseract.as_ref().unwrap().verify().unwrap();
        // Changed bytes after start-up fail the per-run check.
        std::fs::write(&path, b"\x7fELF replaced").unwrap();
        assert!(portal.tesseract.as_ref().unwrap().verify().is_err());
    }
    #[test]
    fn tesseract_pin_rejects_wrong_digest_extra_arguments_and_non_canonical_paths() {
        let root = tempfile::tempdir().unwrap();
        let (path, digest) = fake_tesseract(root.path());
        let new = || Portal::new(root.path().join("a"), root.path().join("s")).unwrap();
        assert!(
            new()
                .with_tesseract(Some(pinned(path.clone(), "0".repeat(64))))
                .is_err()
        );
        let mut with_args = pinned(path.clone(), digest.clone());
        with_args.args = vec!["--psm".into()];
        assert!(new().with_tesseract(Some(with_args)).is_err());
        let mut with_switch = pinned(path.clone(), digest.clone());
        with_switch.chromium_accessibility = true;
        assert!(new().with_tesseract(Some(with_switch)).is_err());
        let indirect = root.path().join("a").join("..").join("tesseract");
        assert!(
            new()
                .with_tesseract(Some(pinned(indirect, digest)))
                .is_err()
        );
    }
    #[tokio::test]
    async fn read_elements_without_a_pinned_tesseract_is_unavailable() {
        let root = tempfile::tempdir().unwrap();
        let portal = Portal::new(root.path().join("a"), root.path().join("s")).unwrap();
        let error = portal
            .read_elements(
                &Context {
                    session: "s".into(),
                    request_id: "r".into(),
                    cancellation: Default::default(),
                },
                &json!({}),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.message.contains("text_recognition.tesseract"));
    }
    #[test]
    fn consent_cannot_be_skipped() {
        assert!(transition(ConsentState::NotRequested, "grant").is_err());
    }
    #[test]
    fn consent_lifecycle() {
        let a = transition(ConsentState::NotRequested, "request").unwrap();
        let b = transition(a, "grant").unwrap();
        assert_eq!(transition(b, "close").unwrap(), ConsentState::Expired);
    }
    #[test]
    fn denial_can_be_requested_again() {
        assert_eq!(
            transition(ConsentState::Denied, "request").unwrap(),
            ConsentState::Pending
        );
    }
    #[test]
    fn portal_start_options_default_to_ephemeral_without_clipboard() {
        assert_eq!(Portal::start_options(&json!({})).unwrap(), (0, false));
        assert_eq!(
            Portal::start_options(&json!({"persist_mode":2,"clipboard":true})).unwrap(),
            (2, true)
        );
        assert!(Portal::start_options(&json!({"persist_mode":3})).is_err());
    }
    #[test]
    fn screenshot_rejects_non_png() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("not-image");
        std::fs::write(&source, b"not a screenshot").unwrap();
        assert!(copy_screenshot(&source, &dir.path().join("out")).is_err());
    }

    #[test]
    fn screencast_streams_prefer_pipewire_serial_and_keep_mapping_metadata() {
        let mut properties = Options::new();
        properties.insert("pipewire-serial".into(), option(9001u64));
        properties.insert("mapping_id".into(), option("display-1".to_owned()));
        properties.insert("source_type".into(), option(1u32));
        properties.insert("position".into(), option((10i32, 20i32)));
        properties.insert("size".into(), option((1920i32, 1080i32)));
        let mut results = Options::new();
        results.insert("streams".into(), option(vec![(77u32, properties)]));
        let streams = parse_screencast_streams(&results).unwrap();
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].target, StreamTarget::Serial(9001));
        assert_eq!(streams[0].mapping_id.as_deref(), Some("display-1"));
        assert_eq!(streams[0].source_type, Some(1));
        assert_eq!(streams[0].position, Some((10, 20)));
        assert_eq!(streams[0].logical_size, Some((1920, 1080)));
        assert!(streams[0].target.stable_identity());
    }

    #[test]
    fn screencast_streams_fall_back_to_legacy_node_and_reject_empty_lists() {
        let mut results = Options::new();
        results.insert("streams".into(), option(vec![(42u32, Options::new())]));
        let streams = parse_screencast_streams(&results).unwrap();
        assert_eq!(streams[0].target, StreamTarget::LegacyNode(42));
        assert!(!streams[0].target.stable_identity());

        let mut empty = Options::new();
        empty.insert("streams".into(), option(Vec::<(u32, Options)>::new()));
        assert!(parse_screencast_streams(&empty).is_err());
    }
}
