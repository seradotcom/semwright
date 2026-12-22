//! Authenticated Blender bridge. The add-on dispatches only on Blender's main thread.
//!
//! Two transports carry the same bounded length-prefixed JSON framing:
//! - Linux keeps the peer-credentialed Unix socket (protocol 1) whenever it exists.
//! - Every host (and Linux without the socket) uses loopback TCP on exactly `127.0.0.1`. A
//!   private endpoint file names the ephemeral port and a per-registration token, and both
//!   sides prove possession of that token with HMAC-SHA256 before any command (protocol 2).
//!
//! After the handshake both transports carry exactly one `execute` per connection.
use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use semwright_backend_api::{Backend, Context};
#[cfg(unix)]
use semwright_protocol::current_uid;
#[cfg(target_os = "linux")]
use semwright_protocol::validate_peer;
use semwright_protocol::{read_frame, write_frame};
use semwright_types::*;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    ffi::OsString,
    io::Read,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};
#[cfg(target_os = "linux")]
use tokio::net::UnixStream;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};

/// Test and packaging override for the directory holding `bridge.json`.
pub const ENDPOINT_DIR_ENV: &str = "SEMWRIGHT_BLENDER_ENDPOINT_DIR";
const ENDPOINT_FILE_NAME: &str = "bridge.json";
const MAX_ENDPOINT_BYTES: u64 = 4096;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const LOOPBACK_PROTOCOL: u32 = 2;
const LOOPBACK_HOST: &str = "127.0.0.1";
const SERVER_LABEL: &str = "semwright-blender/server\n";
const CLIENT_LABEL: &str = "semwright-blender/client\n";
const NONCE_HEX_LEN: usize = 32;
const TOKEN_HEX_LEN: usize = 64;
const PROOF_HEX_LEN: usize = 64;
const REMEDIATION: &str = "Run `semwright blender launch` to start Blender with the Semwright add-on and its local bridge";

type HmacSha256 = Hmac<Sha256>;

/// Where the broker reaches the add-on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// Linux peer-credentialed socket (protocol 1).
    #[cfg(target_os = "linux")]
    Unix(PathBuf),
    /// Private endpoint file describing a `127.0.0.1` listener (protocol 2).
    Loopback(PathBuf),
}

/// Validated contents of the add-on's endpoint file. The token is never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct LoopbackEndpoint {
    pub port: u16,
    pub pid: u32,
    token: [u8; 32],
}
impl std::fmt::Debug for LoopbackEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopbackEndpoint")
            .field("port", &self.port)
            .field("pid", &self.pid)
            .field("token", &"<redacted>")
            .finish()
    }
}
impl LoopbackEndpoint {
    pub fn address(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.port))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointDocument {
    version: u32,
    transport: String,
    host: String,
    port: u32,
    pid: u32,
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Challenge {
    #[serde(rename = "type")]
    kind: String,
    protocol: u32,
    server_nonce: String,
    server_proof: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    #[serde(rename = "type")]
    kind: String,
    protocol: u32,
    name: String,
}

enum BridgeStream {
    #[cfg(target_os = "linux")]
    Unix(UnixStream),
    Tcp(TcpStream),
}

pub struct Blender {
    #[cfg(target_os = "linux")]
    socket: Option<PathBuf>,
    endpoint_file: Option<PathBuf>,
}
impl Blender {
    /// `socket` is honoured only on Linux. `endpoint_file` defaults per OS when absent;
    /// the default is resolved at connection time so a missing home directory cannot
    /// prevent the broker from starting.
    pub fn new(socket: Option<PathBuf>, endpoint_file: Option<PathBuf>) -> Self {
        #[cfg(not(target_os = "linux"))]
        let _ = socket;
        Self {
            #[cfg(target_os = "linux")]
            socket,
            endpoint_file,
        }
    }

    /// The transport the next connection will use.
    pub fn endpoint(&self) -> Result<Endpoint> {
        #[cfg(target_os = "linux")]
        {
            if let Some(socket) = &self.socket
                && std::fs::symlink_metadata(socket).is_ok()
            {
                return Ok(Endpoint::Unix(socket.clone()));
            }
        }
        match &self.endpoint_file {
            Some(file) => Ok(Endpoint::Loopback(file.clone())),
            None => default_endpoint_file().map(Endpoint::Loopback),
        }
    }

    async fn connect(&self) -> Result<BridgeStream> {
        match self.endpoint()? {
            #[cfg(target_os = "linux")]
            Endpoint::Unix(socket) => connect_unix(&socket).await.map(BridgeStream::Unix),
            Endpoint::Loopback(file) => connect_loopback(&file).await.map(BridgeStream::Tcp),
        }
    }
}

#[cfg(target_os = "linux")]
async fn connect_unix(socket: &Path) -> Result<UnixStream> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let meta = std::fs::symlink_metadata(socket).map_err(|_| {
        Error::unavailable(format!("Blender add-on socket is absent. {REMEDIATION}"))
    })?;
    if !meta.file_type().is_socket() || meta.uid() != current_uid() || meta.mode() & 0o777 != 0o600
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Blender socket must be owned by this user and mode 0600",
        ));
    }
    let mut stream = UnixStream::connect(socket).await?;
    validate_peer(&stream)?;
    write_frame(&mut stream, &json!({"type":"hello","protocol":1})).await?;
    let hello: Value = read_frame(&mut stream).await?;
    if hello.get("type").and_then(Value::as_str) != Some("ready")
        || hello.get("protocol").and_then(Value::as_u64) != Some(1)
    {
        return Err(Error::new(
            ErrorCode::PluginProtocolError,
            "Blender protocol handshake failed",
        ));
    }
    Ok(stream)
}

async fn connect_loopback(file: &Path) -> Result<TcpStream> {
    let endpoint = read_endpoint_file(file)?;
    let mut stream =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(endpoint.address()))
            .await
            .map_err(|_| Error::new(ErrorCode::Timeout, "Blender bridge connection timed out"))?
            .map_err(|_| {
                Error::unavailable(format!(
                    "Blender bridge is not accepting connections. {REMEDIATION}"
                ))
            })?;
    // Frames are small request/response pairs; latency matters more than coalescing.
    let _ = stream.set_nodelay(true);
    authenticate(&mut stream, &endpoint.token).await?;
    Ok(stream)
}

/// Default endpoint file for this OS, honouring [`ENDPOINT_DIR_ENV`].
pub fn default_endpoint_file() -> Result<PathBuf> {
    endpoint_file_from_env(process_env)
}

fn process_env(key: &str) -> Option<OsString> {
    std::env::var_os(key)
}

fn endpoint_file_from_env(var: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    let read = |key: &str| -> Result<Option<PathBuf>> {
        match var(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
        {
            Some(path) if path.is_absolute() => Ok(Some(path)),
            Some(_) => Err(Error::invalid(format!(
                "{key} must be an absolute path for the Blender bridge endpoint"
            ))),
            None => Ok(None),
        }
    };
    if let Some(directory) = read(ENDPOINT_DIR_ENV)? {
        return Ok(directory.join(ENDPOINT_FILE_NAME));
    }
    #[cfg(target_os = "windows")]
    let directory = read("LOCALAPPDATA")?
        .ok_or_else(|| Error::unavailable("LOCALAPPDATA is required for the Blender bridge"))?
        .join("Semwright")
        .join("blender");
    #[cfg(target_os = "macos")]
    let directory = read("HOME")?
        .ok_or_else(|| Error::unavailable("HOME is required for the Blender bridge"))?
        .join("Library")
        .join("Application Support")
        .join("Semwright")
        .join("blender");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let directory = match read("XDG_STATE_HOME")? {
        Some(state) => state,
        None => read("HOME")?
            .ok_or_else(|| Error::unavailable("HOME is required for the Blender bridge"))?
            .join(".local")
            .join("state"),
    }
    .join("semwright")
    .join("blender");
    Ok(directory.join(ENDPOINT_FILE_NAME))
}

fn read_endpoint_file(path: &Path) -> Result<LoopbackEndpoint> {
    if !path.is_absolute() {
        return Err(Error::invalid(
            "Blender bridge endpoint file path must be absolute",
        ));
    }
    parse_endpoint(&read_private_endpoint(path)?)
}

fn open_error(error: std::io::Error) -> Error {
    if error.kind() == std::io::ErrorKind::NotFound {
        Error::unavailable(format!(
            "Blender bridge endpoint file is absent. {REMEDIATION}"
        ))
    } else {
        Error::new(
            ErrorCode::PermissionDenied,
            "Blender bridge endpoint file could not be opened safely",
        )
    }
}

fn read_bounded(file: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(MAX_ENDPOINT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_ENDPOINT_BYTES {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Blender bridge endpoint file is empty or exceeds 4 KiB",
        ));
    }
    Ok(bytes)
}

#[cfg(unix)]
fn read_private_endpoint(path: &Path) -> Result<Vec<u8>> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(open_error)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != current_uid()
        || meta.mode() & 0o777 != 0o600
        || meta.nlink() != 1
        || meta.len() > MAX_ENDPOINT_BYTES
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Blender bridge endpoint file must be a single-link regular file owned by this user with mode 0600",
        ));
    }
    read_bounded(file)
}

#[cfg(target_os = "windows")]
fn read_private_endpoint(path: &Path) -> Result<Vec<u8>> {
    if !within_user_profile(path) {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Blender bridge endpoint file must live under the current user's profile",
        ));
    }
    std::fs::symlink_metadata(path).map_err(open_error)?;
    // Owner (current user, SYSTEM or Administrators), DACL without other readers or writers,
    // no reparse points, single link and the size budget are all enforced by handle, and the
    // bytes come from that same handle, so the file is never reopened by path after the checks.
    let bytes = semwright_platform_services::read_private_data_file(path, MAX_ENDPOINT_BYTES)?;
    read_bounded(bytes.as_slice())
}

#[cfg(not(any(unix, target_os = "windows")))]
fn read_private_endpoint(_path: &Path) -> Result<Vec<u8>> {
    Err(Error::new(
        ErrorCode::Unsupported,
        "The Blender bridge is unavailable on this platform",
    ))
}

#[cfg(target_os = "windows")]
fn within_user_profile(path: &Path) -> bool {
    ["LOCALAPPDATA", "USERPROFILE", ENDPOINT_DIR_ENV]
        .into_iter()
        .filter_map(process_env)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .any(|root| path_within(path, &root))
}

/// Case-insensitive, component-wise containment for Windows paths. Dot components are refused
/// so a lexical prefix can never be escaped.
#[cfg(target_os = "windows")]
fn path_within(path: &Path, root: &Path) -> bool {
    use std::path::Component;
    if path
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return false;
    }
    let lower = |value: &Path| -> Vec<String> {
        value
            .components()
            .map(|component| component.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let (path, root) = (lower(path), lower(root));
    path.len() > root.len() && path.starts_with(&root)
}

/// Strict parse of `bridge.json`: exact key set, no duplicates, loopback host only.
pub fn parse_endpoint(bytes: &[u8]) -> Result<LoopbackEndpoint> {
    let malformed = || {
        Error::new(
            ErrorCode::PluginProtocolError,
            "Blender bridge endpoint file is malformed",
        )
    };
    if bytes.is_empty() || bytes.len() as u64 > MAX_ENDPOINT_BYTES {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Blender bridge endpoint file is empty or exceeds 4 KiB",
        ));
    }
    let document: EndpointDocument = serde_json::from_slice(bytes).map_err(|_| malformed())?;
    if document.version != LOOPBACK_PROTOCOL
        || document.transport != "tcp"
        || document.pid == 0
        || !is_lower_hex(&document.token, TOKEN_HEX_LEN)
    {
        return Err(malformed());
    }
    if document.host != LOOPBACK_HOST {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Blender bridge endpoint must listen on 127.0.0.1 only",
        ));
    }
    let port = u16::try_from(document.port)
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(malformed)?;
    let mut token = [0u8; 32];
    hex::decode_to_slice(&document.token, &mut token).map_err(|_| malformed())?;
    Ok(LoopbackEndpoint {
        port,
        pid: document.pid,
        token,
    })
}

fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn handshake_failed() -> Error {
    Error::new(
        ErrorCode::PluginProtocolError,
        "Blender bridge protocol 2 handshake failed",
    )
}

/// Mutual protocol-2 authentication, bounded by the handshake timeout.
async fn authenticate<S>(stream: &mut S, token: &[u8; 32]) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(stream, token))
        .await
        .map_err(|_| Error::new(ErrorCode::Timeout, "Blender bridge handshake timed out"))?
}

async fn handshake<S>(stream: &mut S, token: &[u8; 32]) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let client_nonce = random_hex(NONCE_HEX_LEN / 2)?;
    write_frame(
        stream,
        &json!({"type":"hello","protocol":LOOPBACK_PROTOCOL,"client_nonce":client_nonce}),
    )
    .await?;
    let challenge: Challenge = read_frame(stream).await.map_err(|_| handshake_failed())?;
    if challenge.kind != "challenge"
        || challenge.protocol != LOOPBACK_PROTOCOL
        || !is_lower_hex(&challenge.server_nonce, NONCE_HEX_LEN)
        || challenge.server_nonce == client_nonce
        || !is_lower_hex(&challenge.server_proof, PROOF_HEX_LEN)
    {
        return Err(handshake_failed());
    }
    let expected = server_proof(token, &client_nonce, &challenge.server_nonce)?;
    if !constant_time_eq(expected.as_bytes(), challenge.server_proof.as_bytes()) {
        // Send nothing further: an impostor learns no client proof.
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Blender bridge did not prove possession of the endpoint token",
        ));
    }
    let proof = client_proof(token, &challenge.server_nonce, &client_nonce)?;
    write_frame(stream, &json!({"type":"auth","client_proof":proof})).await?;
    let ready: Ready = read_frame(stream).await.map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Blender bridge refused the broker's authentication",
        )
    })?;
    if ready.kind != "ready" || ready.protocol != LOOPBACK_PROTOCOL || ready.name != "blender" {
        return Err(handshake_failed());
    }
    Ok(())
}

fn server_proof(token: &[u8], client_nonce: &str, server_nonce: &str) -> Result<String> {
    hmac_hex(token, &[SERVER_LABEL, client_nonce, "\n", server_nonce])
}

fn client_proof(token: &[u8], server_nonce: &str, client_nonce: &str) -> Result<String> {
    hmac_hex(token, &[CLIENT_LABEL, server_nonce, "\n", client_nonce])
}

fn hmac_hex(key: &[u8], parts: &[&str]) -> Result<String> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|_| Error::new(ErrorCode::Internal, "HMAC initialization failed"))?;
    for part in parts {
        mac.update(part.as_bytes());
    }
    Ok(hex::encode(mac.finalize().into_bytes()))
}

fn random_hex(bytes: usize) -> Result<String> {
    let mut out = vec![0u8; bytes];
    getrandom::fill(&mut out)
        .map_err(|_| Error::new(ErrorCode::Internal, "Secure random source unavailable"))?;
    Ok(hex::encode(out))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn dispatch<S>(stream: &mut S, ctx: &Context, command: &str, args: &Value) -> Result<Value>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let id = unique_id();
    write_frame(
        stream,
        &json!({"type":"execute","id":id,"command":command,"args":args}),
    )
    .await?;
    // Once dispatched, cancellation cannot rewind Blender. Never retry a lost mutation.
    let response: Value = tokio::select! {
        _=ctx.cancellation.cancelled()=>return Err(Error::new(ErrorCode::Cancelled,"Blender action cancelled; application may already have applied it").uncertain()),
        r=read_frame(stream)=>r.map_err(Error::uncertain)?,
    };
    if response.get("id").and_then(Value::as_str) != Some(id.as_str()) {
        return Err(Error::new(
            ErrorCode::PluginProtocolError,
            "Blender response id mismatch",
        )
        .uncertain());
    }
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        response
            .get("data")
            .cloned()
            .filter(Value::is_object)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::PluginProtocolError,
                    "Blender response must contain an object",
                )
                .uncertain()
            })
    } else {
        let code = response
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("BackendFailed");
        // A save refused before writing anything carries one fixed reason and a known outcome.
        if code == "Conflict"
            && let Some(refusal) = response
                .pointer("/error/file")
                .and_then(|reason| serde_json::from_value::<FileRefusal>(reason.clone()).ok())
        {
            let mut refusal = refusal.into_error();
            refusal.file_refusal = None;
            return Err(refusal);
        }
        let error = match code {
            "NotFound" => ErrorCode::NotFound,
            "Conflict" => ErrorCode::Conflict,
            "InvalidArgument" => ErrorCode::InvalidArgument,
            "PolicyDenied" => ErrorCode::PolicyDenied,
            "Unsupported" => ErrorCode::Unsupported,
            _ => ErrorCode::BackendFailed,
        };
        Err(Error::new(
            error,
            "Blender rejected or failed the typed action; host details are redacted",
        )
        .uncertain())
    }
}

#[async_trait]
impl Backend for Blender {
    fn name(&self) -> &'static str {
        "blender"
    }
    fn supports(&self, command: &str) -> bool {
        command.starts_with("blender.")
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| "blender.observe".to_owned())
    }
    async fn probe(&self) -> Vec<Feature> {
        let available = matches!(
            tokio::time::timeout(PROBE_TIMEOUT, self.connect()).await,
            Ok(Ok(_))
        );
        vec![Feature {
            backend: self.name().into(),
            capability: "blender.observe".into(),
            status: if available {
                CapabilityStatus::Experimental
            } else {
                CapabilityStatus::Unavailable
            },
            reason: if available {
                "Add-on handshake succeeded; live application acceptance remains separate"
            } else {
                "Blender add-on not reachable"
            }
            .into(),
            remediation: REMEDIATION.into(),
        }]
    }
    async fn execute(&self, ctx: &Context, command: &str, args: &Value) -> Result<Value> {
        ctx.check_cancelled()?;
        match self.connect().await? {
            #[cfg(target_os = "linux")]
            BridgeStream::Unix(mut stream) => dispatch(&mut stream, ctx, command, args).await,
            BridgeStream::Tcp(mut stream) => dispatch(&mut stream, ctx, command, args).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    const TOKEN_HEX: &str = "0000000000000000000000000000000000000000000000000000000000000000";

    fn document(overrides: &[(&str, Value)]) -> Vec<u8> {
        let mut value = json!({
            "version": 2,
            "transport": "tcp",
            "host": "127.0.0.1",
            "port": 54321,
            "pid": 1234,
            "token": "ab".repeat(32),
        });
        for (key, replacement) in overrides {
            if replacement.is_null() {
                if let Some(object) = value.as_object_mut() {
                    object.remove(*key);
                }
            } else {
                value[*key] = replacement.clone();
            }
        }
        serde_json::to_vec(&value).unwrap_or_default()
    }

    #[test]
    fn shared_hmac_vector_matches_the_python_add_on() {
        let token = [0u8; 32];
        let client_nonce = "11".repeat(16);
        let server_nonce = "22".repeat(16);
        assert_eq!(
            server_proof(&token, &client_nonce, &server_nonce)
                .ok()
                .as_deref(),
            Some("c41752d2d8d0dda60ef2f71629cde3cb875c2859e5b4bcdebeaf229fa561247e")
        );
        assert_eq!(
            client_proof(&token, &server_nonce, &client_nonce)
                .ok()
                .as_deref(),
            Some("3ad19b57964b8e1d4cbdeb29a2c3526fa62111a19fcd1dfd4d6a8ef4d7522b89")
        );
        let mut decoded = [0xffu8; 32];
        assert!(hex::decode_to_slice(TOKEN_HEX, &mut decoded).is_ok());
        assert_eq!(decoded, token);
    }

    #[test]
    fn accepts_a_well_formed_endpoint() {
        let endpoint = parse_endpoint(&document(&[]));
        assert!(endpoint.is_ok(), "{endpoint:?}");
        if let Ok(endpoint) = endpoint {
            assert_eq!(endpoint.port, 54321);
            assert_eq!(endpoint.pid, 1234);
            assert_eq!(endpoint.token, [0xab; 32]);
            assert_eq!(
                endpoint.address(),
                SocketAddr::from(([127, 0, 0, 1], 54321))
            );
            assert!(!format!("{endpoint:?}").contains("abab"));
        }
    }

    #[test]
    fn rejects_malformed_or_unsafe_endpoints() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("extra key", document(&[("extra", json!(1))])),
            ("missing token", document(&[("token", Value::Null)])),
            ("missing pid", document(&[("pid", Value::Null)])),
            ("version 1", document(&[("version", json!(1))])),
            ("unix transport", document(&[("transport", json!("unix"))])),
            ("localhost name", document(&[("host", json!("localhost"))])),
            ("other loopback", document(&[("host", json!("127.0.0.2"))])),
            ("wildcard", document(&[("host", json!("0.0.0.0"))])),
            ("port zero", document(&[("port", json!(0))])),
            ("port too large", document(&[("port", json!(65536))])),
            ("negative port", document(&[("port", json!(-1))])),
            ("string port", document(&[("port", json!("54321"))])),
            ("pid zero", document(&[("pid", json!(0))])),
            ("uppercase token", document(&[("token", json!("AB".repeat(32)))])),
            ("short token", document(&[("token", json!("ab".repeat(31)))])),
            ("non-hex token", document(&[("token", json!("zz".repeat(32)))])),
            (
                "duplicate key",
                format!(
                    r#"{{"version":2,"transport":"tcp","host":"127.0.0.1","host":"127.0.0.1","port":1,"pid":1,"token":"{}"}}"#,
                    "ab".repeat(32)
                )
                .into_bytes(),
            ),
            ("array", b"[]".to_vec()),
            ("empty", Vec::new()),
            ("oversize", vec![b' '; 4097]),
        ];
        for (name, bytes) in cases {
            assert!(parse_endpoint(&bytes).is_err(), "{name} must be rejected");
        }
    }

    #[test]
    fn endpoint_override_must_be_absolute() {
        let relative = endpoint_file_from_env(|key| {
            (key == ENDPOINT_DIR_ENV).then(|| OsString::from("relative/dir"))
        });
        assert!(relative.is_err());
        let root = std::env::temp_dir();
        let resolved = endpoint_file_from_env(|key| {
            (key == ENDPOINT_DIR_ENV).then(|| root.clone().into_os_string())
        });
        assert_eq!(resolved.ok(), Some(root.join("bridge.json")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_default_endpoint_follows_xdg_state() {
        let state = endpoint_file_from_env(|key| match key {
            "XDG_STATE_HOME" => Some(OsString::from("/state")),
            "HOME" => Some(OsString::from("/home/user")),
            _ => None,
        });
        assert_eq!(
            state.ok(),
            Some(PathBuf::from("/state/semwright/blender/bridge.json"))
        );
        let home =
            endpoint_file_from_env(|key| (key == "HOME").then(|| OsString::from("/home/user")));
        assert_eq!(
            home.ok(),
            Some(PathBuf::from(
                "/home/user/.local/state/semwright/blender/bridge.json"
            ))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_default_endpoint_uses_application_support() {
        let resolved =
            endpoint_file_from_env(|key| (key == "HOME").then(|| OsString::from("/Users/user")));
        assert_eq!(
            resolved.ok(),
            Some(PathBuf::from(
                "/Users/user/Library/Application Support/Semwright/blender/bridge.json"
            ))
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_default_endpoint_uses_local_app_data() {
        let resolved = endpoint_file_from_env(|key| {
            (key == "LOCALAPPDATA").then(|| OsString::from(r"C:\Users\user\AppData\Local"))
        });
        assert_eq!(
            resolved.ok(),
            Some(PathBuf::from(
                r"C:\Users\user\AppData\Local\Semwright\blender\bridge.json"
            ))
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_profile_containment_is_component_wise() {
        let root = Path::new(r"C:\Users\user\AppData\Local");
        assert!(path_within(
            Path::new(r"c:\users\user\appdata\local\Semwright\blender\bridge.json"),
            root
        ));
        assert!(!path_within(
            Path::new(r"C:\Users\user\AppData\LocalOther\bridge.json"),
            root
        ));
        assert!(!path_within(
            Path::new(r"C:\Users\user\AppData\Local\..\..\x\bridge.json"),
            root
        ));
        assert!(!path_within(root, root));
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Server {
        Honest,
        WrongServerProof,
        RejectClientProof,
    }

    /// Minimal protocol-2 server. Returns whether it received a valid `auth` frame.
    async fn serve(listener: TcpListener, token: [u8; 32], mode: Server) -> Result<bool> {
        let (mut stream, _) = listener.accept().await?;
        let hello: Value = read_frame(&mut stream).await?;
        let client_nonce = hello
            .get("client_nonce")
            .and_then(Value::as_str)
            .filter(|nonce| is_lower_hex(nonce, NONCE_HEX_LEN))
            .ok_or_else(handshake_failed)?
            .to_owned();
        if hello.get("type").and_then(Value::as_str) != Some("hello")
            || hello.get("protocol").and_then(Value::as_u64) != Some(2)
            || hello.as_object().map(serde_json::Map::len) != Some(3)
        {
            return Err(handshake_failed());
        }
        let server_nonce = random_hex(16)?;
        let proof_key = if mode == Server::WrongServerProof {
            [0x55u8; 32]
        } else {
            token
        };
        let proof = server_proof(&proof_key, &client_nonce, &server_nonce)?;
        write_frame(
            &mut stream,
            &json!({"type":"challenge","protocol":2,"server_nonce":server_nonce,"server_proof":proof}),
        )
        .await?;
        let auth: Value = match read_frame(&mut stream).await {
            Ok(auth) => auth,
            // The client hung up without proving anything.
            Err(_) => return Ok(false),
        };
        let verify_key = if mode == Server::RejectClientProof {
            [0x66u8; 32]
        } else {
            token
        };
        let expected = client_proof(&verify_key, &server_nonce, &client_nonce)?;
        let received = auth
            .get("client_proof")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if auth.get("type").and_then(Value::as_str) != Some("auth")
            || auth.as_object().map(serde_json::Map::len) != Some(2)
            || !constant_time_eq(expected.as_bytes(), received.as_bytes())
        {
            // Close without responding.
            return Ok(false);
        }
        write_frame(
            &mut stream,
            &json!({"type":"ready","protocol":2,"name":"blender"}),
        )
        .await?;
        Ok(true)
    }

    async fn connect_and_authenticate(address: SocketAddr, token: [u8; 32]) -> Result<()> {
        let mut stream = TcpStream::connect(address).await?;
        // The stream drops on return, so a refusing server observes EOF.
        authenticate(&mut stream, &token).await
    }

    async fn run(mode: Server) -> (Result<()>, Result<bool>) {
        let token = [0x42u8; 32];
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
            Ok(listener) => listener,
            Err(error) => return (Err(error.into()), Ok(false)),
        };
        let address = match listener.local_addr() {
            Ok(address) => address,
            Err(error) => return (Err(error.into()), Ok(false)),
        };
        let server = tokio::spawn(serve(listener, token, mode));
        let client = connect_and_authenticate(address, token).await;
        let served = server
            .await
            .unwrap_or_else(|_| Err(Error::new(ErrorCode::Internal, "test server panicked")));
        (client, served)
    }

    #[tokio::test]
    async fn honest_server_completes_mutual_authentication() {
        let (client, served) = run(Server::Honest).await;
        assert!(client.is_ok(), "{client:?}");
        assert_eq!(served.ok(), Some(true));
    }

    #[tokio::test]
    async fn impostor_server_proof_is_refused_before_any_client_proof() {
        let (client, served) = run(Server::WrongServerProof).await;
        assert_eq!(
            client.err().map(|error| error.code),
            Some(ErrorCode::PermissionDenied)
        );
        // The server never received an auth frame.
        assert_eq!(served.ok(), Some(false));
    }

    #[tokio::test]
    async fn rejected_client_proof_is_refused() {
        let (client, served) = run(Server::RejectClientProof).await;
        assert_eq!(
            client.err().map(|error| error.code),
            Some(ErrorCode::PermissionDenied)
        );
        assert_eq!(served.ok(), Some(false));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn loopback_connect_reads_a_private_endpoint_file() {
        use std::os::unix::fs::PermissionsExt;
        let token = [0x42u8; 32];
        let Ok(directory) = tempfile::tempdir() else {
            return;
        };
        let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await else {
            return;
        };
        let Ok(address) = listener.local_addr() else {
            return;
        };
        let path = directory.path().join("bridge.json");
        let body = json!({
            "version": 2, "transport": "tcp", "host": "127.0.0.1",
            "port": address.port(), "pid": 1, "token": hex::encode(token),
        });
        assert!(std::fs::write(&path, body.to_string()).is_ok());
        assert!(std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).is_ok());
        let loose = connect_loopback(&path).await;
        assert_eq!(
            loose.err().map(|error| error.code),
            Some(ErrorCode::PermissionDenied)
        );
        assert!(std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).is_ok());
        let server = tokio::spawn(serve(listener, token, Server::Honest));
        let connected = connect_loopback(&path).await;
        assert!(connected.is_ok(), "{:?}", connected.err());
        drop(connected);
        assert!(matches!(server.await, Ok(Ok(true))));
        let missing = connect_loopback(&directory.path().join("absent.json")).await;
        assert_eq!(
            missing.err().map(|error| error.code),
            Some(ErrorCode::Unavailable)
        );
    }
}
