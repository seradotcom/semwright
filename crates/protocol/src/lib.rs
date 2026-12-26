//! Bounded length-prefixed JSON over local IPC with platform peer checks. TCP is deliberately absent.
pub mod broker_control;
use semwright_types::{
    Envelope, Error, ErrorCode, EventEnvelope, ExecuteRequest, MAX_FRAME, PROTOCOL_VERSION, Result,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::UnixStream;
#[cfg(target_os = "windows")]
use tokio::net::windows::named_pipe::NamedPipeClient;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMessage {
    Hello {
        version: u32,
        session: Option<String>,
    },
    Execute {
        id: String,
        request: ExecuteRequest,
    },
    Cancel {
        id: String,
    },
    Subscribe {
        after: u64,
    },
    Ping {},
    /// Ask the broker to put ordinary approval questions for this connection's requests to the
    /// client. Honored only when the broker's Welcome advertised `approval_questions`.
    AcceptApprovalQuestions {},
    /// The client's answer to one [`ServerMessage::ApprovalQuestion`] on this connection.
    ApprovalAnswer {
        question: String,
        decision: ClientDecision,
    },
    /// The client ends and nobody will return with this session's ticket. The broker ends the
    /// session, and closes the applications open in it, as soon as nothing runs in it.
    Leave {},
}
/// What a client may answer. It can approve a single ordinary operation or decline; anything
/// broader (session permissions, sensitive risk classes) is decided only in the broker's own
/// approval window, which `UseWindow` opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientDecision {
    ApproveOnce,
    Decline,
    UseWindow,
}
/// One approval question put to the client. Text is broker-rendered and already escaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalQuestion {
    pub question: String,
    pub request_id: String,
    pub heading: String,
    pub body: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Welcome {
        version: u32,
        session: String,
        /// Older brokers omit this; clients then never offer to answer approval questions.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        approval_questions: bool,
    },
    ApprovalQuestion {
        question: String,
        request_id: String,
        heading: String,
        body: String,
    },
    Result {
        envelope: Box<Envelope>,
    },
    Event {
        sequence: u64,
        event: EventEnvelope,
    },
    Error {
        error: Error,
    },
    Pong,
}
pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(value)?;
    if body.is_empty() || body.len() > MAX_FRAME {
        return Err(Error::invalid("Frame size exceeds protocol budget"));
    }
    let mut bytes = Vec::with_capacity(4 + body.len());
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&body);
    Ok(bytes)
}
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    if bytes.len() < 4 {
        return Err(Error::invalid("Truncated frame header"));
    }
    let size = u32::from_be_bytes(
        bytes[..4]
            .try_into()
            .map_err(|_| Error::invalid("Invalid header"))?,
    ) as usize;
    if size == 0 || size > MAX_FRAME || bytes.len() != 4 + size {
        return Err(Error::invalid("Invalid frame length"));
    }
    serde_json::from_slice(&bytes[4..]).map_err(Into::into)
}
pub async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(r: &mut R) -> Result<T> {
    let size = r.read_u32().await? as usize;
    if size == 0 || size > MAX_FRAME {
        return Err(Error::invalid("Frame length exceeds budget"));
    }
    let mut body = vec![0; size];
    r.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(Into::into)
}
pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    message: &T,
) -> Result<()> {
    w.write_all(&encode(message)?).await?;
    w.flush().await?;
    Ok(())
}
/// Read one frame, handing the reader back so the read can be resumed or restarted.
async fn next_frame<R: AsyncRead + Unpin>(mut reader: R) -> (R, Result<ServerMessage>) {
    let frame = read_frame(&mut reader).await;
    (reader, frame)
}
#[cfg(unix)]
pub fn current_uid() -> u32 {
    semwright_platform_services::current_uid()
}
pub fn private_directory(path: &Path) -> Result<()> {
    semwright_platform_services::private_directory(path)
}
pub fn runtime_directory() -> Result<PathBuf> {
    semwright_platform_services::runtime_directory()
}
pub fn default_endpoint(kind: &str) -> Result<PathBuf> {
    if kind.is_empty()
        || kind.len() > 32
        || !kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(Error::invalid("Invalid local endpoint kind"));
    }
    #[cfg(unix)]
    {
        return Ok(runtime_directory()?.join(format!("{kind}.sock")));
    }
    #[cfg(target_os = "windows")]
    {
        return semwright_platform_services::windows_pipe_path(kind);
    }
    #[allow(unreachable_code)]
    Err(Error::new(
        ErrorCode::Unsupported,
        "Local IPC transport is unavailable on this platform",
    ))
}
pub fn default_socket() -> Result<PathBuf> {
    default_endpoint("broker")
}

/// Default CLI/TUI session persistence must use a real filesystem path.
/// Windows endpoints are named pipes, not directories that can hold tickets.
pub fn default_session_ticket(socket: &Path) -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        // A private ticket per broker endpoint avoids cross-broker stale
        // handshakes when several isolated applications are running.
        let name = socket
            .file_name()
            .and_then(|component| component.to_str())
            .filter(|value| {
                value.len() <= 96
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
            })
            .unwrap_or("broker");
        Ok(runtime_directory()?.join(format!("cli-{name}.session")))
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(socket.with_file_name("cli.session"))
    }
}

#[cfg(unix)]
type LocalClientStream = UnixStream;
#[cfg(target_os = "windows")]
type LocalClientStream = NamedPipeClient;

#[cfg(unix)]
pub fn validate_peer(stream: &UnixStream) -> Result<()> {
    semwright_platform_services::validate_peer(stream)
}
#[cfg(unix)]
fn validate_client_peer(stream: &UnixStream) -> Result<()> {
    validate_peer(stream)
}
#[cfg(target_os = "windows")]
fn validate_client_peer(stream: &NamedPipeClient) -> Result<()> {
    semwright_platform_services::validate_windows_broker_peer(stream)
}
/// Bind later connections from this process to the broker it just spawned.
#[cfg(target_os = "windows")]
pub fn retain_spawned_broker(child: &std::process::Child) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    semwright_platform_services::retain_windows_spawned_broker(child.as_raw_handle())
}

#[cfg(unix)]
fn broker_endpoint_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => Error::unavailable(
            "Broker endpoint unavailable; check that the broker started and the configured socket matches the client",
        ),
        _ => error.into(),
    }
}

pub struct Client {
    pub stream: LocalClientStream,
    pub session: String,
    /// The broker can put approval questions to this client.
    pub approval_questions: bool,
}
impl Client {
    async fn open_local(path: &Path) -> Result<LocalClientStream> {
        #[cfg(unix)]
        {
            let meta = std::fs::symlink_metadata(path).map_err(broker_endpoint_error)?;
            use std::os::unix::fs::FileTypeExt;
            if !meta.file_type().is_socket()
                || meta.uid() != current_uid()
                || meta.permissions().mode() & 0o777 != 0o600
            {
                return Err(Error::new(
                    ErrorCode::PermissionDenied,
                    "Broker socket must be user-owned with mode 0600",
                ));
            }
            return UnixStream::connect(path)
                .await
                .map_err(broker_endpoint_error);
        }
        #[cfg(target_os = "windows")]
        {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match semwright_platform_services::windows_pipe_client(path) {
                    Ok(stream) => return Ok(stream),
                    Err(error) if tokio::time::Instant::now() < deadline => {
                        let _ = error;
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        #[allow(unreachable_code)]
        Err(Error::new(
            ErrorCode::Unsupported,
            "Local IPC transport is unavailable on this platform",
        ))
    }

    pub async fn connect(path: &Path, session: Option<String>) -> Result<Self> {
        let mut stream = Self::open_local(path).await?;
        validate_client_peer(&stream)?;
        write_frame(
            &mut stream,
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
                session,
            },
        )
        .await?;
        let reply: ServerMessage = read_frame(&mut stream).await?;
        match reply {
            ServerMessage::Welcome {
                version,
                session,
                approval_questions,
            } if version == PROTOCOL_VERSION => Ok(Self {
                stream,
                session,
                approval_questions,
            }),
            ServerMessage::Error { error } => Err(error),
            _ => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Broker handshake failed",
            )),
        }
    }

    /// Offer to answer this connection's ordinary approval questions. Returns false, and sends
    /// nothing, when the broker does not support them.
    pub async fn accept_approval_questions(&mut self) -> Result<bool> {
        if !self.approval_questions {
            return Ok(false);
        }
        write_frame(&mut self.stream, &ClientMessage::AcceptApprovalQuestions {}).await?;
        Ok(true)
    }

    /// End this session: nobody will return with its ticket. Returns when the broker has heard it.
    pub async fn leave(mut self) -> Result<()> {
        write_frame(&mut self.stream, &ClientMessage::Leave {}).await?;
        // The broker answers by closing the connection.
        let _ = self.stream.read_u8().await;
        Ok(())
    }

    pub async fn execute(&mut self, id: String, request: ExecuteRequest) -> Result<Envelope> {
        // A client that never accepted questions should not receive one; declining is safe.
        self.execute_answering(id, request, |_| async { ClientDecision::Decline })
            .await
    }

    /// Execute one request, answering any approval question the broker puts for it.
    ///
    /// The broker may settle a question without the client, for example when the person
    /// answers in the Semwright window first. The result is returned as soon as the broker
    /// sends it: a client answer still being prepared is dropped, not awaited.
    pub async fn execute_answering<F, Fut>(
        &mut self,
        id: String,
        request: ExecuteRequest,
        mut answer: F,
    ) -> Result<Envelope>
    where
        F: FnMut(ApprovalQuestion) -> Fut,
        Fut: std::future::Future<Output = ClientDecision>,
    {
        write_frame(
            &mut self.stream,
            &ClientMessage::Execute {
                id: id.clone(),
                request,
            },
        )
        .await?;
        let (reader, mut writer) = tokio::io::split(&mut self.stream);
        // The read is kept alive across answers so that no frame is ever cut in half.
        let mut read = Box::pin(next_frame(reader));
        let mut pending: Option<(String, std::pin::Pin<Box<Fut>>)> = None;
        loop {
            let (reader, frame) = match pending.as_mut() {
                Some((question, decision)) => {
                    tokio::select! {
                        biased;
                        next = &mut read => next,
                        decision = decision.as_mut() => {
                            let question = question.clone();
                            pending = None;
                            write_frame(
                                &mut writer,
                                &ClientMessage::ApprovalAnswer { question, decision },
                            )
                            .await?;
                            continue;
                        }
                    }
                }
                None => (&mut read).await,
            };
            read = Box::pin(next_frame(reader));
            match frame? {
                ServerMessage::Result { envelope } if envelope.request_id == id => {
                    return Ok(*envelope);
                }
                ServerMessage::Error { error } => return Err(error),
                ServerMessage::Event { .. } => (),
                ServerMessage::ApprovalQuestion {
                    question,
                    request_id,
                    heading,
                    body,
                } if request_id == id => {
                    let decision = answer(ApprovalQuestion {
                        question: question.clone(),
                        request_id,
                        heading,
                        body,
                    });
                    pending = Some((question, Box::pin(decision)));
                }
                _ => {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Unexpected broker response",
                    ));
                }
            }
        }
    }

    pub async fn cancel(&mut self, id: String) -> Result<()> {
        write_frame(&mut self.stream, &ClientMessage::Cancel { id }).await
    }
}

/// CLI persistence is a bearer session ticket, not an authorization upgrade.
#[cfg(unix)]
pub fn load_ticket(path: &Path) -> Result<Option<String>> {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(mut f) => {
            use std::io::Read;
            let m = f.metadata()?;
            if !m.is_file()
                || m.uid() != current_uid()
                || m.mode() & 0o777 != 0o600
                || m.nlink() != 1
                || m.len() > 128
            {
                return Err(Error::new(
                    ErrorCode::PermissionDenied,
                    "Unsafe session ticket",
                ));
            }
            let mut text = String::new();
            f.read_to_string(&mut text)?;
            uuid::Uuid::parse_str(text.trim())
                .map_err(|_| Error::invalid("Invalid session ticket"))?;
            Ok(Some(text.trim().to_owned()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
#[cfg(unix)]
pub fn save_ticket(path: &Path, ticket: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    uuid::Uuid::parse_str(ticket).map_err(|_| Error::invalid("Invalid session ticket"))?;
    let temp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    f.write_all(ticket.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&temp, path)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    #[test]
    fn ping_rejects_unknown_fields_without_changing_wire_encoding() {
        let valid = serde_json::json!({"type":"ping"});
        assert_eq!(serde_json::to_value(ClientMessage::Ping {}).unwrap(), valid);
        assert!(serde_json::from_value::<ClientMessage>(valid).is_ok());
        assert!(
            serde_json::from_value::<ClientMessage>(
                serde_json::json!({"type":"ping", "execute":"unexpected"})
            )
            .is_err()
        );
    }
    #[test]
    fn welcome_stays_compatible_with_brokers_and_clients_without_approval_questions() {
        let old = serde_json::json!({"type":"welcome","version":1,"session":"s"});
        let ServerMessage::Welcome {
            approval_questions, ..
        } = serde_json::from_value::<ServerMessage>(old.clone()).unwrap()
        else {
            panic!("expected welcome");
        };
        assert!(!approval_questions);
        let unchanged = ServerMessage::Welcome {
            version: 1,
            session: "s".into(),
            approval_questions: false,
        };
        assert_eq!(serde_json::to_value(unchanged).unwrap(), old);
    }
    #[test]
    fn approval_answers_carry_only_the_three_client_decisions() {
        let answer =
            serde_json::json!({"type":"approval_answer","question":"q","decision":"approve_once"});
        assert!(matches!(
            serde_json::from_value::<ClientMessage>(answer).unwrap(),
            ClientMessage::ApprovalAnswer {
                decision: ClientDecision::ApproveOnce,
                ..
            }
        ));
        for decision in ["session_command", "session_provider", "approve"] {
            let answer =
                serde_json::json!({"type":"approval_answer","question":"q","decision":decision});
            assert!(
                serde_json::from_value::<ClientMessage>(answer).is_err(),
                "{decision}"
            );
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn a_result_settled_in_the_window_does_not_wait_for_the_client_answer() {
        let (client_end, mut broker) = UnixStream::pair().unwrap();
        let mut client = Client {
            stream: client_end,
            session: "s".into(),
            approval_questions: true,
        };
        let broker = tokio::spawn(async move {
            let ClientMessage::Execute { id, request } =
                read_frame::<_, ClientMessage>(&mut broker).await.unwrap()
            else {
                panic!("expected execute");
            };
            let question = ServerMessage::ApprovalQuestion {
                question: "q".into(),
                request_id: id.clone(),
                heading: "h".into(),
                body: "b".into(),
            };
            write_frame(&mut broker, &question).await.unwrap();
            // The person answers in the window; the broker finishes without the client.
            let envelope = Envelope::finish(
                id,
                request.command,
                "test".into(),
                std::time::Duration::ZERO,
                false,
                Ok(serde_json::json!({})),
            );
            write_frame(
                &mut broker,
                &ServerMessage::Result {
                    envelope: Box::new(envelope),
                },
            )
            .await
            .unwrap();
            broker
        });
        let request = ExecuteRequest {
            command: "screen.capture_window".into(),
            args: serde_json::json!({}),
            dry_run: false,
            backend: None,
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.execute_answering("r1".into(), request, |_| {
                std::future::pending::<ClientDecision>()
            }),
        )
        .await
        .expect("the result must not wait for the client's form")
        .unwrap();
        assert_eq!(result.request_id, "r1");
        let mut broker = broker.await.unwrap();
        // No late answer is sent for a question the broker already settled.
        drop(client);
        let mut rest = Vec::new();
        broker.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
    }
    #[test]
    fn oversized_rejected_before_allocation() {
        assert!(decode::<serde_json::Value>(&u32::MAX.to_be_bytes()).is_err());
    }
    #[test]
    fn versioned_roundtrip() {
        let msg = ClientMessage::Hello {
            version: 1,
            session: None,
        };
        assert!(matches!(
            decode::<ClientMessage>(&encode(&msg).unwrap()).unwrap(),
            ClientMessage::Hello { version: 1, .. }
        ));
    }
    #[tokio::test]
    async fn framing_handles_short_reads() {
        let (mut a, mut b) = tokio::io::duplex(3);
        let handle = tokio::spawn(async move {
            write_frame(&mut a, &ClientMessage::Ping {}).await.unwrap();
        });
        assert!(matches!(
            read_frame::<_, ClientMessage>(&mut b).await.unwrap(),
            ClientMessage::Ping {}
        ));
        handle.await.unwrap();
    }
    proptest! {
        #[test] fn roundtrip_string(s in ".{0,2048}") {
            let v = serde_json::json!({"s":s}); let decoded:serde_json::Value = decode(&encode(&v).unwrap()).unwrap(); prop_assert_eq!(v,decoded);
        }
        #[test] fn arbitrary_frames_do_not_panic(bytes in proptest::collection::vec(any::<u8>(),0..5000)) {
            let _ = decode::<ClientMessage>(&bytes);
        }
    }
}

/// Serialize ticket creation only, not commands. A stale ticket starts a new session;
/// old refs still fail because they are never translated between sessions.
#[cfg(unix)]
pub async fn connect_persistent(socket: &Path, ticket: &Path) -> Result<Client> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let parent = ticket
        .parent()
        .ok_or_else(|| Error::invalid("Session ticket needs a parent directory"))?;
    if !ticket.is_absolute() {
        return Err(Error::invalid("Session ticket must be an absolute path"));
    }
    private_directory(parent)?;
    let lock_path = ticket.with_extension("lock");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(lock_path)?;
    let m = lock.metadata()?;
    if !m.is_file() || m.uid() != current_uid() || m.nlink() != 1 || m.mode() & 0o777 != 0o600 {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Unsafe session lock file",
        ));
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        // SAFETY: flock only operates on this live owned descriptor. Closing releases it.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::WouldBlock {
            return Err(error.into());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::new(ErrorCode::Timeout, "Session ticket is busy"));
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let session = load_ticket(ticket)?;
    let client = match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Client::connect(socket, session),
    )
    .await
    {
        Ok(Ok(client)) => client,
        Ok(Err(e)) if e.code == ErrorCode::StaleReference => tokio::time::timeout(
            std::time::Duration::from_secs(5),
            Client::connect(socket, None),
        )
        .await
        .map_err(|_| Error::new(ErrorCode::Timeout, "Broker handshake timed out"))??,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(Error::new(ErrorCode::Timeout, "Broker handshake timed out")),
    };
    save_ticket(ticket, &client.session)?;
    drop(lock);
    Ok(client)
}

// Windows ticket and lock files must be protected *before* reading/writing
// bearer tokens. Opening the reparse point itself avoids following a hostile
// symlink; the owner-only directory and file ACLs are both enforced.
#[cfg(target_os = "windows")]
fn windows_ticket_file(path: &Path, create: bool) -> Result<Option<std::fs::File>> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    if create {
        options.write(true).create(true);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if !create && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || metadata.len() > 128
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Unsafe Windows session ticket or lock file",
        ));
    }
    semwright_platform_services::protect_owner_only_file(path)?;
    Ok(Some(file))
}

#[cfg(target_os = "windows")]
pub fn load_ticket(path: &Path) -> Result<Option<String>> {
    use std::io::Read;
    if !path.is_absolute() {
        return Err(Error::invalid("Session ticket must be an absolute path"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("Session ticket needs a parent directory"))?;
    semwright_platform_services::private_data_directory(parent)?;
    let Some(mut file) = windows_ticket_file(path, false)? else {
        return Ok(None);
    };
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let ticket = text.trim();
    uuid::Uuid::parse_str(ticket).map_err(|_| Error::invalid("Invalid session ticket"))?;
    Ok(Some(ticket.to_owned()))
}

#[cfg(target_os = "windows")]
pub fn save_ticket(path: &Path, ticket: &str) -> Result<()> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    if !path.is_absolute() {
        return Err(Error::invalid("Session ticket must be an absolute path"));
    }
    uuid::Uuid::parse_str(ticket).map_err(|_| Error::invalid("Invalid session ticket"))?;
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("Session ticket needs a parent directory"))?;
    semwright_platform_services::private_data_directory(parent)?;
    let temporary = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&temporary)?;
        // Enforce a protected DACL on the newly-created file before writing
        // the bearer token, even when the parent already has a strict DACL.
        semwright_platform_services::protect_owner_only_file(&temporary)?;
        file.write_all(ticket.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(target_os = "windows")]
pub async fn connect_persistent(socket: &Path, ticket: &Path) -> Result<Client> {
    if !ticket.is_absolute() {
        return Err(Error::invalid("Session ticket must be an absolute path"));
    }
    let parent = ticket
        .parent()
        .ok_or_else(|| Error::invalid("Session ticket needs a parent directory"))?;
    semwright_platform_services::private_data_directory(parent)?;
    // File locks are OS-managed and automatically released after a crash.
    // Keep the lock separate from the ticket so atomic rename cannot bypass it.
    let lock_file = windows_ticket_file(&ticket.with_extension("lock"), true)?
        .ok_or_else(|| Error::unavailable("Windows session lock unavailable"))?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if semwright_platform_services::try_lock_session_file(&lock_file)? {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::new(ErrorCode::Timeout, "Session ticket is busy"));
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let session = load_ticket(ticket)?;
    let client = match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Client::connect(socket, session),
    )
    .await
    {
        Ok(Ok(client)) => client,
        Ok(Err(error)) if error.code == ErrorCode::StaleReference => tokio::time::timeout(
            std::time::Duration::from_secs(5),
            Client::connect(socket, None),
        )
        .await
        .map_err(|_| Error::new(ErrorCode::Timeout, "Broker handshake timed out"))??,
        Ok(Err(error)) => return Err(error),
        Err(_) => return Err(Error::new(ErrorCode::Timeout, "Broker handshake timed out")),
    };
    save_ticket(ticket, &client.session)?;
    drop(lock_file);
    Ok(client)
}

#[cfg(all(test, unix))]
mod unix_endpoint_tests {
    use super::*;
    use std::os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixListener,
    };

    #[tokio::test]
    async fn missing_broker_endpoint_reports_actionable_unavailability() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("private-socket-name");
        let error = Client::connect(&socket, None).await.err().unwrap();
        assert_eq!(error.code, ErrorCode::Unavailable, "{error:?}");
        assert!(error.message.to_ascii_lowercase().contains("broker"));
        assert!(error.message.to_ascii_lowercase().contains("config"));
        assert!(!error.message.contains(socket.to_str().unwrap()));
        assert!(error.outcome_known);
    }

    #[tokio::test]
    async fn stale_broker_socket_reports_actionable_unavailability() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("stale.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        drop(listener);
        let error = Client::connect(&socket, None).await.err().unwrap();
        assert_eq!(error.code, ErrorCode::Unavailable, "{error:?}");
        assert!(error.message.to_ascii_lowercase().contains("broker"));
        assert!(!error.message.contains(socket.to_str().unwrap()));
        assert!(error.outcome_known);
    }

    #[tokio::test]
    async fn invalid_broker_endpoint_still_denies_access() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("not-a-socket");
        std::fs::write(&path, b"not a broker").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let error = Client::connect(&path, None).await.err().unwrap();
        assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
        assert!(error.outcome_known);
    }

    #[tokio::test]
    async fn broker_socket_with_unsafe_permissions_still_denies_access() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("unsafe.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = Client::connect(&socket, None).await.err().unwrap();
        assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
        assert!(error.outcome_known);
    }

    #[tokio::test]
    async fn symlink_to_broker_socket_still_denies_access() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("broker.sock");
        let alias = directory.path().join("alias.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&socket, &alias).unwrap();
        let error = Client::connect(&alias, None).await.err().unwrap();
        assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
        assert!(error.outcome_known);
    }

    #[tokio::test]
    async fn secure_live_peer_still_completes_the_broker_handshake() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("broker.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let returned_session = session.clone();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let hello: ClientMessage = read_frame(&mut stream).await.unwrap();
            assert!(matches!(
                hello,
                ClientMessage::Hello {
                    version: PROTOCOL_VERSION,
                    session: None
                }
            ));
            write_frame(
                &mut stream,
                &ServerMessage::Welcome {
                    version: PROTOCOL_VERSION,
                    session: returned_session,
                },
            )
            .await
            .unwrap();
        });
        let client = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            Client::connect(&socket, None),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(client.session, session);
        tokio::time::timeout(std::time::Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }
}

#[cfg(all(test, target_os = "windows"))]
mod windows_ticket_tests {
    use super::*;

    #[test]
    fn default_session_file_is_a_distinct_private_path_per_windows_pipe() {
        let first = default_session_ticket(Path::new(r"\\.\pipe\semwright-test-broker")).unwrap();
        let second =
            default_session_ticket(Path::new(r"\\.\pipe\semwright-test-other-broker")).unwrap();
        assert!(first.is_absolute());
        assert_ne!(first, second);
        assert!(first.starts_with(runtime_directory().unwrap()));
    }

    #[test]
    fn owner_only_ticket_roundtrip_replaces_prior_ticket() {
        let base = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = tempfile::Builder::new()
            .prefix("semwright-win-ticket-")
            .tempdir_in(base)
            .unwrap();
        let path = dir.path().join("lab-mcp.session");
        assert_eq!(load_ticket(&path).unwrap(), None);
        let first = uuid::Uuid::new_v4().to_string();
        save_ticket(&path, &first).unwrap();
        assert_eq!(load_ticket(&path).unwrap(), Some(first));
        let replacement = uuid::Uuid::new_v4().to_string();
        save_ticket(&path, &replacement).unwrap();
        assert_eq!(load_ticket(&path).unwrap(), Some(replacement));
        assert!(save_ticket(&path, "not-a-session").is_err());
    }
}

#[cfg(test)]
mod golden_contract {
    use super::*;
    #[test]
    fn hello_frame_matches_checked_in_golden() {
        let wire = encode(&ClientMessage::Hello {
            version: 1,
            session: None,
        })
        .unwrap();
        let actual: String = wire.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            actual,
            include_str!("../../../tests/golden/hello-v1.frame.hex").trim()
        );
    }
}
