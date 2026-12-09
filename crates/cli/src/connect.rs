//! `semwright connect`: register the installed `semwright-mcp` in an MCP client.
//!
//! This is an explicit owner command, separate from `semwright setup`, and it
//! is never reachable by agents (no broker command exists for it). It edits only
//! the `semwright` entry of the chosen client's MCP configuration, keeps every
//! other entry, writes a timestamped backup before changing an existing file,
//! refuses symlinks and files it cannot parse, and replaces the file atomically.
use semwright_types::*;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub const SERVER_NAME: &str = "semwright";
/// Arguments every client entry passes to `semwright-mcp`.
pub const MCP_ARGS: [&str; 1] = ["--start-broker"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum ClientKind {
    /// Claude Desktop (claude_desktop_config.json)
    ClaudeDesktop,
    /// Claude Code (user scope, ~/.claude.json)
    ClaudeCode,
    /// Cursor (~/.cursor/mcp.json)
    Cursor,
    /// VS Code user MCP configuration (User/mcp.json)
    Vscode,
    /// Windsurf (~/.codeium/windsurf/mcp_config.json)
    Windsurf,
    /// OpenAI Codex CLI (~/.codex/config.toml)
    Codex,
    /// Gemini CLI (~/.gemini/settings.json)
    Gemini,
}

impl ClientKind {
    pub const ALL: [ClientKind; 7] = [
        ClientKind::ClaudeDesktop,
        ClientKind::ClaudeCode,
        ClientKind::Cursor,
        ClientKind::Vscode,
        ClientKind::Windsurf,
        ClientKind::Codex,
        ClientKind::Gemini,
    ];
    pub fn slug(self) -> &'static str {
        match self {
            ClientKind::ClaudeDesktop => "claude-desktop",
            ClientKind::ClaudeCode => "claude-code",
            ClientKind::Cursor => "cursor",
            ClientKind::Vscode => "vscode",
            ClientKind::Windsurf => "windsurf",
            ClientKind::Codex => "codex",
            ClientKind::Gemini => "gemini",
        }
    }
    fn format(self) -> Format {
        match self {
            ClientKind::Vscode => Format::JsonServers,
            ClientKind::Codex => Format::CodexToml,
            _ => Format::JsonMcpServers,
        }
    }
    fn restart_hint(self) -> &'static str {
        match self {
            ClientKind::ClaudeDesktop => "Quit and reopen Claude Desktop.",
            ClientKind::ClaudeCode => "Start a new Claude Code session.",
            ClientKind::Cursor => "Reload Cursor or toggle the server in Settings > MCP.",
            ClientKind::Vscode => "Run 'MCP: List Servers' in VS Code and start semwright.",
            ClientKind::Windsurf => "Refresh MCP servers in Windsurf.",
            ClientKind::Codex => "Start a new Codex session.",
            ClientKind::Gemini => "Start a new Gemini CLI session.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    JsonMcpServers,
    JsonServers,
    CodexToml,
}

/// Per-user base directories, injectable for tests.
#[derive(Clone, Debug)]
pub struct Roots {
    pub home: PathBuf,
    /// macOS `~/Library/Application Support`, Windows `%APPDATA%`, Linux `$XDG_CONFIG_HOME`.
    pub app_config: PathBuf,
    /// Windows `%LOCALAPPDATA%`, where the Microsoft Store build of Claude Desktop
    /// keeps its configuration instead of `%APPDATA%\Claude`.
    pub local_app_data: Option<PathBuf>,
}

impl Roots {
    pub fn from_env() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| Error::unavailable("An absolute HOME/USERPROFILE is required"))?;
        #[cfg(target_os = "macos")]
        let app_config = home.join("Library/Application Support");
        #[cfg(target_os = "windows")]
        let app_config = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| Error::unavailable("An absolute APPDATA is required"))?;
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let app_config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        #[cfg(target_os = "windows")]
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        #[cfg(not(target_os = "windows"))]
        let local_app_data = None;
        Ok(Self {
            home,
            app_config,
            local_app_data,
        })
    }

    pub fn config_path(&self, client: ClientKind) -> PathBuf {
        match client {
            ClientKind::ClaudeDesktop => self
                .store_claude_desktop_dir()
                .unwrap_or_else(|| self.app_config.join("Claude"))
                .join("claude_desktop_config.json"),
            ClientKind::ClaudeCode => self.home.join(".claude.json"),
            ClientKind::Cursor => self.home.join(".cursor").join("mcp.json"),
            ClientKind::Vscode => self.app_config.join("Code").join("User").join("mcp.json"),
            ClientKind::Windsurf => self
                .home
                .join(".codeium")
                .join("windsurf")
                .join("mcp_config.json"),
            ClientKind::Codex => self.home.join(".codex").join("config.toml"),
            ClientKind::Gemini => self.home.join(".gemini").join("settings.json"),
        }
    }

    /// The Microsoft Store (MSIX) build of Claude Desktop does not read
    /// `%APPDATA%\Claude`. Use its own data directory when exactly one exists.
    fn store_claude_desktop_dir(&self) -> Option<PathBuf> {
        let local = self.local_app_data.as_ref()?;
        let single = |parent: PathBuf, prefix: &str, suffix: &[&str]| -> Option<PathBuf> {
            let mut found = std::fs::read_dir(parent)
                .ok()?
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry.file_name().to_string_lossy().starts_with(prefix)
                        && entry.file_type().is_ok_and(|kind| kind.is_dir())
                })
                .map(|entry| {
                    suffix
                        .iter()
                        .fold(entry.path(), |path, part| path.join(part))
                })
                .filter(|path| path.is_dir());
            let first = found.next()?;
            found.next().is_none().then_some(first)
        };
        single(local.join("Claude-Data"), "claude_", &[]).or_else(|| {
            single(
                local.join("Packages"),
                "Claude_",
                &["LocalCache", "Roaming", "Claude"],
            )
        })
    }

    /// A client counts as installed when its own configuration directory exists.
    pub fn detected(&self, client: ClientKind) -> bool {
        match client {
            ClientKind::ClaudeCode => {
                self.home.join(".claude.json").is_file() || self.home.join(".claude").is_dir()
            }
            _ => self
                .config_path(client)
                .parent()
                .is_some_and(|parent| parent.is_dir()),
        }
    }
}

fn server_entry(client: ClientKind, mcp: &Path) -> Value {
    let command = mcp.to_string_lossy();
    match client.format() {
        Format::JsonServers => json!({"type": "stdio", "command": command, "args": MCP_ARGS}),
        _ => json!({"command": command, "args": MCP_ARGS}),
    }
}

fn toml_string(text: &str) -> String {
    // TOML basic strings use JSON-compatible escapes for our path characters.
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

fn codex_block(mcp: &Path) -> String {
    let args = MCP_ARGS
        .iter()
        .map(|arg| toml_string(arg))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "[mcp_servers.{SERVER_NAME}]\ncommand = {}\nargs = [{args}]\n",
        toml_string(&mcp.to_string_lossy())
    )
}

/// What `apply` would produce for one client.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    Unchanged,
    Write { content: String, existed: bool },
}

fn read_existing(path: &Path) -> Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(Error::new(
                ErrorCode::PermissionDenied,
                format!(
                    "Refusing to edit a symlink or non-regular file: {}",
                    path.display()
                ),
            ))
        }
        Ok(metadata) if metadata.len() > 16 * 1024 * 1024 => Err(Error::invalid(format!(
            "Client configuration is unexpectedly large: {}",
            path.display()
        ))),
        Ok(_) => Ok(Some(std::fs::read_to_string(path)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn json_plan(existing: Option<&str>, key: &str, entry: Option<Value>, path: &Path) -> Result<Plan> {
    let mut document = match existing.map(str::trim) {
        None | Some("") => Value::Object(Map::new()),
        Some(text) => serde_json::from_str::<Value>(text).map_err(|_| {
            Error::invalid(format!(
                "Cannot parse {} as plain JSON (comments are not supported). Add the entry by hand; see `semwright connect --print`",
                path.display()
            ))
        })?,
    };
    let root = document
        .as_object_mut()
        .ok_or_else(|| Error::invalid(format!("{} is not a JSON object", path.display())))?;
    let servers = root
        .entry(key)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| Error::invalid(format!("'{key}' in {} is not an object", path.display())))?;
    let changed = match entry {
        Some(entry) => {
            servers.get(SERVER_NAME) != Some(&entry) && {
                servers.insert(SERVER_NAME.into(), entry);
                true
            }
        }
        None => servers.remove(SERVER_NAME).is_some(),
    };
    if !changed {
        return Ok(Plan::Unchanged);
    }
    Ok(Plan::Write {
        content: serde_json::to_string_pretty(&document)? + "\n",
        existed: existing.is_some(),
    })
}

fn codex_section_range(text: &str) -> Option<(usize, usize)> {
    let header = format!("[mcp_servers.{SERVER_NAME}]");
    let mut offset = 0;
    let mut start = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(begin) = start {
            if trimmed.starts_with('[') {
                return Some((begin, offset));
            }
        } else if trimmed == header {
            start = Some(offset);
        }
        offset += line.len();
    }
    start.map(|begin| (begin, text.len()))
}

fn codex_plan(existing: Option<&str>, mcp: Option<&Path>) -> Result<Plan> {
    let text = existing.unwrap_or("");
    if text.contains(&format!("[mcp_servers.{SERVER_NAME}."))
        || text.contains(&format!("mcp_servers.{SERVER_NAME} ="))
        || text.contains(&format!("mcp_servers.{SERVER_NAME}="))
    {
        return Err(Error::invalid(
            "~/.codex/config.toml defines semwright in a form this command does not rewrite; edit it by hand",
        ));
    }
    let block = mcp.map(codex_block);
    let next = match (codex_section_range(text), &block) {
        (Some((begin, end)), Some(block)) => {
            if text[begin..end].trim_end() == block.trim_end() {
                return Ok(Plan::Unchanged);
            }
            let separator = if end < text.len() { "\n" } else { "" };
            format!("{}{block}{separator}{}", &text[..begin], &text[end..])
        }
        (Some((begin, end)), None) => format!("{}{}", &text[..begin], &text[end..]),
        (None, Some(block)) => {
            let mut next = text.to_string();
            if !next.is_empty() && !next.ends_with('\n') {
                next.push('\n');
            }
            if !next.is_empty() {
                next.push('\n');
            }
            next.push_str(block);
            next
        }
        (None, None) => return Ok(Plan::Unchanged),
    };
    Ok(Plan::Write {
        content: next,
        existed: existing.is_some(),
    })
}

/// Compute the change for one client. `mcp` is `None` to remove the entry.
pub fn plan(client: ClientKind, path: &Path, mcp: Option<&Path>) -> Result<Plan> {
    let existing = read_existing(path)?;
    match client.format() {
        Format::JsonMcpServers => json_plan(
            existing.as_deref(),
            "mcpServers",
            mcp.map(|mcp| server_entry(client, mcp)),
            path,
        ),
        Format::JsonServers => json_plan(
            existing.as_deref(),
            "servers",
            mcp.map(|mcp| server_entry(client, mcp)),
            path,
        ),
        Format::CodexToml => codex_plan(existing.as_deref(), mcp),
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config".into());
    path.with_file_name(format!("{name}.semwright-backup-{stamp}"))
}

/// Write `content` atomically, keeping a backup of the previous file.
pub fn write(path: &Path, content: &str, existed: bool) -> Result<Option<PathBuf>> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("Client configuration has no parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let backup = if existed {
        let backup = backup_path(path);
        std::fs::copy(path, &backup)?;
        Some(backup)
    } else {
        None
    };
    let temporary = parent.join(format!(
        ".{}.semwright-{}.tmp",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mode = std::fs::metadata(path)
            .map(|metadata| std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()))
            .unwrap_or(0o600)
            & 0o777;
        options.mode(mode);
    }
    let result = (|| -> Result<()> {
        let mut file = options.open(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result.map(|()| backup)
}

/// The entry to paste by hand, for clients this command does not edit.
pub fn manual_snippet(mcp: &Path) -> Value {
    json!({"mcpServers": {SERVER_NAME: server_entry(ClientKind::ClaudeDesktop, mcp)}})
}

/// Connect, disconnect or report one client. Never touches other entries.
pub fn run_one(
    roots: &Roots,
    client: ClientKind,
    mcp: &Path,
    remove: bool,
    dry_run: bool,
) -> Value {
    let path = roots.config_path(client);
    let outcome = plan(client, &path, (!remove).then_some(mcp)).and_then(|plan| match plan {
        Plan::Unchanged => {
            Ok(json!({"status": if remove {"not-present"} else {"already-connected"}}))
        }
        Plan::Write { .. } if dry_run => {
            Ok(json!({"status": if remove {"would-remove"} else {"would-connect"}}))
        }
        Plan::Write { content, existed } => write(&path, &content, existed).map(|backup| {
            json!({
                "status": if remove {"removed"} else {"connected"},
                "backup": backup,
                "next": client.restart_hint(),
            })
        }),
    });
    let mut value = match outcome {
        Ok(value) => value,
        Err(error) => json!({"status": "error", "error": error.message}),
    };
    if let Some(object) = value.as_object_mut() {
        object.insert("client".into(), json!(client.slug()));
        object.insert("config".into(), json!(path));
        object.insert("detected".into(), json!(roots.detected(client)));
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(dir: &Path) -> Roots {
        Roots {
            home: dir.join("home"),
            app_config: dir.join("home/.config"),
            local_app_data: None,
        }
    }

    #[test]
    fn json_connect_keeps_other_servers_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let path = roots.config_path(ClientKind::ClaudeDesktop);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"theme":"dark","mcpServers":{"other":{"command":"x"}}}"#,
        )
        .unwrap();
        let mcp = Path::new("/opt/semwright/bin/semwright-mcp");
        let first = run_one(&roots, ClientKind::ClaudeDesktop, mcp, false, false);
        assert_eq!(first["status"], "connected");
        assert!(first["backup"].is_string());
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["theme"], "dark");
        assert_eq!(written["mcpServers"]["other"]["command"], "x");
        assert_eq!(
            written["mcpServers"]["semwright"]["command"],
            mcp.to_str().unwrap()
        );
        assert_eq!(
            written["mcpServers"]["semwright"]["args"][0],
            "--start-broker"
        );
        let second = run_one(&roots, ClientKind::ClaudeDesktop, mcp, false, false);
        assert_eq!(second["status"], "already-connected");
        let removed = run_one(&roots, ClientKind::ClaudeDesktop, mcp, true, false);
        assert_eq!(removed["status"], "removed");
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(after["mcpServers"].get("semwright").is_none());
        assert_eq!(after["mcpServers"]["other"]["command"], "x");
    }

    #[test]
    fn store_build_of_claude_desktop_uses_its_own_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mut roots = roots(dir.path());
        let local = dir.path().join("local");
        roots.local_app_data = Some(local.clone());
        assert!(
            roots
                .config_path(ClientKind::ClaudeDesktop)
                .starts_with(&roots.app_config)
        );
        let store = local.join("Claude-Data").join("claude_pzs8sxrjxfjjc");
        std::fs::create_dir_all(&store).unwrap();
        assert_eq!(
            roots.config_path(ClientKind::ClaudeDesktop),
            store.join("claude_desktop_config.json")
        );
        assert!(roots.detected(ClientKind::ClaudeDesktop));
        // Two candidates are ambiguous: fall back rather than guess.
        std::fs::create_dir_all(local.join("Claude-Data").join("claude_other")).unwrap();
        assert!(
            roots
                .config_path(ClientKind::ClaudeDesktop)
                .starts_with(&roots.app_config)
        );
    }

    #[test]
    fn dry_run_and_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let mcp = Path::new("/opt/semwright/bin/semwright-mcp");
        let dry = run_one(&roots, ClientKind::Cursor, mcp, false, true);
        assert_eq!(dry["status"], "would-connect");
        assert!(!roots.config_path(ClientKind::Cursor).exists());
        let done = run_one(&roots, ClientKind::Vscode, mcp, false, false);
        assert_eq!(done["status"], "connected");
        assert!(done["backup"].is_null());
        let written: Value = serde_json::from_str(
            &std::fs::read_to_string(roots.config_path(ClientKind::Vscode)).unwrap(),
        )
        .unwrap();
        assert_eq!(written["servers"]["semwright"]["type"], "stdio");
    }

    #[test]
    fn refuses_unparseable_and_symlinked_files() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let path = roots.config_path(ClientKind::Cursor);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ // comment\n}").unwrap();
        let mcp = Path::new("/opt/semwright/bin/semwright-mcp");
        let result = run_one(&roots, ClientKind::Cursor, mcp, false, false);
        assert_eq!(result["status"], "error");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ // comment\n}");
        #[cfg(unix)]
        {
            let target = dir.path().join("target.json");
            std::fs::write(&target, "{}").unwrap();
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            let result = run_one(&roots, ClientKind::Cursor, mcp, false, false);
            assert_eq!(result["status"], "error");
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "{}");
        }
    }

    #[test]
    fn codex_toml_section_is_added_replaced_and_removed() {
        let mcp = Path::new("/opt/semwright/bin/semwright-mcp");
        let original = "model = \"o4\"\n\n[mcp_servers.other]\ncommand = \"x\"\n";
        let Plan::Write { content, .. } = codex_plan(Some(original), Some(mcp)).unwrap() else {
            panic!("expected a write");
        };
        assert!(content.starts_with(original));
        assert!(content.contains("[mcp_servers.semwright]\ncommand = \"/opt/semwright/bin/semwright-mcp\"\nargs = [\"--start-broker\"]\n"));
        assert_eq!(
            codex_plan(Some(&content), Some(mcp)).unwrap(),
            Plan::Unchanged
        );
        let moved = Path::new("/new/semwright-mcp");
        let Plan::Write {
            content: replaced, ..
        } = codex_plan(Some(&content), Some(moved)).unwrap()
        else {
            panic!("expected a write");
        };
        assert!(replaced.contains("/new/semwright-mcp") && !replaced.contains("/opt/"));
        let Plan::Write {
            content: removed, ..
        } = codex_plan(Some(&replaced), None).unwrap()
        else {
            panic!("expected a write");
        };
        assert!(!removed.contains("semwright"));
        assert!(removed.contains("[mcp_servers.other]"));
        assert!(codex_plan(Some("[mcp_servers.semwright.env]\nA=1\n"), Some(mcp)).is_err());
    }
}
