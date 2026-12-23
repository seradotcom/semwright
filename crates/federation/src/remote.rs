//! Owner-configured remote MCP servers reached over Streamable HTTP.
//!
//! A remote upstream runs outside Semwright, so there is no executable to pin or sandbox.
//! What the owner pins instead is the exact endpoint URL and, optionally, the server's
//! reported name and version. The name guards against mistakes; it does not prove who
//! answers, because any server can report any name. Plain `http` is accepted only for
//! loopback addresses, where desktop applications usually expose their own MCP endpoint;
//! everything else must use `https` with the operating system's certificate store.
//! Redirects to another origin are never followed, so a bearer token is only ever sent to
//! the configured origin.
use crate::review::{ToolReview, validate_reviews};
use semwright_platform_services::private_data_directory;
use semwright_types::{Error, ErrorCode, ProviderIdentity, Result, SourceKind};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};
use url::{Host, Url};
use zeroize::Zeroizing;

const MAX_TOKEN_BYTES: u64 = 16 * 1024;

fn default_timeout() -> u64 {
    30_000
}
fn default_enabled() -> bool {
    true
}

/// How Semwright authenticates to a remote upstream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAuth {
    #[default]
    None,
    /// A bearer token kept in its own owner-only file next to the registry, never in the
    /// registry itself and never on a command line.
    Bearer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteUpstreamConfig {
    pub slug: String,
    /// Streamable HTTP endpoint, for example `https://mcp.example.com/mcp` or
    /// `http://127.0.0.1:3845/mcp`.
    pub url: String,
    #[serde(default)]
    pub auth: RemoteAuth,
    pub expected_name: Option<String>,
    pub expected_version: Option<String>,
    #[serde(default = "default_timeout")]
    pub request_timeout_ms: u64,
    /// Definition state only. Enabling never grants the corresponding policy scope.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Owner-reviewed risk per tool. Tools without a matching review ask every time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolReview>,
}

/// True for addresses that never leave this machine.
fn loopback(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(address) => address.is_loopback(),
        Host::Ipv6(address) => address.is_loopback(),
    }
}

/// Parse and check an endpoint URL. Returns the normalized URL.
pub fn validate_remote_url(raw: &str) -> Result<Url> {
    if raw.len() > 2048 || raw.chars().any(char::is_control) {
        return Err(Error::invalid("Remote MCP URL exceeds its bounds"));
    }
    let url = Url::parse(raw).map_err(|_| Error::invalid("Remote MCP URL is not a valid URL"))?;
    let host = url
        .host()
        .ok_or_else(|| Error::invalid("Remote MCP URL has no host"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Remote MCP URL must not carry credentials; use bearer authentication instead",
        ));
    }
    if url.fragment().is_some() {
        return Err(Error::invalid("Remote MCP URL must not have a fragment"));
    }
    match url.scheme() {
        "https" => {}
        "http" if loopback(&host) => {}
        "http" => {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Plain http is accepted only for this computer (localhost, 127.0.0.1 or ::1); use https",
            ));
        }
        _ => {
            return Err(Error::invalid(
                "Remote MCP URL must use https, or http on this computer",
            ));
        }
    }
    Ok(url)
}

/// The endpoint as shown to people: query values may be keys, so they are hidden.
pub fn display_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return "(invalid URL)".into();
    };
    if url.query().is_some() {
        let names: Vec<String> = url
            .query_pairs()
            .map(|(name, value)| {
                // A bare `?key` may be a secret itself.
                if value.is_empty() {
                    "hidden".into()
                } else {
                    name.into_owned()
                }
            })
            .collect();
        url.query_pairs_mut()
            .clear()
            .extend_pairs(names.iter().map(|name| (name, "hidden")));
    }
    url.to_string()
}

/// `scheme://host:port` of an endpoint, used as the provider origin in provenance.
pub fn remote_origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

impl RemoteUpstreamConfig {
    pub fn validate(&self) -> Result<()> {
        ProviderIdentity::external(SourceKind::ExternalMcp, &self.slug, "validation")?;
        validate_remote_url(&self.url)?;
        if self
            .expected_name
            .as_ref()
            .is_some_and(|v| v.is_empty() || v.len() > 128 || v.chars().any(char::is_control))
            || self
                .expected_version
                .as_ref()
                .is_some_and(|v| v.is_empty() || v.len() > 80 || v.chars().any(char::is_control))
            || !(100..=120_000).contains(&self.request_timeout_ms)
        {
            return Err(Error::invalid(
                "Remote MCP configuration exceeds its bounds",
            ));
        }
        validate_reviews(&self.tools)
    }
    pub fn is_loopback(&self) -> bool {
        Url::parse(&self.url)
            .ok()
            .and_then(|url| url.host().map(|host| loopback(&host)))
            .unwrap_or(false)
    }
}

/// Directory that holds remote upstream tokens, next to the registry file.
pub fn secret_directory(registry: &Path) -> Result<PathBuf> {
    Ok(registry
        .parent()
        .ok_or_else(|| Error::invalid("MCP upstream registry has no parent directory"))?
        .join("mcp-upstream-secrets"))
}

fn token_path(registry: &Path, slug: &str) -> Result<PathBuf> {
    ProviderIdentity::external(SourceKind::ExternalMcp, slug, "validation")?;
    Ok(secret_directory(registry)?.join(format!("{slug}.token")))
}

fn check_token(token: &str) -> Result<()> {
    if token.is_empty()
        || token.len() as u64 > MAX_TOKEN_BYTES
        || !token.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(Error::invalid(
            "Bearer token must be printable ASCII without spaces",
        ));
    }
    Ok(())
}

/// Store the bearer token for `slug` in an owner-only file. The token never appears in
/// the registry, command output or audit.
pub fn save_token(registry: &Path, slug: &str, token: &str) -> Result<()> {
    let token = token.trim();
    check_token(token)?;
    let path = token_path(registry, slug)?;
    let directory = secret_directory(registry)?;
    if let Some(parent) = directory.parent()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)?;
    }
    private_data_directory(&directory)?;
    let temp = directory.join(format!(".{slug}.{}.tmp", semwright_types::unique_id()));
    let result = (|| -> Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&temp)?;
        // Before the token is written: the folder's permissions alone are not relied on.
        #[cfg(target_os = "windows")]
        semwright_platform_services::protect_owner_only_file(&temp)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Remove the stored token for `slug`, if any.
pub fn remove_token(registry: &Path, slug: &str) -> Result<bool> {
    let path = token_path(registry, slug)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Read the stored token for `slug`.
pub fn load_token(registry: &Path, slug: &str) -> Result<Zeroizing<String>> {
    let path = token_path(registry, slug)?;
    let directory = secret_directory(registry)?;
    if directory.exists() {
        // Unix refuses a folder others can use; Windows makes it owner-only again.
        private_data_directory(&directory)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::new(
                ErrorCode::NotFound,
                format!(
                    "No bearer token stored for MCP upstream {slug:?}; run `semwright mcp upstream token {slug}`"
                ),
            )
        } else {
            error.into()
        }
    })?;
    let metadata = file.metadata()?;
    #[cfg(unix)]
    if !metadata.is_file()
        || metadata.uid() != semwright_protocol::current_uid()
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.nlink() != 1
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "MCP upstream token must be a single-link owner file with mode 0600",
        ));
    }
    if !metadata.is_file() || metadata.len() > MAX_TOKEN_BYTES {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "MCP upstream token must be a bounded regular file",
        ));
    }
    #[cfg(target_os = "windows")]
    semwright_platform_services::protect_owner_only_file(&path)?;
    let mut token = Zeroizing::new(String::new());
    file.take(MAX_TOKEN_BYTES + 1).read_to_string(&mut token)?;
    let trimmed = Zeroizing::new(token.trim().to_owned());
    check_token(&trimmed)?;
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_need_https_except_on_this_computer() {
        for ok in [
            "https://mcp.example.com/mcp",
            "https://mcp.example.com:8443/v1/mcp?team=a",
            "http://127.0.0.1:3845/mcp",
            "http://localhost:9000/mcp",
            "http://[::1]:7000/mcp",
        ] {
            assert!(validate_remote_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://mcp.example.com/mcp",
            "http://192.168.1.10/mcp",
            "https://user:pass@mcp.example.com/mcp",
            "https://mcp.example.com/mcp#x",
            "ftp://mcp.example.com/mcp",
            "file:///tmp/mcp",
            "not a url",
            "http://localhost.evil.com/mcp",
        ] {
            assert!(validate_remote_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn shown_urls_hide_query_values() {
        assert_eq!(
            display_url("https://mcp.example.com/mcp?api_key=s3cret&team=a"),
            "https://mcp.example.com/mcp?api_key=hidden&team=hidden"
        );
        assert!(!display_url("https://mcp.example.com/mcp?s3cret").contains("s3cret"));
        assert_eq!(
            display_url("http://127.0.0.1:3845/mcp"),
            "http://127.0.0.1:3845/mcp"
        );
    }

    #[test]
    fn origin_is_scheme_host_and_port() {
        let url = validate_remote_url("https://mcp.example.com/a/b?c").unwrap();
        assert_eq!(remote_origin(&url), "https://mcp.example.com");
        let url = validate_remote_url("http://127.0.0.1:3845/mcp").unwrap();
        assert_eq!(remote_origin(&url), "http://127.0.0.1:3845");
    }

    /// Entries of a protected access list as SDDL, which is the same in every language.
    #[cfg(target_os = "windows")]
    fn access(path: &Path, scratch: &Path) -> String {
        let saved = scratch.join("acl.txt");
        let output = std::process::Command::new("icacls")
            .arg(path)
            .arg("/save")
            .arg(&saved)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let units: Vec<u16> = std::fs::read(&saved)
            .unwrap()
            .chunks(2)
            .map(|pair| u16::from_le_bytes([pair[0], *pair.get(1).unwrap_or(&0)]))
            .collect();
        let text = String::from_utf16_lossy(&units);
        text.lines()
            .find_map(|line| line.find("D:").map(|start| line[start..].trim().to_owned()))
            .unwrap_or_else(|| panic!("no access list in {text:?}"))
    }

    #[cfg(target_os = "windows")]
    fn allow_everyone(path: &Path, rights: &str) {
        let output = std::process::Command::new("icacls")
            .arg(path)
            .arg("/grant")
            .arg(format!("*S-1-1-0:{rights}"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    /// Only this account and the system, with nothing inherited from the folder above.
    #[cfg(target_os = "windows")]
    fn assert_owner_only(path: &Path, scratch: &Path) {
        let access = access(path, scratch);
        assert!(access.starts_with("D:P"), "{access}");
        let accounts: std::collections::BTreeSet<_> = access
            .split('(')
            .skip(1)
            .map(|entry| entry.split(')').next().unwrap().rsplit(';').next().unwrap())
            .collect();
        assert_eq!(accounts.len(), 2, "{access}");
        assert!(accounts.contains("SY"), "{access}");
        assert!(!accounts.contains("WD"), "{access}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn tokens_are_owner_only_in_a_folder_everyone_can_read() {
        let root = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        allow_everyone(root.path(), "(OI)(CI)R");
        let probe = root.path().join("probe");
        std::fs::write(&probe, b"x").unwrap();
        assert!(access(&probe, scratch.path()).contains(";;;WD)"));

        let registry = root.path().join("mcp-upstreams.toml");
        save_token(&registry, "figma", "secret-token").unwrap();
        let directory = secret_directory(&registry).unwrap();
        let path = token_path(&registry, "figma").unwrap();
        assert_owner_only(&directory, scratch.path());
        assert_owner_only(&path, scratch.path());
        assert_eq!(
            load_token(&registry, "figma").unwrap().as_str(),
            "secret-token"
        );

        // A token that was readable by others is closed again before it is used.
        allow_everyone(&path, "R");
        load_token(&registry, "figma").unwrap();
        assert_owner_only(&path, scratch.path());
    }

    #[cfg(unix)]
    #[test]
    fn tokens_live_in_owner_only_files() {
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let registry = root.path().join("mcp-upstreams.toml");
        assert!(load_token(&registry, "figma").is_err());
        assert!(save_token(&registry, "figma", "has space").is_err());
        save_token(&registry, "figma", " secret-token\n").unwrap();
        assert_eq!(
            load_token(&registry, "figma").unwrap().as_str(),
            "secret-token"
        );
        let path = token_path(&registry, "figma").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_token(&registry, "figma").is_err());
        assert!(remove_token(&registry, "figma").unwrap());
        assert!(!remove_token(&registry, "figma").unwrap());
        assert!(token_path(&registry, "../x").is_err());
    }
}
