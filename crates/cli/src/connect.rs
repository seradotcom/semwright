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
    /// `original` is the file as read (None when absent); the write refuses if
    /// the file no longer matches it, so a concurrent update is never lost.
    Write {
        content: String,
        original: Option<String>,
    },
}

pub(crate) fn read_existing(path: &Path) -> Result<Option<String>> {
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
    let unparseable = || {
        Error::invalid(format!(
            "Cannot parse {} as plain JSON (comments are not supported). Add the entry by hand; see `semwright connect --print`",
            path.display()
        ))
    };
    let text = existing.unwrap_or("");
    let mut document = if text.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str::<Value>(text).map_err(|_| unparseable())?
    };
    let root = document
        .as_object_mut()
        .ok_or_else(|| Error::invalid(format!("{} is not a JSON object", path.display())))?;
    let servers = root
        .entry(key)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| Error::invalid(format!("'{key}' in {} is not an object", path.display())))?;
    let changed = match &entry {
        Some(entry) => {
            servers.get(SERVER_NAME) != Some(entry) && {
                servers.insert(SERVER_NAME.into(), entry.clone());
                true
            }
        }
        None => servers.remove(SERVER_NAME).is_some(),
    };
    if !changed {
        return Ok(Plan::Unchanged);
    }
    let content = if text.trim().is_empty() {
        serde_json::to_string_pretty(&document)? + "\n"
    } else {
        json_edit::edit(text, key, SERVER_NAME, entry.as_ref()).ok_or_else(|| {
            Error::invalid(format!(
                "Cannot edit {} without reformatting it (duplicate keys or an unusual layout). Add the entry by hand; see `semwright connect --print`",
                path.display()
            ))
        })?
    };
    // The text edit must mean exactly the planned document; otherwise refuse.
    let edited: Value = serde_json::from_str(&content).map_err(|_| unparseable())?;
    if edited != document {
        return Err(Error::new(
            ErrorCode::Internal,
            format!(
                "Refusing to write {}: the edit did not match the plan",
                path.display()
            ),
        ));
    }
    Ok(Plan::Write {
        content,
        original: existing.map(str::to_owned),
    })
}

/// Minimal order- and format-preserving edits of one member in a JSON document.
/// Only the touched member changes; every other byte of the file is kept.
mod json_edit {
    use serde_json::Value;

    struct Member {
        key: String,
        key_start: usize,
        value_start: usize,
        value_end: usize,
    }

    fn skip_ws(bytes: &[u8], mut index: usize) -> usize {
        while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b'\n' | b'\r') {
            index += 1;
        }
        index
    }

    fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
        let mut index = start + 1;
        while index < bytes.len() {
            match bytes[index] {
                b'\\' => index += 2,
                b'"' => return Some(index + 1),
                _ => index += 1,
            }
        }
        None
    }

    fn value_end(bytes: &[u8], start: usize) -> Option<usize> {
        match *bytes.get(start)? {
            b'"' => string_end(bytes, start),
            b'{' | b'[' => {
                let mut depth = 0usize;
                let mut index = start;
                while index < bytes.len() {
                    match bytes[index] {
                        b'"' => {
                            index = string_end(bytes, index)?;
                            continue;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth -= 1;
                            if depth == 0 {
                                return Some(index + 1);
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
                None
            }
            _ => {
                let mut index = start;
                while index < bytes.len()
                    && !matches!(
                        bytes[index],
                        b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'
                    )
                {
                    index += 1;
                }
                Some(index)
            }
        }
    }

    /// Members of the object opening at `open`, and the index of its `}`.
    fn members(text: &str, open: usize) -> Option<(Vec<Member>, usize)> {
        let bytes = text.as_bytes();
        let mut members = Vec::new();
        let mut index = skip_ws(bytes, open + 1);
        if bytes.get(index) == Some(&b'}') {
            return Some((members, index));
        }
        loop {
            let key_start = index;
            let key_end = string_end(bytes, key_start)?;
            let key: String = serde_json::from_str(&text[key_start..key_end]).ok()?;
            index = skip_ws(bytes, key_end);
            if bytes.get(index) != Some(&b':') {
                return None;
            }
            let value_start = skip_ws(bytes, index + 1);
            let value_end = value_end(bytes, value_start)?;
            if members.iter().any(|member: &Member| member.key == key) {
                return None; // Duplicate keys are ambiguous; do not guess.
            }
            members.push(Member {
                key,
                key_start,
                value_start,
                value_end,
            });
            index = skip_ws(bytes, value_end);
            match bytes.get(index) {
                Some(b',') => index = skip_ws(bytes, index + 1),
                Some(b'}') => return Some((members, index)),
                _ => return None,
            }
        }
    }

    fn indent_unit(text: &str) -> String {
        text.lines()
            .skip(1)
            .map(|line| &line[..line.len() - line.trim_start().len()])
            .find(|prefix| !prefix.is_empty())
            .unwrap_or("  ")
            .to_string()
    }

    fn render(value: &Value, unit: &str, depth: usize) -> Option<String> {
        use serde::Serialize;
        let mut out = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(unit.as_bytes());
        let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
        value.serialize(&mut serializer).ok()?;
        let text = String::from_utf8(out).ok()?;
        let prefix = unit.repeat(depth);
        Some(text.replace('\n', &format!("\n{prefix}")))
    }

    fn quoted(key: &str) -> String {
        serde_json::to_string(key).unwrap_or_default()
    }

    /// Set or remove `key` in the object opening at `open` (nesting `depth`).
    fn set(
        text: &str,
        open: usize,
        depth: usize,
        key: &str,
        value: Option<&Value>,
        unit: &str,
    ) -> Option<String> {
        let (members, close) = members(text, open)?;
        let position = members.iter().position(|member| member.key == key);
        let inner = unit.repeat(depth + 1);
        match (position, value) {
            (Some(at), Some(value)) => {
                let member = &members[at];
                let rendered = render(value, unit, depth + 1)?;
                Some(format!(
                    "{}{rendered}{}",
                    &text[..member.value_start],
                    &text[member.value_end..]
                ))
            }
            (None, Some(value)) => {
                let rendered = render(value, unit, depth + 1)?;
                let entry = format!("{}: {rendered}", quoted(key));
                match members.last() {
                    Some(last) => Some(format!(
                        "{},\n{inner}{entry}{}",
                        &text[..last.value_end],
                        &text[last.value_end..]
                    )),
                    None => Some(format!(
                        "{}\n{inner}{entry}\n{}{}",
                        &text[..open + 1],
                        unit.repeat(depth),
                        &text[close..]
                    )),
                }
            }
            (Some(at), None) => {
                let member = &members[at];
                if at + 1 < members.len() {
                    let next = &members[at + 1];
                    Some(format!(
                        "{}{}",
                        &text[..member.key_start],
                        &text[next.key_start..]
                    ))
                } else if at > 0 {
                    let previous = &members[at - 1];
                    Some(format!(
                        "{}{}",
                        &text[..previous.value_end],
                        &text[member.value_end..]
                    ))
                } else {
                    Some(format!("{}{}", &text[..open + 1], &text[close..]))
                }
            }
            (None, None) => Some(text.to_string()),
        }
    }

    /// Set (or remove, with `None`) `servers_key.name` keeping the rest of `text` intact.
    pub fn edit(
        text: &str,
        servers_key: &str,
        name: &str,
        value: Option<&Value>,
    ) -> Option<String> {
        let bytes = text.as_bytes();
        let root = skip_ws(bytes, 0);
        if bytes.get(root) != Some(&b'{') {
            return None;
        }
        let unit = indent_unit(text);
        let (members, _) = members(text, root)?;
        match members.iter().find(|member| member.key == servers_key) {
            Some(servers) if bytes.get(servers.value_start) == Some(&b'{') => {
                set(text, servers.value_start, 1, name, value, &unit)
            }
            Some(_) => None,
            None => {
                let mut map = serde_json::Map::new();
                map.insert(name.to_string(), value?.clone());
                set(text, root, 0, servers_key, Some(&Value::Object(map)), &unit)
            }
        }
    }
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
    if text.contains(&format!("[mcp_servers.\"{SERVER_NAME}\""))
        || text.contains(&format!("[mcp_servers.'{SERVER_NAME}'"))
        || text.contains(&format!("[mcp_servers.{SERVER_NAME}."))
        || text.contains(&format!("mcp_servers.{SERVER_NAME} ="))
        || text.contains(&format!("mcp_servers.{SERVER_NAME}="))
        || text.lines().any(|line| {
            let line = line.trim_start().trim_start_matches(['"', '\'']);
            line.strip_prefix(SERVER_NAME)
                .map(|rest| rest.trim_start_matches(['"', '\'']).trim_start())
                .is_some_and(|rest| rest.starts_with('='))
        })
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
        original: existing.map(str::to_owned),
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

fn backup_path(path: &Path, attempt: u32) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config".into());
    let suffix = if attempt == 0 {
        String::new()
    } else {
        format!("-{attempt}")
    };
    path.with_file_name(format!("{name}.semwright-backup-{stamp}{suffix}"))
}

/// Save `text` as a new backup file; never overwrites an earlier backup.
fn save_backup(path: &Path, text: &str) -> Result<PathBuf> {
    for attempt in 0..100 {
        let backup = backup_path(path, attempt);
        match crate::create(&backup, text) {
            Ok(()) => return Ok(backup),
            Err(_) if backup.exists() => continue,
            Err(error) => return Err(error),
        }
    }
    Err(Error::new(
        ErrorCode::Conflict,
        "Too many backups were created in the same second",
    ))
}

/// Write `content` atomically, keeping a backup of the previous file.
///
/// `original` is the text the plan was computed from. The file is re-read just
/// before the rename and the write is refused if it changed in the meantime
/// (for example a running client saved its own settings).
pub fn write(path: &Path, content: &str, original: Option<&str>) -> Result<Option<PathBuf>> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("Client configuration has no parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let unchanged = || -> Result<bool> { Ok(read_existing(path)?.as_deref() == original) };
    let changed = || {
        Error::new(
            ErrorCode::Conflict,
            format!(
                "{} changed while it was being updated; nothing was written. Close the app or retry",
                path.display()
            ),
        )
    };
    if !unchanged()? {
        return Err(changed());
    }
    let backup = match original {
        Some(text) => Some(save_backup(path, text)?),
        None => None,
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
        if !unchanged()? {
            return Err(changed());
        }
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
        Plan::Write { content, original } => {
            write(&path, &content, original.as_deref()).map(|backup| {
                json!({
                    "status": if remove {"removed"} else {"connected"},
                    "backup": backup,
                    "next": client.restart_hint(),
                })
            })
        }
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
    fn json_edit_keeps_every_other_byte_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let path = roots.config_path(ClientKind::Cursor);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = "{\n    \"zeta\": 1,\n    \"mcpServers\": {\n        \"other\": {\"command\": \"x\"}\n    },\n    \"alpha\": [1, 2]\n}\n";
        std::fs::write(&path, original).unwrap();
        let mcp = Path::new("/opt/semwright/bin/semwright-mcp");
        assert_eq!(
            run_one(&roots, ClientKind::Cursor, mcp, false, false)["status"],
            "connected"
        );
        let connected = std::fs::read_to_string(&path).unwrap();
        let insert_at = original.find("}\n    },").unwrap() + 1;
        assert!(connected.starts_with(&original[..insert_at]));
        assert!(connected.ends_with(&original[insert_at..]));
        assert!(connected.contains("\n        \"semwright\": {\n            \""));
        assert_eq!(
            run_one(&roots, ClientKind::Cursor, mcp, true, false)["status"],
            "removed"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn json_edit_adds_missing_servers_object_and_refuses_duplicates() {
        let mcp = Path::new("/opt/semwright/bin/semwright-mcp");
        let entry = server_entry(ClientKind::Cursor, mcp);
        let added = json_edit::edit(
            "{\"b\": 2, \"a\": 1}",
            "mcpServers",
            "semwright",
            Some(&entry),
        )
        .unwrap();
        assert!(added.starts_with("{\"b\": 2, \"a\": 1,\n"));
        let parsed: Value = serde_json::from_str(&added).unwrap();
        assert_eq!(parsed["mcpServers"]["semwright"], entry);
        assert!(
            json_edit::edit(
                "{\"a\": 1, \"a\": 2}",
                "mcpServers",
                "semwright",
                Some(&entry)
            )
            .is_none()
        );
        let empty = json_edit::edit("{}", "mcpServers", "semwright", Some(&entry)).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&empty).unwrap()["mcpServers"]["semwright"],
            entry
        );
    }

    #[test]
    fn write_refuses_when_the_file_changed_after_planning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{}").unwrap();
        let mcp = Path::new("/opt/semwright/bin/semwright-mcp");
        let Plan::Write { content, original } = plan(ClientKind::Cursor, &path, Some(mcp)).unwrap()
        else {
            panic!("expected a write");
        };
        std::fs::write(&path, "{\"changed\": true}").unwrap();
        let error = write(&path, &content, original.as_deref()).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"changed\": true}"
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
        assert!(
            codex_plan(
                Some("[mcp_servers.\"semwright\"]\ncommand = \"x\"\n"),
                Some(mcp)
            )
            .is_err()
        );
        assert!(
            codex_plan(
                Some("[mcp_servers]\nsemwright = { command = \"x\" }\n"),
                Some(mcp)
            )
            .is_err()
        );
    }
}
