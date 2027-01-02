//! Persistent runtime-tool sessions: application processes, such as Blender with an open file, that
//! stay between commands.
//!
//! Ending one loses the work that was never saved in it, so it ends only when the user sessions that
//! used it are over, when the driver closes it, when its process breaks, or when it no longer
//! answers. A command that is cancelled or takes too long does not end it, except after the person
//! stopped all work: then it has [`STOP_FINISH`] left. When nobody uses it any more, the application
//! first gets the chance to keep that work somewhere.

use super::{
    Error, ErrorCode, Request, Result, RuntimeToolSession, SandboxProcess, SandboxStdin,
    SandboxStdout, read_host_tool_session_frame, unique_id, write_frame,
    write_host_tool_session_frame,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Mutex as StdMutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    sync::{Mutex, watch},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

/// Sessions one driver may hold at once, each with its own application process.
pub(super) const MAX_SESSIONS: usize = 16;
/// Longest time a session may ask to stay without a request.
pub(super) const MAX_IDLE_MS: u64 = 7 * 24 * 3_600_000;
/// Processor time of a session's process over its whole life, the most a driver manifest can state.
/// The manifest's own `cpu_seconds` is sized for one operation: a session renders and edits for
/// hours, and stopping its process takes unsaved work with it. Every request has its own time limit.
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(super) const CPU_SECONDS: u64 = 86_400;
/// How long the application may still take to finish a request nobody waits for any more. After
/// that it counts as hung.
const FINISH: Duration = Duration::from_secs(300);
/// How long a request may still run after the person stopped all work.
const STOP_FINISH: Duration = Duration::from_secs(10);

/// The process and its two ends. A request holds this until the application has answered it, also
/// when the caller has left, so answers never reach the wrong request.
pub(super) struct Channel {
    pub process: SandboxProcess,
    pub stdin: SandboxStdin,
    pub stdout: SandboxStdout,
}

struct Session {
    channel: Mutex<Channel>,
    idle: Duration,
    ends: StdMutex<Instant>,
    users: StdMutex<BTreeSet<String>>,
    over: CancellationToken,
    /// It has no more time to end by itself.
    at_once: CancellationToken,
    /// Counts up when a request starts and when it has finished, so it is odd in between.
    work: AtomicU64,
    /// How many requests had started when the person stopped the last of them, and when that one
    /// has to be done.
    stopped: watch::Sender<Option<(u64, Instant)>>,
}

impl Session {
    /// Count the time without a request from `Instant::now() + busy`.
    fn touch(&self, busy: Duration) {
        *lock(&self.ends) = Instant::now() + busy + self.idle;
    }
    fn ends(&self) -> Instant {
        *lock(&self.ends)
    }
    async fn reap(&self) {
        self.end(None).await;
    }
    /// Stop the process. With `grace`, it hears first that its input is over, and has that long to
    /// finish what it is doing, keep what was not saved, and exit by itself.
    async fn end(&self, grace: Option<Duration>) {
        // Read first: a request that lets go of the channel counts as finished.
        let work = self.work.load(Ordering::SeqCst);
        if grace.is_none() {
            self.at_once.cancel();
        }
        // Whoever waits for an answer lets go of the channel first.
        self.over.cancel();
        let mut channel = self.channel.lock().await;
        let Channel {
            process,
            stdin,
            stdout,
        } = &mut *channel;
        if let Some(grace) = grace {
            *stdin = Box::new(tokio::io::sink());
            let finish = async {
                // The person can still stop a request that is under way. Its answer says it is done.
                if !work.is_multiple_of(2) {
                    tokio::select! {
                        biased;
                        _ = stdout.read_u8() => {}
                        _ = self.stop_is_due(work.div_ceil(2)) => return,
                    }
                }
                // An answer that nobody reads must not hold it up.
                let _ = tokio::io::copy(stdout, &mut tokio::io::sink()).await;
                let _ = process.wait().await;
            };
            tokio::select! {
                biased;
                _ = self.at_once.cancelled() => {}
                _ = tokio::time::timeout(grace, finish) => {}
            }
        }
        let _ = process.kill().await;
        let _ = process.wait().await;
    }
    /// The person stopped the request that started last: it has [`STOP_FINISH`] left. Another stop
    /// gives it no more time.
    fn stop(&self) -> Instant {
        let started = self.work.load(Ordering::SeqCst).div_ceil(2);
        let mut until = Instant::now() + STOP_FINISH;
        self.stopped.send_if_modified(|stopped| match *stopped {
            Some((last, earlier)) if last == started => {
                until = earlier;
                false
            }
            _ => {
                *stopped = Some((started, until));
                true
            }
        });
        until
    }
    /// Wait until the person has stopped request number `request` and its time is over.
    async fn stop_is_due(&self, request: u64) {
        let mut stops = self.stopped.subscribe();
        let until = loop {
            match *stops.borrow_and_update() {
                Some((last, until)) if last == request => break until,
                _ => {}
            }
            if stops.changed().await.is_err() {
                return;
            }
        };
        tokio::time::sleep_until(until).await;
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The caller of a request is no longer there.
fn left() -> Error {
    Error::new(
        ErrorCode::Cancelled,
        "Runtime-tool session request cancelled",
    )
}

fn gone() -> Error {
    Error::new(
        ErrorCode::NotFound,
        "Persistent runtime-tool session is unknown or already closed",
    )
}

/// The command of the driver that a session request belongs to.
pub(super) struct Parent<'a> {
    pub request: &'a str,
    pub user: Option<&'a str>,
    /// Cancelled as soon as whoever sent the command stops it. The driver may not know yet.
    pub caller: &'a CancellationToken,
}

pub(super) struct Sessions {
    entries: StdMutex<BTreeMap<String, Arc<Session>>>,
    /// The last user sessions that ended. A request of theirs that is still on its way must not
    /// open an application for them, or keep one. Taken after `entries`.
    ended: StdMutex<VecDeque<String>>,
    /// Why the Host itself turned a request down, for the caller to read.
    refused: StdMutex<BTreeMap<String, Error>>,
    /// Applications that nobody uses any more and that are still ending. One moves here from
    /// `entries` while that is locked, so a stop always finds it. Taken after `entries`.
    ending: Arc<StdMutex<Vec<Arc<Session>>>>,
    /// The driver's input, to tell it which sessions are over.
    driver: Arc<Mutex<SandboxStdin>>,
    runtime: tokio::runtime::Handle,
}

impl Sessions {
    /// Must be called inside the runtime that serves the driver.
    pub fn new(driver: Arc<Mutex<SandboxStdin>>) -> Arc<Self> {
        Arc::new(Self {
            entries: StdMutex::default(),
            ended: StdMutex::default(),
            refused: StdMutex::default(),
            ending: Arc::default(),
            driver,
            runtime: tokio::runtime::Handle::current(),
        })
    }

    /// The driver gets `error`. What it answers is redacted, so the caller of `request` later gets
    /// the same words from [`Sessions::take_refusal`].
    fn refuse(&self, request: &str, error: Error) -> Error {
        self.explain(request, error.clone().uncertain());
        error
    }

    fn explain(&self, request: &str, error: Error) {
        let mut refused = lock(&self.refused);
        // As many as can be pending. A request that ended another way never asks for its entry.
        if refused.len() >= 256 {
            refused.clear();
        }
        refused.insert(request.to_owned(), error);
    }

    /// The session is not there. Its caller believes the application is still open.
    fn missing(&self, request: &str) -> Error {
        self.explain(
            request,
            Error::new(
                ErrorCode::Unavailable,
                "This application is no longer open, so changes that were not saved are lost. The next command opens it again, empty",
            )
            .uncertain(),
        );
        gone()
    }

    /// `nothing_done` is the driver's word that the request changed nothing before it was refused.
    pub fn take_refusal(
        &self,
        request: &str,
        code: ErrorCode,
        nothing_done: bool,
    ) -> Option<Error> {
        let mut refusal = lock(&self.refused)
            .remove(request)
            .filter(|refusal| refusal.code == code)?;
        refusal.outcome_known &= nothing_done;
        Some(refusal)
    }

    /// Whether one more session has a place, or the answer for `request` when it does not.
    pub fn admit(&self, request: &str) -> Result<()> {
        if lock(&self.entries).len() < MAX_SESSIONS {
            return Ok(());
        }
        let full = Error::new(
            ErrorCode::ResourceExhausted,
            format!(
                "{MAX_SESSIONS} sessions already have this application open, the most it allows at once. Close a client that no longer needs it; its place is free within 30 minutes"
            ),
        );
        // Nothing was started, so this outcome is known.
        self.explain(request, full.clone());
        Err(full)
    }

    /// Keep a started process, or stop it again when there is no place left.
    pub async fn insert(
        self: &Arc<Self>,
        request: &str,
        id: String,
        channel: Channel,
        user: Option<String>,
        idle: Duration,
    ) -> Result<()> {
        let session = Arc::new(Session {
            channel: Mutex::new(channel),
            idle,
            ends: StdMutex::new(Instant::now() + idle),
            users: StdMutex::new(user.iter().cloned().collect()),
            over: CancellationToken::new(),
            at_once: CancellationToken::new(),
            work: AtomicU64::new(0),
            stopped: watch::Sender::default(),
        });
        let (inserted, ended) = {
            let mut entries = lock(&self.entries);
            let ended = self.has_ended(user.as_deref());
            let place = !ended && entries.len() < MAX_SESSIONS && !entries.contains_key(&id);
            if place {
                entries.insert(id.clone(), session.clone());
            }
            (place, ended)
        };
        if !inserted {
            session.reap().await;
            if ended {
                return Err(left());
            }
            self.admit(request)?;
            return Err(Error::new(
                ErrorCode::Conflict,
                "Persistent runtime-tool session already exists",
            ));
        }
        self.runtime
            .spawn(end_when_idle(Arc::downgrade(self), id, session.ends()));
        Ok(())
    }

    /// Send one request to the session `id` and hand its answer to `reply`.
    ///
    /// When the caller leaves or its time is over, `reply` hears that at once and the application
    /// gets [`FINISH`] to complete what it is doing. It keeps its open document that way.
    pub async fn exchange<F: Future<Output = ()>>(
        &self,
        id: &str,
        parent: Parent<'_>,
        payload: Vec<u8>,
        timeout: Duration,
        cancelled: &CancellationToken,
        reply: impl FnOnce(Result<Vec<u8>>) -> F,
    ) {
        let deadline = Instant::now() + timeout;
        let Parent {
            request,
            user,
            caller,
        } = parent;
        let session = {
            let entries = lock(&self.entries);
            match entries.get(id) {
                Some(_) if self.has_ended(user) => Err(left()),
                Some(session) => {
                    lock(&session.users).extend(user.map(str::to_owned));
                    Ok(session.clone())
                }
                None => Err(self.missing(request)),
            }
        };
        let session = match session {
            Ok(session) => session,
            Err(error) => return reply(Err(error)).await,
        };
        let mut channel = tokio::select! {
            biased;
            _ = session.over.cancelled() => return reply(Err(self.missing(request))).await,
            _ = cancelled.cancelled() => return reply(Err(left())).await,
            channel = session.channel.lock() => channel,
            _ = tokio::time::sleep_until(deadline) => {
                let busy = Error::new(
                    ErrorCode::Conflict,
                    "This application is still finishing an earlier command that was stopped. Its open document is kept; try again in a moment",
                );
                return reply(Err(self.refuse(request, busy))).await;
            }
        };
        session.work.fetch_add(1, Ordering::SeqCst);
        // Counted first, looked at second: `stop_user` finds either this request at work or, when it
        // came too early for that, its command already cancelled here.
        if caller.is_cancelled() {
            session.work.fetch_add(1, Ordering::SeqCst);
            return reply(Err(left())).await;
        }
        session.touch(timeout + FINISH);
        let usable = {
            let Channel { stdin, stdout, .. } = &mut *channel;
            let mut answer = std::pin::pin!(async {
                write_host_tool_session_frame(stdin, &payload).await?;
                read_host_tool_session_frame(stdout).await
            });
            let stopped = tokio::select! {
                biased;
                answer = &mut answer => Ok(answer),
                _ = session.over.cancelled() => Err(gone()),
                _ = cancelled.cancelled() => Err(left()),
                _ = tokio::time::sleep_until(deadline) => Err(Error::new(
                    ErrorCode::Timeout,
                    "Runtime-tool session request timed out",
                )),
            };
            match stopped {
                Ok(Ok(answer)) => {
                    session.work.fetch_add(1, Ordering::SeqCst);
                    session.touch(Duration::ZERO);
                    return reply(Ok(answer)).await;
                }
                Ok(Err(error)) if error.code == ErrorCode::ResourceExhausted => {
                    let large = Error::new(
                        ErrorCode::ResourceExhausted,
                        "The answer of this application is larger than 256 KiB. The application stays open; ask for less at a time",
                    );
                    reply(Err(self.refuse(request, large))).await;
                    true
                }
                Ok(Err(_)) => {
                    let closed = Error::new(
                        ErrorCode::Unavailable,
                        "This application closed before it answered, so changes that were not saved are lost. The next command opens it again, empty",
                    );
                    reply(Err(self.refuse(request, closed))).await;
                    false
                }
                Err(error) => {
                    reply(Err(error)).await;
                    tokio::select! {
                        biased;
                        _ = session.over.cancelled() => false,
                        answer = tokio::time::timeout(FINISH, &mut answer) => match answer {
                            Ok(Ok(_)) => true,
                            Ok(Err(error)) => error.code == ErrorCode::ResourceExhausted,
                            Err(_) => false,
                        },
                    }
                }
            }
        };
        session.work.fetch_add(1, Ordering::SeqCst);
        drop(channel);
        if usable {
            session.touch(Duration::ZERO);
        } else if !session.over.is_cancelled() {
            self.close(id).await;
        }
    }

    pub async fn close(&self, id: &str) -> bool {
        let session = lock(&self.entries).remove(id);
        match session {
            Some(session) => {
                session.reap().await;
                true
            }
            None => false,
        }
    }

    /// The driver closes an application because its command was stopped. What the application had
    /// open can hold other work, so it gets to keep that: the request under way has
    /// [`STOP_FINISH`], as when the person stops all work.
    pub fn leave(&self, id: &str) -> bool {
        let mut entries = lock(&self.entries);
        let Some(session) = entries.remove(id) else {
            return false;
        };
        session.stop();
        self.retire(session);
        true
    }

    pub async fn close_all(&self) {
        let sessions: Vec<_> = {
            let mut entries = lock(&self.entries);
            let ending = lock(&self.ending);
            let open = std::mem::take(&mut *entries).into_values();
            open.chain(ending.iter().cloned()).collect()
        };
        for session in sessions {
            session.reap().await;
        }
    }

    pub fn has_user(&self, user: &str) -> bool {
        lock(&self.entries)
            .values()
            .any(|session| !session.over.is_cancelled() && lock(&session.users).contains(user))
    }

    fn has_ended(&self, user: Option<&str>) -> bool {
        user.is_some_and(|user| lock(&self.ended).iter().any(|ended| ended == user))
    }

    /// Nobody uses this application any more. It may finish and keep its work before it ends. The
    /// caller took it from `entries` and still holds the lock.
    fn retire(&self, session: Arc<Session>) {
        let ending = self.ending.clone();
        let grace = {
            let mut ending = lock(&ending);
            ending.push(session.clone());
            // These no longer count as open, so one user session after the other could otherwise
            // leave any number of them behind.
            (ending.len() <= MAX_SESSIONS).then_some(FINISH)
        };
        self.runtime.spawn(async move {
            session.end(grace).await;
            lock(&ending).retain(|other| !Arc::ptr_eq(other, &session));
        });
    }

    /// A user session is over: end the applications that only it was using, and tell the driver.
    pub fn end_user(&self, user: &str) {
        let mut ended = Vec::new();
        let mut entries = lock(&self.entries);
        {
            let mut users = lock(&self.ended);
            // More than can still have a request on its way.
            if users.len() >= 256 {
                users.pop_front();
            }
            users.push_back(user.to_owned());
        }
        entries.retain(|id, session| {
            let mut users = lock(&session.users);
            let over = users.remove(user) && users.is_empty();
            if over {
                ended.push((id.clone(), session.clone()));
            }
            !over
        });
        for (id, session) in ended {
            self.retire(session);
            let driver = self.driver.clone();
            self.runtime.spawn(async move {
                // A driver that asked for no close ignores the unknown request ID.
                let notice = Request::ToolSessionClosed {
                    id: unique_id(),
                    session: RuntimeToolSession { id },
                };
                let _ = write_frame(&mut *driver.lock().await, &notice).await;
            });
        }
    }

    /// The person stopped all work of a user session that goes on. Its applications stay open. One
    /// that is still working on a request gets [`STOP_FINISH`] and is closed after that. The Host
    /// counts the time, so nobody has to wait or stay connected for it.
    ///
    /// The commands of the user session must be cancelled before this. One that has not reached the
    /// application yet is then refused by [`Sessions::exchange`], so it needs no limit.
    pub fn stop_user(&self, user: &str) {
        for session in lock(&self.entries).values() {
            let work = session.work.load(Ordering::SeqCst);
            if work.is_multiple_of(2) || !lock(&session.users).contains(user) {
                continue;
            }
            let session = session.clone();
            let until = session.stop();
            self.runtime.spawn(async move {
                tokio::time::sleep_until(until).await;
                // Its entry stays, so the next request of the driver hears what was lost.
                if session.work.load(Ordering::SeqCst) == work {
                    session.reap().await;
                }
            });
        }
    }

    /// The same for applications whose user sessions are over: one that still works on a request
    /// gets [`STOP_FINISH`]. No user session leads to them any more.
    pub fn stop_ending(&self) {
        for session in lock(&self.ending).iter() {
            session.stop();
        }
    }
}

async fn end_when_idle(sessions: Weak<Sessions>, id: String, mut at: Instant) {
    loop {
        tokio::time::sleep_until(at).await;
        let Some(sessions) = sessions.upgrade() else {
            return;
        };
        let mut entries = lock(&sessions.entries);
        let Some(session) = entries.get(&id) else {
            return;
        };
        at = session.ends();
        if at > Instant::now() {
            continue;
        }
        if let Some(session) = entries.remove(&id) {
            sessions.retire(session);
        }
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_platform_api::launch::SandboxChildControl;

    struct NoProcess;

    #[async_trait::async_trait]
    impl SandboxChildControl for NoProcess {
        fn id(&self) -> Option<u32> {
            None
        }
        async fn kill(&mut self) -> Result<()> {
            Ok(())
        }
        async fn wait(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn app() -> (Channel, SandboxStdout, SandboxStdin) {
        let (stdin, requests) = tokio::io::duplex(1024);
        let (answers, stdout) = tokio::io::duplex(1024);
        let process = SandboxProcess::from_parts(
            Box::new(tokio::io::sink()),
            Box::new(tokio::io::empty()),
            Box::new(NoProcess),
        );
        let (stdin, stdout) = (Box::new(stdin), Box::new(stdout));
        let channel = Channel {
            process,
            stdin,
            stdout,
        };
        (channel, Box::new(requests), Box::new(answers))
    }

    /// A command is cancelled while the application works on it, and the driver closes it.
    #[tokio::test]
    async fn an_application_left_after_a_cancellation_keeps_its_work() {
        let sessions = Sessions::new(Arc::new(Mutex::new(Box::new(tokio::io::sink()))));
        let (channel, mut requests, mut answers) = app();
        let hour = Duration::from_secs(3_600);
        sessions
            .insert("open", "app".into(), channel, None, hour)
            .await
            .unwrap();
        let cancelled = CancellationToken::new();
        let (kept, copy) = tokio::sync::oneshot::channel();
        let stop = cancelled.clone();
        let app = tokio::spawn(async move {
            let request = read_host_tool_session_frame(&mut requests).await.unwrap();
            stop.cancel();
            tokio::time::sleep(Duration::from_millis(50)).await;
            write_host_tool_session_frame(&mut answers, &request)
                .await
                .unwrap();
            // Its input is over: this is when an application keeps what was not saved.
            assert!(read_host_tool_session_frame(&mut requests).await.is_err());
            kept.send(()).unwrap();
        });
        let driver = CancellationToken::new();
        let exchange = sessions.exchange(
            "app",
            Parent {
                request: "apply",
                user: None,
                caller: &driver,
            },
            b"apply".to_vec(),
            Duration::from_secs(5),
            &cancelled,
            async |result| {
                assert_eq!(result.unwrap_err().code, ErrorCode::Cancelled);
                assert!(sessions.leave("app"));
            },
        );
        exchange.await;
        assert!(!sessions.leave("app"), "the driver can open another one");
        tokio::time::timeout(Duration::from_secs(5), copy)
            .await
            .expect("the application was ended before it could keep its work")
            .unwrap();
        app.await.unwrap();
    }

    /// The person stops after the driver got a command and before it asks the application.
    #[tokio::test]
    async fn a_stopped_command_never_reaches_the_application() {
        let sessions = Sessions::new(Arc::new(Mutex::new(Box::new(tokio::io::sink()))));
        let (channel, mut requests, mut answers) = app();
        let user = Some("chat".to_owned());
        let hour = Duration::from_secs(3_600);
        sessions
            .insert("open", "app".into(), channel, user, hour)
            .await
            .unwrap();
        // The application answers every request with the request itself.
        tokio::spawn(async move { tokio::io::copy(&mut requests, &mut answers).await });

        let stopped = CancellationToken::new();
        stopped.cancel();
        sessions.stop_user("chat");
        for (caller, payload) in [(stopped, "too late"), (CancellationToken::new(), "next")] {
            let mut answer = None;
            sessions
                .exchange(
                    "app",
                    Parent {
                        request: payload,
                        user: Some("chat"),
                        caller: &caller,
                    },
                    payload.into(),
                    Duration::from_secs(5),
                    // The Host cancels this one only after the driver has answered.
                    &CancellationToken::new(),
                    async |result| answer = Some(result),
                )
                .await;
            match answer.unwrap() {
                Err(error) => {
                    assert!(caller.is_cancelled(), "{error:?}");
                    assert_eq!(error.code, ErrorCode::Cancelled);
                }
                // The first frame the application got is the one from after the stop.
                Ok(answer) => assert_eq!(answer, b"next"),
            }
        }
        assert!(sessions.has_user("chat"));
        let idle = sessions.entries.lock().unwrap()["app"]
            .work
            .load(Ordering::SeqCst);
        assert!(idle.is_multiple_of(2), "nothing counts as running");
    }
}
