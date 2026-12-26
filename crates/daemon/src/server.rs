//! Peer-authenticated local IPC, resumable bounded sessions and request cancellation.
use crate::approval_dialog::APPROVAL_TIMEOUT;
use crate::client_questions::ClientQuestions;
use crate::safety::{Safety, waits_for_person};
use semwright_core::Broker;
use semwright_protocol::{ClientMessage, ServerMessage, read_frame, write_frame};
#[cfg(unix)]
use semwright_protocol::{current_uid, private_directory};
use semwright_types::*;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
};
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Semaphore, mpsc},
    task::JoinSet,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
struct Active {
    token: CancellationToken,
    connection: String,
}
/// Request IDs remembered per session. Only the newest are kept: a long chat never runs out.
const SEEN_REQUESTS: usize = 4_096;
struct Session {
    /// When its client was last heard of.
    touched: Instant,
    /// When its client last asked for something. Being there is not a request.
    worked: Instant,
    seen: BTreeSet<String>,
    /// The entries of `seen`, oldest first.
    order: VecDeque<String>,
    active: BTreeMap<String, Active>,
    /// Live IPC connections attached to this session. A connected client is never evicted.
    connections: usize,
    /// Its client said that it ends and does not come back.
    left: bool,
}
impl Session {
    fn new() -> Self {
        Self {
            touched: Instant::now(),
            worked: Instant::now(),
            seen: BTreeSet::new(),
            order: VecDeque::new(),
            active: BTreeMap::new(),
            connections: 0,
            left: false,
        }
    }
}

/// Sessions retained by default; owners may choose a value within the bounds below.
pub const DEFAULT_MAX_SESSIONS: usize = 32;
pub const MIN_MAX_SESSIONS: usize = 4;
pub const MAX_MAX_SESSIONS: usize = 128;
/// Longest life of one request: a question that waits its full time for the owner, and then a
/// command that runs for the longest time a command may declare.
const REQUEST_LIFETIME: Duration = Duration::from_secs(APPROVAL_TIMEOUT.as_secs() + 330);
/// A client that waits for an answer sends nothing meanwhile, so its connection outlives the
/// request it waits for.
const CONNECTION_IDLE_EXPIRY: Duration = Duration::from_secs(REQUEST_LIFETIME.as_secs() + 30);
/// A session whose client has gone without a word. `semwright-mcp` calls in every ten minutes while
/// it runs, so a quiet chat keeps its session and the applications open in it, and says so when it
/// ends.
const SESSION_IDLE_EXPIRY: Duration = Duration::from_secs(1800);
/// How often the broker looks for sessions to end. A much longer gap means the computer slept.
const SESSION_CHECK: Duration = Duration::from_secs(60);

/// Session-scoped broker state the IPC layer must consult before forgetting a session.
trait SessionOwner {
    fn has_live_jobs(&self, session: &str) -> bool;
    /// Whether ending the session closes an application, with whatever is not saved in it.
    fn has_open_application(&self, session: &str) -> bool;
    fn revoke(&self, session: &str);
    /// The person stopped the work, but the client is still there: its applications stay open.
    fn stop(&self, session: &str);
    /// The same for applications that are still working although their session is over.
    fn stop_ending(&self);
    /// End the unattended run, which belongs to no session.
    fn end_run(&self);
    /// The task is over, its client is not: what the owner allowed for the task ends.
    fn end_task(&self, session: &str);
}
impl SessionOwner for Broker {
    fn has_live_jobs(&self, session: &str) -> bool {
        self.session_has_live_jobs(session)
    }
    fn has_open_application(&self, session: &str) -> bool {
        self.session_has_open_application(session)
    }
    fn revoke(&self, session: &str) {
        self.revoke_session(session);
    }
    fn stop(&self, session: &str) {
        self.stop_session(session);
    }
    fn stop_ending(&self) {
        self.stop_ending_applications();
    }
    fn end_run(&self) {
        if let Err(error) = self.end_unattended_run() {
            tracing::warn!(code = ?error.code, "the unattended run could not be ended");
        }
    }
    fn end_task(&self, session: &str) {
        self.end_session_task(session);
    }
}

/// Counts only: tickets are bearer capabilities and never appear in logs or errors.
#[derive(Debug, Default, PartialEq, Eq)]
struct SessionUsage {
    connected: usize,
    running: usize,
    idle: usize,
}

struct Sessions {
    entries: Mutex<BTreeMap<String, Session>>,
    limit: usize,
    idle_expiry: Duration,
    checked: Mutex<Instant>,
}
impl Default for Sessions {
    fn default() -> Self {
        Self::with_limit(DEFAULT_MAX_SESSIONS)
    }
}
impl Sessions {
    fn with_limit(limit: usize) -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
            limit: limit.clamp(MIN_MAX_SESSIONS, MAX_MAX_SESSIONS),
            idle_expiry: SESSION_IDLE_EXPIRY,
            checked: Mutex::new(Instant::now()),
        }
    }
    /// Disconnected, with no in-flight request and no unfinished job. Revoking such a
    /// session cannot cancel work or strand an uncertain outcome; its client can only
    /// lose refs and grants, and resumes with an explicit StaleReference.
    fn idle(id: &str, session: &Session, owner: &dyn SessionOwner) -> bool {
        session.connections == 0 && session.active.is_empty() && !owner.has_live_jobs(id)
    }
    fn usage(entries: &BTreeMap<String, Session>, owner: &dyn SessionOwner) -> SessionUsage {
        let mut usage = SessionUsage::default();
        for (id, session) in entries {
            if session.connections > 0 {
                usage.connected += 1;
            } else if Self::idle(id, session, owner) {
                usage.idle += 1;
            } else {
                usage.running += 1;
            }
        }
        usage
    }
    /// Forget the sessions whose client has gone, except `returning`, whose client is here now.
    fn expire(
        &self,
        entries: &mut BTreeMap<String, Session>,
        returning: Option<&String>,
        owner: &dyn SessionOwner,
    ) {
        if let Ok(mut checked) = self.checked.lock() {
            // On some systems the clock runs while the computer sleeps. No client could call in
            // during that time, so it does not count against any of them.
            let asleep = checked.elapsed().saturating_sub(SESSION_CHECK * 2);
            if !asleep.is_zero() {
                for session in entries.values_mut() {
                    session.touched = (session.touched + asleep).min(Instant::now());
                }
            }
            *checked = Instant::now();
        }
        let expired: Vec<_> = entries
            .iter()
            .filter(|(id, s)| {
                (s.left || s.touched.elapsed() > self.idle_expiry)
                    && Self::idle(id, s, owner)
                    && Some(*id) != returning
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            entries.remove(&id);
            owner.revoke(&id);
        }
        for (id, session) in entries.iter_mut() {
            if session.worked.elapsed() > self.idle_expiry && Self::idle(id, session, owner) {
                owner.end_task(id);
                session.worked = Instant::now();
            }
        }
    }
    /// The periodic check: without it the applications of the last client would stay open until
    /// another one connects.
    fn check(&self, owner: &dyn SessionOwner) {
        if let Ok(mut entries) = self.entries.lock() {
            self.expire(&mut entries, None, owner);
        }
    }
    fn handshake(&self, ticket: Option<String>, owner: &dyn SessionOwner) -> Result<String> {
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Session store lock poisoned"))?;
        self.expire(&mut entries, ticket.as_ref(), owner);
        if let Some(ticket) = ticket {
            valid_id(&ticket)?;
            let session=entries.get_mut(&ticket).ok_or_else(||Error::new(ErrorCode::StaleReference,"Broker session expired or belongs to an earlier broker process; reconnect with a fresh session"))?;
            session.touched = Instant::now();
            session.connections += 1;
            session.left = false;
            return Ok(ticket);
        }
        if entries.len() >= self.limit {
            // Under pressure, admit the new client by forgetting the least recently used
            // idle session instead of waiting for the expiry above. Never one with an open
            // application: its client may only be quiet, and unsaved work would go with it.
            let reclaim = entries
                .iter()
                .filter(|(id, s)| Self::idle(id, s, owner) && !owner.has_open_application(id))
                .min_by_key(|(_, s)| s.touched)
                .map(|(id, _)| id.clone());
            match reclaim {
                Some(id) => {
                    let usage = Self::usage(&entries, owner);
                    entries.remove(&id);
                    owner.revoke(&id);
                    tracing::info!(
                        limit = self.limit,
                        connected = usage.connected,
                        running = usage.running,
                        idle = usage.idle,
                        "reclaimed the least recently used idle broker session"
                    );
                }
                None => {
                    let usage = Self::usage(&entries, owner);
                    tracing::warn!(
                        limit = self.limit,
                        connected = usage.connected,
                        running = usage.running,
                        idle = usage.idle,
                        "rejected a new broker session: every session is connected, has unfinished work or keeps an application open"
                    );
                    return Err(Error::new(
                        ErrorCode::ResourceExhausted,
                        format!(
                            "Broker session limit reached: {} sessions have a connected client, {} have unfinished work and {} keep an application open (limit {}). Close Semwright clients you no longer use, let running work finish, or raise max_sessions in the broker configuration (at most {MAX_MAX_SESSIONS})",
                            usage.connected, usage.running, usage.idle, self.limit
                        ),
                    ));
                }
            }
        }
        let id = unique_id();
        let mut session = Session::new();
        session.connections = 1;
        entries.insert(id.clone(), session);
        Ok(id)
    }
    fn detach(&self, session: &str) {
        if let Ok(mut entries) = self.entries.lock()
            && let Some(state) = entries.get_mut(session)
        {
            state.connections = state.connections.saturating_sub(1);
            state.touched = Instant::now();
        }
    }
    /// Its client does not come back. The next check ends the session, once nothing runs in it.
    fn leave(&self, session: &str) {
        if let Ok(mut entries) = self.entries.lock()
            && let Some(state) = entries.get_mut(session)
        {
            state.left = true;
        }
    }
    fn start(
        &self,
        session: &str,
        id: &str,
        connection: &str,
        token: CancellationToken,
    ) -> Result<()> {
        valid_id(id)?;
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Session lock poisoned"))?;
        let state = entries
            .get_mut(session)
            .ok_or_else(|| Error::new(ErrorCode::StaleReference, "Session is no longer active"))?;
        if state.seen.contains(id) || state.active.contains_key(id) {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Request id was already used in this session; replaying mutations is forbidden",
            ));
        }
        if state.active.len() >= 16 {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Session already has too many requests in flight",
            ));
        }
        state.touched = Instant::now();
        state.worked = Instant::now();
        if state.order.len() >= SEEN_REQUESTS
            && let Some(oldest) = state.order.pop_front()
        {
            state.seen.remove(&oldest);
        }
        state.order.push_back(id.into());
        state.seen.insert(id.into());
        state.active.insert(
            id.into(),
            Active {
                token,
                connection: connection.into(),
            },
        );
        Ok(())
    }
    fn finish(&self, session: &str, id: &str) {
        if let Ok(mut entries) = self.entries.lock()
            && let Some(state) = entries.get_mut(session)
        {
            state.active.remove(id);
            state.touched = Instant::now();
            state.worked = Instant::now();
        }
    }
    fn cancel(&self, session: &str, id: &str) {
        if let Ok(entries) = self.entries.lock()
            && let Some(active) = entries.get(session).and_then(|state| state.active.get(id))
        {
            active.token.cancel();
        }
    }
    fn disconnect(&self, session: &str, connection: &str) {
        if let Ok(entries) = self.entries.lock()
            && let Some(state) = entries.get(session)
        {
            for active in state.active.values().filter(|a| a.connection == connection) {
                active.token.cancel();
            }
        }
    }
    fn ids(&self) -> Vec<String> {
        self.entries
            .lock()
            .map(|entries| entries.keys().cloned().collect())
            .unwrap_or_default()
    }
    fn cancel_all(&self) {
        if let Ok(entries) = self.entries.lock() {
            for session in entries.values() {
                for active in session.active.values() {
                    active.token.cancel();
                }
            }
        }
    }
}
fn valid_id(id: &str) -> Result<()> {
    if id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(Error::invalid(
            "Request and session ids must contain 32 lowercase hexadecimal characters",
        ))
    }
}
struct Running {
    sessions: Arc<Sessions>,
    session: String,
    id: String,
}
impl Drop for Running {
    fn drop(&mut self) {
        self.sessions.finish(&self.session, &self.id);
    }
}
/// Holds one connection's claim on its session for exactly the connection's lifetime.
struct Attachment {
    sessions: Arc<Sessions>,
    session: String,
}
impl Drop for Attachment {
    fn drop(&mut self) {
        self.sessions.detach(&self.session);
    }
}
#[cfg(unix)]
struct SocketFile {
    path: PathBuf,
    inode: u64,
}
#[cfg(unix)]
impl Drop for SocketFile {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.ino() == self.inode && m.uid() == current_uid())
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
async fn connection<S>(
    mut stream: S,
    broker: Arc<Broker>,
    sessions: Arc<Sessions>,
    stop: CancellationToken,
    jobs: TaskTracker,
    questions: Option<Arc<ClientQuestions>>,
    safety: Option<Arc<Safety>>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let message = tokio::time::timeout(
        Duration::from_secs(5),
        read_frame::<_, ClientMessage>(&mut stream),
    )
    .await
    .map_err(|_| Error::new(ErrorCode::Timeout, "Broker handshake timed out"))??;
    let session = match message {
        ClientMessage::Hello {
            version: PROTOCOL_VERSION,
            session,
        } => match sessions.handshake(session, broker.as_ref()) {
            Ok(s) => s,
            Err(error) => {
                write_frame(&mut stream, &ServerMessage::Error { error }).await?;
                return Ok(());
            }
        },
        _ => {
            write_frame(
                &mut stream,
                &ServerMessage::Error {
                    error: Error::new(
                        ErrorCode::ProtocolMismatch,
                        "A compatible Hello frame must be first",
                    ),
                },
            )
            .await?;
            return Ok(());
        }
    };
    let attachment = Attachment {
        sessions: sessions.clone(),
        session: session.clone(),
    };
    write_frame(
        &mut stream,
        &ServerMessage::Welcome {
            version: PROTOCOL_VERSION,
            session: session.clone(),
            approval_questions: questions.is_some(),
        },
    )
    .await?;
    let id = unique_id();
    let local_stop = stop.child_token();
    let (mut read, mut write) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::channel::<ServerMessage>(32);
    let writer_stop = local_stop.clone();
    let writer = tokio::spawn(async move {
        loop {
            let message =
                tokio::select! {_ = writer_stop.cancelled()=>break,message=rx.recv()=>message};
            let Some(message) = message else { break };
            if !matches!(
                tokio::time::timeout(Duration::from_secs(10), write_frame(&mut write, &message))
                    .await,
                Ok(Ok(()))
            ) {
                writer_stop.cancel();
                break;
            }
        }
    });
    let mut subscription = None;
    let permits = Arc::new(Semaphore::new(8));
    // Set only by this connection's own AcceptApprovalQuestions, and only when the broker offers it.
    let mut answering: Option<Arc<ClientQuestions>> = None;
    let mut left = false;
    loop {
        let message = tokio::select! {_ = local_stop.cancelled()=>break,message=tokio::time::timeout(CONNECTION_IDLE_EXPIRY,read_frame::<_,ClientMessage>(&mut read))=>match message{Ok(Ok(message))=>message,_=>break}};
        match message {
            ClientMessage::Execute {
                id: request_id,
                request,
            } => {
                let permit = match permits.clone().try_acquire_owned() {
                    Ok(permit) => permit,
                    Err(_) => {
                        let envelope = Envelope::finish(
                            request_id,
                            request.command,
                            "core".into(),
                            Duration::ZERO,
                            request.dry_run,
                            Err(Error::new(
                                ErrorCode::ResourceExhausted,
                                "Eight in-flight requests per connection are allowed",
                            )),
                        );
                        if tx
                            .send(ServerMessage::Result {
                                envelope: Box::new(envelope),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                };
                let token = local_stop.child_token();
                if let Err(error) = sessions.start(&session, &request_id, &id, token.clone()) {
                    let envelope = Envelope::finish(
                        request_id,
                        request.command,
                        "core".into(),
                        Duration::ZERO,
                        request.dry_run,
                        Err(error),
                    );
                    if tx
                        .send(ServerMessage::Result {
                            envelope: Box::new(envelope),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                    continue;
                }
                let running = Running {
                    sessions: sessions.clone(),
                    session: session.clone(),
                    id: request_id.clone(),
                };
                let route = match &answering {
                    Some(questions) => questions.route(&session, &request_id, &id, tx.clone()).ok(),
                    None => None,
                };
                let broker = broker.clone();
                let session = session.clone();
                let tx = tx.clone();
                // Desktop-control requests wait while the person is using the computer or
                // has paused agent work from the tray.
                let hold = safety
                    .as_ref()
                    .filter(|_| !request.dry_run)
                    .filter(|_| {
                        broker.describe(&request.command).is_ok_and(|descriptor| {
                            waits_for_person(&request.command, descriptor.risk)
                        })
                    })
                    .cloned();
                let counted = safety.as_ref().map(|safety| safety.running());
                jobs.spawn(async move{let _permit=permit;let _running=running;let _route=route;let _counted=counted;
                    let deadline=token.clone();
                    let envelope=tokio::select!{
                        result=async {
                            if let Some(safety) = &hold
                                && let Err(error) = safety.wait_until_clear(&token).await
                            {
                                return Envelope::finish(request_id.clone(), request.command.clone(), "core".into(), Duration::ZERO, request.dry_run, Err(error));
                            }
                            broker.execute(session,request_id.clone(),request.clone(),token).await
                        }=>result,
                        _=tokio::time::sleep(REQUEST_LIFETIME)=>{deadline.cancel();Envelope::finish(request_id,request.command,"core".into(),REQUEST_LIFETIME,request.dry_run,Err(Error::new(ErrorCode::Timeout,"Broker request exceeded its longest lifetime").uncertain()))},
                    };
                    let _=tokio::time::timeout(Duration::from_secs(5),tx.send(ServerMessage::Result{envelope:Box::new(envelope)})).await;
                });
            }
            ClientMessage::Cancel { id: request_id } => {
                if valid_id(&request_id).is_ok() {
                    sessions.cancel(&session, &request_id);
                }
            }
            ClientMessage::AcceptApprovalQuestions {} => {
                answering = questions.clone();
            }
            ClientMessage::ApprovalAnswer { question, decision } => {
                if let Some(questions) = &answering {
                    questions.answer(&id, &question, decision);
                }
            }
            ClientMessage::Leave {} => {
                left = true;
                break;
            }
            ClientMessage::Ping {} => {
                if tx.send(ServerMessage::Pong).await.is_err() {
                    break;
                }
            }
            ClientMessage::Subscribe { after } => {
                if let Some(old) = subscription.take() {
                    let old: tokio::task::JoinHandle<()> = old;
                    old.abort();
                }
                // Subscribe before replay so events produced during replay are not lost; dedupe by sequence.
                let mut receiver = broker.subscribe();
                let replay = match broker.replay_for(&session, after) {
                    Ok(replay) => replay,
                    Err(error) => {
                        if tx.send(ServerMessage::Error { error }).await.is_err() {
                            break;
                        }
                        continue;
                    }
                };
                let tx = tx.clone();
                let cancel = local_stop.clone();
                let event_session = session.clone();
                subscription = Some(tokio::spawn(async move {
                    let mut last = after;
                    for event in replay {
                        last = event.sequence;
                        if tx
                            .send(ServerMessage::Event {
                                sequence: event.sequence,
                                event: event.event,
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    loop {
                        let result = tokio::select! {_ = cancel.cancelled()=>return,result=receiver.recv()=>result};
                        match result {
                            Ok(event)
                                if event.sequence > last
                                    && event
                                        .audience
                                        .as_deref()
                                        .is_none_or(|audience| audience == event_session) =>
                            {
                                last = event.sequence;
                                if tx
                                    .send(ServerMessage::Event {
                                        sequence: event.sequence,
                                        event: event.event,
                                    })
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            Ok(_) => (),
                            Err(_) => {
                                let _ = tx
                                    .send(ServerMessage::Error {
                                        error: Error::new(
                                            ErrorCode::Conflict,
                                            "Event subscriber lagged; re-snapshot and resubscribe",
                                        ),
                                    })
                                    .await;
                                return;
                            }
                        }
                    }
                }));
            }
            ClientMessage::Hello { .. } => {
                let _ = tx
                    .send(ServerMessage::Error {
                        error: Error::new(
                            ErrorCode::ProtocolMismatch,
                            "Hello cannot be repeated on an established connection",
                        ),
                    })
                    .await;
                break;
            }
        }
    }
    sessions.disconnect(&session, &id);
    local_stop.cancel();
    if let Some(task) = subscription {
        task.abort();
    }
    if left {
        sessions.leave(&session);
        drop(attachment);
        sessions.check(broker.as_ref());
    }
    drop(tx);
    let _ = writer.await;
    Ok(())
}

/// Serve with the default session limit and no client-answered approval questions.
pub async fn serve(path: &Path, broker: Arc<Broker>, stop: CancellationToken) -> Result<()> {
    serve_with_options(path, broker, None, stop, DEFAULT_MAX_SESSIONS).await
}

/// Serve with the default session limit; when `questions` is set, clients may answer
/// ordinary approval questions.
pub async fn serve_with_questions(
    path: &Path,
    broker: Arc<Broker>,
    questions: Option<Arc<ClientQuestions>>,
    stop: CancellationToken,
) -> Result<()> {
    serve_with_options(path, broker, questions, stop, DEFAULT_MAX_SESSIONS).await
}

/// Serve with an owner-chosen session limit and no client-answered approval questions.
pub async fn serve_with_limit(
    path: &Path,
    broker: Arc<Broker>,
    stop: CancellationToken,
    max_sessions: usize,
) -> Result<()> {
    serve_with_options(path, broker, None, stop, max_sessions).await
}

/// Serve the broker; when `questions` is set, clients may answer ordinary approval questions.
pub async fn serve_with_options(
    path: &Path,
    broker: Arc<Broker>,
    questions: Option<Arc<ClientQuestions>>,
    stop: CancellationToken,
    max_sessions: usize,
) -> Result<()> {
    serve_with_safety(path, broker, questions, None, stop, max_sessions).await
}

/// Let the person's desktop stop end the unattended run, cancel every request and revoke every
/// session's grants. Applications stay open: their sessions go on. The run ends first, so nothing
/// starts under it while the rest is undone.
fn register_stop<O: SessionOwner + Send + Sync + 'static>(
    safety: &Safety,
    sessions: &Arc<Sessions>,
    owner: &Arc<O>,
) {
    let sessions = sessions.clone();
    let owner = Arc::downgrade(owner);
    safety.on_stop(move || {
        let owner = owner.upgrade();
        if let Some(owner) = &owner {
            owner.end_run();
        }
        sessions.cancel_all();
        if let Some(owner) = owner {
            for session in sessions.ids() {
                owner.stop(&session);
            }
            // Last, so it also finds the applications of a session that ends meanwhile.
            owner.stop_ending();
        }
    });
}

/// Serve the broker. With `safety`, desktop-control requests wait while the person is using
/// the computer or has paused agent work, and the person's stop cancels and revokes all work.
#[cfg(unix)]
pub async fn serve_with_safety(
    path: &Path,
    broker: Arc<Broker>,
    questions: Option<Arc<ClientQuestions>>,
    safety: Option<Arc<Safety>>,
    stop: CancellationToken,
    max_sessions: usize,
) -> Result<()> {
    use semwright_platform_services::validate_peer;
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("Broker socket requires an absolute parent directory"))?;
    private_directory(parent)?;
    if !path.is_absolute() {
        return Err(Error::invalid("Socket path must be absolute"));
    }
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Socket path already exists. Never replace it blindly; inspect its owner before removing a stale socket",
        ));
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let _socket = SocketFile {
        path: path.into(),
        inode: std::fs::symlink_metadata(path)?.ino(),
    };
    let sessions = Arc::new(Sessions::with_limit(max_sessions));
    if let Some(safety) = &safety {
        register_stop(safety, &sessions, &broker);
    }
    let connections = Arc::new(Semaphore::new(64));
    let jobs = TaskTracker::new();
    let mut handlers = JoinSet::new();
    let mut accept_errors = AcceptErrors::default();
    let mut check = tokio::time::interval(SESSION_CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _=stop.cancelled()=>break,
            _=check.tick()=>sessions.check(&*broker),
            joined=handlers.join_next(),if !handlers.is_empty()=>{let _=joined;},
            accepted=listener.accept()=>{
                let stream = match accepted {
                    Ok((stream, _)) => { accept_errors.success(); stream }
                    Err(error) => { accept_errors.failure(error, &stop).await?; continue; }
                };
                if validate_peer(&stream).is_err(){continue;}
                let Ok(permit)=connections.clone().try_acquire_owned()else{continue};
                let broker=broker.clone();let sessions=sessions.clone();let stop=stop.clone();let jobs=jobs.clone();let questions=questions.clone();let safety=safety.clone();
                handlers.spawn(async move{let _permit=permit;let _=connection(stream,broker,sessions,stop,jobs,questions,safety).await;});
            },
        }
    }
    finish_server(sessions, handlers, jobs, broker).await
}

#[cfg(target_os = "windows")]
pub struct WindowsEndpointReservation {
    path: std::path::PathBuf,
    listener: tokio::net::windows::named_pipe::NamedPipeServer,
}

#[cfg(target_os = "windows")]
pub fn reserve_windows_endpoint(path: &Path) -> Result<WindowsEndpointReservation> {
    Ok(WindowsEndpointReservation {
        path: path.to_path_buf(),
        listener: semwright_platform_services::windows_pipe_server(path, true)?,
    })
}

/// Serve the broker. With `safety`, desktop-control requests wait while the person is using
/// the computer or has paused agent work, and the person's stop cancels and revokes all work.
#[cfg(target_os = "windows")]
pub async fn serve_with_safety(
    path: &Path,
    broker: Arc<Broker>,
    questions: Option<Arc<ClientQuestions>>,
    safety: Option<Arc<Safety>>,
    stop: CancellationToken,
    max_sessions: usize,
) -> Result<()> {
    let reservation = reserve_windows_endpoint(path)?;
    serve_reserved_windows_endpoint_with_safety(
        reservation,
        broker,
        questions,
        safety,
        stop,
        max_sessions,
    )
    .await
}

/// Serve on an endpoint reserved before startup; when `questions` is set, clients may
/// answer ordinary approval questions.
#[cfg(target_os = "windows")]
pub async fn serve_reserved_windows_endpoint(
    reservation: WindowsEndpointReservation,
    broker: Arc<Broker>,
    questions: Option<Arc<ClientQuestions>>,
    stop: CancellationToken,
    max_sessions: usize,
) -> Result<()> {
    serve_reserved_windows_endpoint_with_safety(
        reservation,
        broker,
        questions,
        None,
        stop,
        max_sessions,
    )
    .await
}

/// Serve on an endpoint reserved before startup, with the person's desktop safety controls
/// when `safety` is set (see [`serve_with_safety`]).
#[cfg(target_os = "windows")]
pub async fn serve_reserved_windows_endpoint_with_safety(
    reservation: WindowsEndpointReservation,
    broker: Arc<Broker>,
    questions: Option<Arc<ClientQuestions>>,
    safety: Option<Arc<Safety>>,
    stop: CancellationToken,
    max_sessions: usize,
) -> Result<()> {
    let sessions = Arc::new(Sessions::with_limit(max_sessions));
    if let Some(safety) = &safety {
        register_stop(safety, &sessions, &broker);
    }
    let connections = Arc::new(Semaphore::new(64));
    let jobs = TaskTracker::new();
    let mut handlers = JoinSet::new();
    let WindowsEndpointReservation { path, mut listener } = reservation;
    let mut accept_errors = AcceptErrors::default();
    let mut check = tokio::time::interval(SESSION_CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _=stop.cancelled()=>break,
            _=check.tick()=>sessions.check(&*broker),
            joined=handlers.join_next(),if !handlers.is_empty()=>{let _=joined;},
            connected=listener.connect()=>{
                if let Err(error) = connected {
                    accept_errors.failure(error, &stop).await?;
                    listener = semwright_platform_services::windows_pipe_server(&path, false)?;
                    continue;
                }
                accept_errors.success();
                if semwright_platform_services::validate_windows_server_peer(&listener).is_err() {
                    listener = semwright_platform_services::windows_pipe_server(&path, false)?;
                    continue;
                }
                let connected = listener;
                listener = semwright_platform_services::windows_pipe_server(&path, false)?;
                let Ok(permit)=connections.clone().try_acquire_owned()else{continue};
                let broker=broker.clone();let sessions=sessions.clone();let stop=stop.clone();let jobs=jobs.clone();let questions=questions.clone();let safety=safety.clone();
                handlers.spawn(async move{let _permit=permit;let _=connection(connected,broker,sessions,stop,jobs,questions,safety).await;});
            },
        }
    }
    finish_server(sessions, handlers, jobs, broker).await
}

/// A failed accept/connect (for example EMFILE, or a client that vanished before the
/// connection completed) must not stop the broker. Back off briefly and keep serving;
/// only a long unbroken run of failures is treated as a broken listener.
#[derive(Default)]
struct AcceptErrors {
    consecutive: u32,
}
impl AcceptErrors {
    const LIMIT: u32 = 100;
    fn success(&mut self) {
        self.consecutive = 0;
    }
    async fn failure(&mut self, error: std::io::Error, stop: &CancellationToken) -> Result<()> {
        self.consecutive += 1;
        if self.consecutive >= Self::LIMIT {
            return Err(error.into());
        }
        let delay = Duration::from_millis(10u64 << self.consecutive.min(6));
        tokio::select! {
            _ = stop.cancelled() => {}
            _ = tokio::time::sleep(delay) => {}
        }
        Ok(())
    }
}

async fn finish_server(
    sessions: Arc<Sessions>,
    mut handlers: JoinSet<()>,
    jobs: TaskTracker,
    broker: Arc<Broker>,
) -> Result<()> {
    sessions.cancel_all();
    while handlers.join_next().await.is_some() {}
    jobs.close();
    let _ = tokio::time::timeout(Duration::from_secs(8), jobs.wait()).await;
    broker.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_request_ids_fail() {
        for id in [
            "x",
            "",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            "ABCDEFABCDEFABCDEFABCDEFABCDEFABCD",
        ] {
            assert!(valid_id(id).is_err());
        }
        assert!(valid_id(&unique_id()).is_ok());
    }
    #[test]
    fn replay_registration_fails() {
        let sessions = Sessions::default();
        let s = unique_id();
        sessions
            .entries
            .lock()
            .unwrap()
            .insert(s.clone(), Session::new());
        let id = unique_id();
        sessions
            .start(&s, &id, "c", CancellationToken::new())
            .unwrap();
        sessions.finish(&s, &id);
        assert_eq!(
            sessions
                .start(&s, &id, "c", CancellationToken::new())
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
    }
    #[test]
    fn disconnect_cancels_only_its_own_connection() {
        let sessions = Sessions::default();
        let s = unique_id();
        sessions
            .entries
            .lock()
            .unwrap()
            .insert(s.clone(), Session::new());
        let a = CancellationToken::new();
        let b = CancellationToken::new();
        sessions.start(&s, &unique_id(), "a", a.clone()).unwrap();
        sessions.start(&s, &unique_id(), "b", b.clone()).unwrap();
        sessions.disconnect(&s, "a");
        assert!(a.is_cancelled());
        assert!(!b.is_cancelled());
    }

    #[test]
    fn the_desktop_stop_cancels_every_request_and_ends_no_session() {
        let sessions = Arc::new(Sessions::default());
        let owner = Arc::new(FakeOwner::default());
        let safety = Safety::default();
        register_stop(&safety, &sessions, &owner);
        let mut tokens = Vec::new();
        for _ in 0..2 {
            let session = unique_id();
            sessions
                .entries
                .lock()
                .unwrap()
                .insert(session.clone(), Session::new());
            let token = CancellationToken::new();
            sessions
                .start(&session, &unique_id(), "c", token.clone())
                .unwrap();
            tokens.push(token);
        }
        safety.stop();
        assert!(tokens.iter().all(CancellationToken::is_cancelled));
        let mut stopped = owner.stopped.lock().unwrap().clone();
        stopped.sort();
        assert_eq!(stopped, sessions.ids());
        // Ending a session would close its applications and lose what is not saved in them.
        assert!(owner.revoked.lock().unwrap().is_empty());
        assert_eq!(*owner.runs_ended.lock().unwrap(), 1);
        assert_eq!(*owner.stops_ending.lock().unwrap(), 1);
    }

    #[derive(Default)]
    struct FakeOwner {
        live_jobs: Mutex<BTreeSet<String>>,
        applications: Mutex<BTreeSet<String>>,
        revoked: Mutex<Vec<String>>,
        stopped: Mutex<Vec<String>>,
        stops_ending: Mutex<usize>,
        runs_ended: Mutex<usize>,
        ended_tasks: Mutex<Vec<String>>,
    }
    impl SessionOwner for FakeOwner {
        fn has_live_jobs(&self, session: &str) -> bool {
            self.live_jobs.lock().unwrap().contains(session)
        }
        fn has_open_application(&self, session: &str) -> bool {
            self.applications.lock().unwrap().contains(session)
        }
        fn revoke(&self, session: &str) {
            self.revoked.lock().unwrap().push(session.into());
        }
        fn stop(&self, session: &str) {
            self.stopped.lock().unwrap().push(session.into());
        }
        fn stop_ending(&self) {
            *self.stops_ending.lock().unwrap() += 1;
        }
        fn end_run(&self) {
            *self.runs_ended.lock().unwrap() += 1;
        }
        fn end_task(&self, session: &str) {
            self.ended_tasks.lock().unwrap().push(session.into());
        }
    }
    fn age(sessions: &Sessions, session: &str) {
        let mut entries = sessions.entries.lock().unwrap();
        let state = entries.get_mut(session).unwrap();
        state.touched = state.touched.checked_sub(Duration::from_secs(1)).unwrap();
    }
    fn connected(sessions: &Sessions, session: &str) -> usize {
        sessions.entries.lock().unwrap()[session].connections
    }

    #[test]
    fn session_limit_is_bounded() {
        assert_eq!(Sessions::default().limit, DEFAULT_MAX_SESSIONS);
        assert_eq!(Sessions::with_limit(64).limit, 64);
        assert_eq!(Sessions::with_limit(0).limit, MIN_MAX_SESSIONS);
        assert_eq!(Sessions::with_limit(100_000).limit, MAX_MAX_SESSIONS);
    }

    #[test]
    fn abandoned_sessions_are_reclaimed_least_recently_used_first() {
        let owner = FakeOwner::default();
        let sessions = Sessions::with_limit(MIN_MAX_SESSIONS);
        // One-shot clients that never resume their ticket.
        let abandoned: Vec<_> = (0..MIN_MAX_SESSIONS)
            .map(|_| {
                let id = sessions.handshake(None, &owner).unwrap();
                sessions.detach(&id);
                id
            })
            .collect();
        age(&sessions, &abandoned[0]);
        for _ in 0..MIN_MAX_SESSIONS * 4 {
            let id = sessions.handshake(None, &owner).unwrap();
            sessions.detach(&id);
            age(&sessions, &id);
        }
        assert_eq!(sessions.entries.lock().unwrap().len(), MIN_MAX_SESSIONS);
        assert_eq!(owner.revoked.lock().unwrap()[0], abandoned[0]);
        assert_eq!(
            sessions
                .handshake(Some(abandoned[0].clone()), &owner)
                .unwrap_err()
                .code,
            ErrorCode::StaleReference
        );
    }

    #[test]
    fn connected_or_working_sessions_are_never_reclaimed() {
        let owner = FakeOwner::default();
        let sessions = Sessions::with_limit(MIN_MAX_SESSIONS);
        let open = sessions.handshake(None, &owner).unwrap();
        let requesting = sessions.handshake(None, &owner).unwrap();
        let request = CancellationToken::new();
        sessions
            .start(&requesting, &unique_id(), "c", request.clone())
            .unwrap();
        sessions.detach(&requesting);
        let job_owner = sessions.handshake(None, &owner).unwrap();
        owner.live_jobs.lock().unwrap().insert(job_owner.clone());
        sessions.detach(&job_owner);
        let idle = sessions.handshake(None, &owner).unwrap();
        sessions.detach(&idle);
        for id in [&open, &requesting, &job_owner] {
            age(&sessions, id);
            age(&sessions, id);
        }

        let admitted = sessions.handshake(None, &owner).unwrap();
        assert_eq!(*owner.revoked.lock().unwrap(), vec![idle]);
        let error = sessions.handshake(None, &owner).unwrap_err();
        assert_eq!(error.code, ErrorCode::ResourceExhausted);
        assert!(error.message.contains("2 sessions have a connected client"));
        assert!(error.message.contains("2 have unfinished work"));
        for secret in [&open, &requesting, &job_owner, &admitted] {
            assert!(!error.message.contains(secret.as_str()));
        }
        assert_eq!(owner.revoked.lock().unwrap().len(), 1);
        assert!(!request.is_cancelled());
        assert!(sessions.handshake(Some(open), &owner).is_ok());
    }

    #[test]
    fn a_quiet_session_with_an_open_application_keeps_its_place() {
        let owner = FakeOwner::default();
        let sessions = Sessions::with_limit(MIN_MAX_SESSIONS);
        let quiet: Vec<_> = (0..MIN_MAX_SESSIONS)
            .map(|_| {
                let id = sessions.handshake(None, &owner).unwrap();
                sessions.detach(&id);
                id
            })
            .collect();
        owner
            .applications
            .lock()
            .unwrap()
            .extend(quiet[..3].to_vec());
        for id in &quiet[..3] {
            age(&sessions, id);
        }
        // The only one without an application leaves, although it is the newest.
        let new = sessions.handshake(None, &owner).unwrap();
        assert_eq!(*owner.revoked.lock().unwrap(), quiet[3..]);
        let error = sessions.handshake(None, &owner).unwrap_err();
        assert_eq!(error.code, ErrorCode::ResourceExhausted);
        assert!(error.message.contains("3 keep an application open"));
        sessions.detach(&new);
        assert!(sessions.handshake(None, &owner).is_ok());
        assert!(!owner.revoked.lock().unwrap().contains(&quiet[0]));
    }

    #[test]
    fn what_was_allowed_for_a_task_ends_when_its_client_asks_for_nothing() {
        let owner = FakeOwner::default();
        let sessions = Sessions {
            idle_expiry: Duration::from_millis(500),
            ..Sessions::default()
        };
        let quiet = sessions.handshake(None, &owner).unwrap();
        let working = sessions.handshake(None, &owner).unwrap();
        let request = unique_id();
        for id in [&quiet, &working] {
            sessions
                .start(id, &request, "c", CancellationToken::new())
                .unwrap();
        }
        sessions.finish(&quiet, &request);
        for id in [&quiet, &working] {
            sessions.detach(id);
            let mut entries = sessions.entries.lock().unwrap();
            let state = entries.get_mut(id).unwrap();
            state.worked = state.worked.checked_sub(Duration::from_secs(1)).unwrap();
        }
        // Its client is there, and that does not keep the task.
        sessions.handshake(Some(quiet.clone()), &owner).unwrap();
        sessions.detach(&quiet);
        sessions.check(&owner);
        assert_eq!(*owner.ended_tasks.lock().unwrap(), vec![quiet]);
        assert!(owner.revoked.lock().unwrap().is_empty());
        // The end of a long command counts as work too.
        sessions.finish(&working, &request);
        sessions.check(&owner);
        assert_eq!(owner.ended_tasks.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_long_chat_never_runs_out_of_requests() {
        let owner = FakeOwner::default();
        let sessions = Sessions::default();
        let id = sessions.handshake(None, &owner).unwrap();
        let slow = unique_id();
        sessions
            .start(&id, &slow, "c", CancellationToken::new())
            .unwrap();
        let mut last = String::new();
        for _ in 0..SEEN_REQUESTS + 10 {
            last = unique_id();
            sessions
                .start(&id, &last, "c", CancellationToken::new())
                .unwrap();
            sessions.finish(&id, &last);
        }
        // Neither a recent request nor one that still runs can be sent again.
        for id_in_use in [&last, &slow] {
            assert_eq!(
                sessions
                    .start(&id, id_in_use, "c", CancellationToken::new())
                    .unwrap_err()
                    .code,
                ErrorCode::Conflict
            );
        }
        assert_eq!(
            sessions.entries.lock().unwrap()[&id].seen.len(),
            SEEN_REQUESTS
        );
    }

    #[test]
    fn a_session_stays_connected_until_every_connection_detaches() {
        let owner = FakeOwner::default();
        let sessions = Sessions::default();
        let id = sessions.handshake(None, &owner).unwrap();
        assert_eq!(sessions.handshake(Some(id.clone()), &owner).unwrap(), id);
        assert_eq!(connected(&sessions, &id), 2);
        sessions.detach(&id);
        assert_eq!(connected(&sessions, &id), 1);
        sessions.detach(&id);
        sessions.detach(&id);
        assert_eq!(connected(&sessions, &id), 0);
    }

    #[test]
    fn idle_expiry_spares_sessions_with_unfinished_jobs() {
        let owner = FakeOwner::default();
        let sessions = Sessions {
            idle_expiry: Duration::ZERO,
            ..Sessions::default()
        };
        let working = sessions.handshake(None, &owner).unwrap();
        owner.live_jobs.lock().unwrap().insert(working.clone());
        sessions.detach(&working);
        age(&sessions, &working);
        let other = sessions.handshake(None, &owner).unwrap();
        assert!(owner.revoked.lock().unwrap().is_empty());
        owner.live_jobs.lock().unwrap().clear();
        sessions.detach(&other);
        age(&sessions, &other);
        let _ = sessions.handshake(None, &owner).unwrap();
        let revoked = owner.revoked.lock().unwrap().clone();
        assert_eq!(revoked.len(), 2);
        assert!(revoked.contains(&working) && revoked.contains(&other));
    }

    #[test]
    fn a_client_that_is_still_there_keeps_its_session() {
        let owner = FakeOwner::default();
        let sessions = Sessions {
            idle_expiry: Duration::from_millis(500),
            ..Sessions::default()
        };
        let quiet = sessions.handshake(None, &owner).unwrap();
        let gone = sessions.handshake(None, &owner).unwrap();
        for id in [&quiet, &gone] {
            sessions.detach(id);
            age(&sessions, id);
        }
        // Back after the limit, and nobody looked in between: the session is still its own.
        assert_eq!(
            sessions.handshake(Some(quiet.clone()), &owner).unwrap(),
            quiet
        );
        assert_eq!(*owner.revoked.lock().unwrap(), vec![gone]);
        sessions.detach(&quiet);
        sessions.check(&owner);
        assert_eq!(owner.revoked.lock().unwrap().len(), 1);
        // Nobody has to connect for a session to end.
        age(&sessions, &quiet);
        sessions.check(&owner);
        assert_eq!(owner.revoked.lock().unwrap().last(), Some(&quiet));
        assert!(sessions.entries.lock().unwrap().is_empty());
    }

    #[test]
    fn a_client_that_leaves_ends_its_session_when_its_work_is_done() {
        let owner = FakeOwner::default();
        let sessions = Sessions::default();
        let [first, busy, back] = [(); 3].map(|()| sessions.handshake(None, &owner).unwrap());
        owner.live_jobs.lock().unwrap().insert(busy.clone());
        for id in [&first, &busy, &back] {
            sessions.leave(id);
            sessions.detach(id);
        }
        // A client that returns after all did not leave.
        sessions.handshake(Some(back.clone()), &owner).unwrap();
        sessions.detach(&back);
        assert_eq!(*owner.revoked.lock().unwrap(), vec![first]);
        owner.live_jobs.lock().unwrap().clear();
        sessions.check(&owner);
        assert_eq!(owner.revoked.lock().unwrap().last(), Some(&busy));
        sessions.check(&owner);
        assert_eq!(
            sessions.entries.lock().unwrap().keys().collect::<Vec<_>>(),
            [&back]
        );
    }

    #[test]
    fn the_time_a_computer_sleeps_does_not_end_a_session() {
        let owner = FakeOwner::default();
        let sessions = Sessions::default();
        let id = sessions.handshake(None, &owner).unwrap();
        sessions.detach(&id);
        // As if the last check and the last contact were nine hours ago, both before the sleep.
        let slept = Duration::from_secs(9 * 3600);
        let Some(before) = Instant::now().checked_sub(slept) else {
            return; // The clock started less than nine hours ago.
        };
        sessions
            .entries
            .lock()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .touched = before;
        *sessions.checked.lock().unwrap() = before;
        sessions.check(&owner);
        assert!(owner.revoked.lock().unwrap().is_empty());
        // Awake the whole time, the same silence ends it.
        sessions
            .entries
            .lock()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .touched = before;
        sessions.check(&owner);
        assert_eq!(*owner.revoked.lock().unwrap(), vec![id]);
    }

    #[tokio::test]
    async fn transient_accept_errors_do_not_stop_the_server() {
        // A cancelled token skips the backoff sleep so the test runs instantly.
        let stop = CancellationToken::new();
        stop.cancel();
        let mut errors = AcceptErrors::default();
        let emfile = || std::io::Error::from_raw_os_error(24);
        for _ in 1..AcceptErrors::LIMIT {
            assert!(errors.failure(emfile(), &stop).await.is_ok());
        }
        errors.success();
        assert!(errors.failure(emfile(), &stop).await.is_ok());
        let mut persistent = AcceptErrors::default();
        let mut outcome = Ok(());
        for _ in 0..AcceptErrors::LIMIT {
            outcome = persistent.failure(emfile(), &stop).await;
        }
        assert!(outcome.is_err());
    }
}
