//! What `semwright godot connect` and `semwright blender connect` share: talking to the owner,
//! private copies of programs, and the entries of a driver in the broker configuration.
use crate::{
    blender::{
        config_header, create_config_parent, plain_path, read_small, reject_link,
        replace_private_file, validate_policy,
    },
    connect, escape_terminal_text, local_broker as broker,
};
use semwright_policy::FilesystemGrant;
use semwright_types::*;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
};

const MAX_CONFIG: u64 = 1_048_576;
const MAX_PRIVATE_FILE: u64 = 1_048_576;

/// Added to what a connection allows, when the owner asked for it.
pub const FILE_ACCESS: &str = " With --allow-file-access, generic file commands can also read and change everything in this folder.";

pub fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn agrees(answer: &str, empty: bool) -> bool {
    match answer.trim().to_ascii_lowercase().as_str() {
        "" => empty,
        answer => matches!(answer, "y" | "yes"),
    }
}

/// `policy.confirm_mutations`: the owner is asked before every change, in every application.
pub fn asks_always(config: &BrokerConfig) -> Result<bool> {
    Ok(config
        .table()?
        .get("policy")
        .and_then(|policy| policy.get("confirm_mutations"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false))
}

pub struct Context<'a> {
    pub machine: bool,
    pub dry_run: bool,
    pub config_dir: &'a Path,
}

impl Context<'_> {
    pub fn say(&self, line: impl AsRef<str>) {
        if !self.machine {
            println!("{}", line.as_ref());
        }
    }

    /// Show the owner what a connection allows and take a yes, before anything changes. Only an
    /// answer counts: without a terminal it takes `--yes`, and an empty line is a no.
    pub fn consent(&self, allows: &str, yes: bool) -> Result<()> {
        self.say(allows);
        if yes {
            return Ok(());
        }
        match self.answer("Allow this? [y/N]", false)? {
            Some(true) => Ok(()),
            Some(false) => Err(Error::new(
                ErrorCode::Cancelled,
                "Not connected. Nothing was changed",
            )),
            None => Err(Error::new(
                ErrorCode::ConsentRequired,
                format!(
                    "Nothing was changed. {allows} To allow this, run the command again with --yes"
                ),
            )),
        }
    }

    /// Ask on the terminal. `None` when nobody can answer.
    pub fn confirm(&self, question: &str) -> Result<Option<bool>> {
        self.answer(&format!("{question} [Y/n]"), true)
    }

    fn answer(&self, question: &str, empty: bool) -> Result<Option<bool>> {
        if self.machine || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return Ok(None);
        }
        print!("{question} ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer)? == 0 {
            return Ok(Some(false));
        }
        Ok(Some(agrees(&answer, empty)))
    }

    /// Make the broker see a configuration that changed at `changed_ms`. `None` when the owner has
    /// to restart it. `while_stopped` runs when no broker holds the files.
    pub async fn refresh_broker(
        &self,
        config: &BrokerConfig,
        driver: &str,
        changed_ms: u64,
        yes: bool,
        while_stopped: impl FnOnce() -> Result<()>,
    ) -> Result<Option<semwright_protocol::Client>> {
        let found = broker::find(&config.path).await?;
        let stale = found.is_stale(changed_ms);
        match found {
            broker::Found::Ours(running)
                if stale || broker::driver_problem(&running, driver).is_some() =>
            {
                let question = "Semwright is running and must restart. Work an agent is doing now will stop. Restart it?";
                if !yes && self.confirm(question)? != Some(true) {
                    return Ok(None);
                }
                broker::stop(&running).await?;
            }
            broker::Found::Foreign { how, .. } if stale => {
                self.say(format!("  ! {}", escape_terminal_text(&how)));
                return Ok(None);
            }
            broker::Found::Stopped => while_stopped()?,
            _ => {}
        }
        let client = broker::start(&broker::sibling("semwrightd")?, &config.path).await?;
        if let broker::Found::Ours(running) = broker::find(&config.path).await?
            && let Some(reason) = broker::driver_problem(&running, driver)
        {
            return Err(Error::unavailable(format!(
                "The application driver did not start: {reason}"
            )));
        }
        Ok(Some(client))
    }
}

/// Folders a connected one may not overlap, because agents get write access to them.
pub fn refuse_location(
    what: &str,
    root: &Path,
    private_folder: &Path,
    config_dir: &Path,
) -> Result<()> {
    let home = crate::blender::UserEnv::from_env().home;
    if root.parent().is_none() || home.as_deref() == Some(root) {
        return Err(Error::invalid(
            "A drive root or your home folder cannot be connected; move the project to its own folder",
        ));
    }
    let mut private = vec![private_folder.to_path_buf(), config_dir.to_path_buf()];
    if let Ok(paths) = semwright_platform_services::paths() {
        private.extend([paths.config, paths.state, paths.runtime, paths.cache]);
    }
    if private
        .iter()
        .any(|private| crate::blender::overlaps(root, private))
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            format!("The {what} overlaps Semwright's own folders; move it to a separate folder"),
        ));
    }
    // The broker does not start with a grant like this one.
    let grant = semwright_policy::FilesystemGrant {
        name: String::new(),
        path: root.to_path_buf(),
        read: true,
        write: true,
    };
    if let Some(location) = home
        .and_then(|home| home.canonicalize().ok())
        .and_then(|home| grant.sensitive_location(&plain_path(&home)))
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            format!(
                "The {what} covers the sensitive location ~/{location}; move it to a separate folder"
            ),
        ));
    }
    Ok(())
}

/// A program of the Semwright package, which the owner may name with an option.
pub fn program(what: &str, name: &str, explicit: Option<&Path>) -> Result<PathBuf> {
    let path = match explicit {
        Some(path) => std::path::absolute(path)?,
        None => broker::sibling(name)?,
    };
    if path.is_file() {
        return Ok(path);
    }
    Err(Error::new(
        ErrorCode::NotFound,
        format!(
            "The {what} is not installed: {} is missing. Install the complete Semwright package",
            path.display()
        ),
    ))
}

/// Write a file in a private folder only when its content changes. Returns whether it did.
///
/// It keeps the access of its folder. That is how the driver may read its configuration on
/// Windows: the sandbox gives it the folder, and a file with an access list of its own would not
/// follow.
pub fn write_in_folder(path: &Path, content: &str) -> Result<bool> {
    if read_small(path, MAX_PRIVATE_FILE)?.as_deref() == Some(content) {
        return Ok(false);
    }
    replace_private_file(path, content)?;
    Ok(true)
}

/// The same, for a file that must stay the owner's alone wherever it is.
pub fn write_private(path: &Path, content: &str) -> Result<bool> {
    let changed = write_in_folder(path, content)?;
    #[cfg(target_os = "windows")]
    if changed {
        semwright_platform_services::protect_owner_only_file(path)?;
    }
    Ok(changed)
}

pub fn pretty(value: &impl Serialize) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)? + "\n")
}

/// Remove a folder. Windows keeps the files of a program for a moment after it ends.
pub async fn remove_when_released(folder: &Path) {
    let attempts = if cfg!(target_os = "windows") { 30 } else { 1 };
    for _ in 0..attempts {
        let _ = std::fs::remove_dir_all(folder);
        if !folder.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Keep a private copy of a program, named by its content. The broker refuses a program that
/// changed since it was reviewed, so an update of Godot or Semwright must not change this one.
pub fn keep_program(folder: &Path, source: &Path, name: &str) -> Result<(PathBuf, String)> {
    let bytes = std::fs::read(source)?;
    let digest = sha256(&bytes);
    let suffix = std::env::consts::EXE_SUFFIX;
    let path = folder.join(format!("{name}-{}{suffix}", &digest[..16]));
    let kept = reject_link(&path)?.is_some_and(|metadata| metadata.is_file())
        && std::fs::read(&path).is_ok_and(|kept| sha256(&kept) == digest);
    if !kept {
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let result = (|| -> Result<()> {
            std::fs::write(&temporary, &bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&temporary, PermissionsExt::from_mode(0o700))?;
            }
            std::fs::rename(&temporary, &path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result?;
    }
    Ok((path, digest))
}

// ---------------------------------------------------------------------------------------
// Broker configuration

/// What the connections of one application need in the broker configuration.
pub struct Entries {
    /// The driver's manifest, listed in `drivers`.
    pub manifest: PathBuf,
    /// Policy entry that lets agents use the driver.
    pub authority: &'static str,
    /// `policy.allow` did not name it before the first connection.
    pub added_authority: bool,
    /// Every grant the driver needs, or none to take all of this out.
    pub grants: Vec<FilesystemGrant>,
    /// The grants among them that generic file commands may use too.
    pub open: BTreeSet<String>,
    /// Comment that explains the entries.
    pub marker: &'static str,
    /// Whether a grant with this name belongs to the application's command.
    pub owns: fn(&str) -> bool,
}

pub struct BrokerConfig {
    pub path: PathBuf,
    pub(crate) text: Option<String>,
}

pub fn array<'a>(table: &'a mut toml::Table, key: &str) -> Result<&'a mut Vec<toml::Value>> {
    table
        .entry(key)
        .or_insert_with(|| toml::Value::Array(vec![]))
        .as_array_mut()
        .ok_or_else(|| {
            Error::invalid(format!(
                "`{key}` in the broker configuration must be a list"
            ))
        })
}

impl BrokerConfig {
    pub fn read(config_dir: &Path) -> Result<Self> {
        let path = config_dir.join("daemon.toml");
        let text = read_small(&path, MAX_CONFIG)?;
        Ok(Self { path, text })
    }

    pub fn table(&self) -> Result<toml::Table> {
        match &self.text {
            Some(text) => text.parse().map_err(|_| {
                Error::invalid(format!(
                    "{} is not valid TOML; fix it before connecting a project",
                    self.path.display()
                ))
            }),
            None => Ok(toml::Table::new()),
        }
    }

    /// The configuration with exactly these entries, or `None` when it has them.
    pub fn merged_with(&self, entries: &Entries) -> Result<Option<String>> {
        let table = self.with(entries)?;
        if table == self.table()? {
            return Ok(None);
        }
        let body = toml::to_string(&table).map_err(|_| {
            Error::new(
                ErrorCode::Internal,
                "Could not serialize the broker configuration",
            )
        })?;
        let mut text = config_header(self.text.as_deref(), entries.marker) + "\n" + &body;
        if entries.grants.is_empty() {
            text = text.replace(&format!("{}\n", entries.marker), "");
        }
        validate_policy(&text)?;
        Ok(Some(text))
    }

    pub fn with(&self, entries: &Entries) -> Result<toml::Table> {
        let mut table = self.table()?;
        let ours = entries
            .manifest
            .to_str()
            .ok_or_else(|| Error::invalid("The Semwright data folder must be valid Unicode"))?;
        let wanted = !entries.grants.is_empty();
        let drivers = array(&mut table, "drivers")?;
        let loaded = drivers.iter().any(|driver| driver.as_str() == Some(ours));
        if wanted && !loaded {
            drivers.push(ours.into());
        } else if !wanted {
            drivers.retain(|driver| driver.as_str() != Some(ours));
        }
        if drivers.is_empty() {
            table.remove("drivers");
        }
        let policy = table
            .entry("policy")
            .or_insert_with(|| toml::Table::new().into())
            .as_table_mut()
            .ok_or_else(|| {
                Error::invalid("`policy` in the broker configuration must be a table")
            })?;
        let is_ours = |name: Option<&toml::Value>| {
            name.and_then(toml::Value::as_str)
                .is_some_and(|name| (entries.owns)(name))
        };
        let allow = array(policy, "allow")?;
        let allowed = allow
            .iter()
            .any(|item| item.as_str() == Some(entries.authority));
        if wanted && !allowed {
            allow.push(entries.authority.into());
        } else if !wanted && entries.added_authority {
            allow.retain(|item| item.as_str() != Some(entries.authority));
        }
        let filesystem = array(policy, "filesystem")?;
        filesystem.retain(|grant| !is_ours(grant.get("name")));
        for grant in &entries.grants {
            filesystem.push(toml::Value::try_from(grant).map_err(|_| {
                Error::invalid("The project path cannot be written to the broker configuration")
            })?);
        }
        let reserved = array(policy, "driver_only")?;
        reserved.retain(|name| !is_ours(Some(name)));
        reserved.extend(
            entries
                .grants
                .iter()
                .filter(|grant| !entries.open.contains(&grant.name))
                .map(|grant| toml::Value::from(grant.name.clone())),
        );
        // An empty list means the same as none.
        for key in ["allow", "filesystem", "driver_only"] {
            if array(policy, key)?.is_empty() {
                policy.remove(key);
            }
        }
        Ok(table)
    }

    /// Whether the owner already lets agents use this driver.
    pub fn allows(&self, authority: &str) -> Result<bool> {
        let table = self.table()?;
        let allow = table
            .get("policy")
            .and_then(|policy| policy.get("allow"))
            .and_then(toml::Value::as_array);
        Ok(allow.is_some_and(|allow| allow.iter().any(|item| item.as_str() == Some(authority))))
    }

    /// Another manifest in `drivers` for the application `id`, which owns the same commands.
    pub fn other_driver(&self, id: &str, ours: &Path) -> Result<Option<PathBuf>> {
        for driver in array(&mut self.table()?, "drivers")? {
            let Some(path) = driver.as_str().map(Path::new).filter(|path| *path != ours) else {
                continue;
            };
            let found = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|manifest| manifest["id"].as_str().map(str::to_owned));
            if found.as_deref() == Some(id) {
                return Ok(Some(path.to_path_buf()));
            }
        }
        Ok(None)
    }

    /// Make sure the folder of the configuration exists and only the owner can use it.
    pub fn prepare(&self) -> Result<()> {
        let folder = self
            .path
            .parent()
            .ok_or_else(|| Error::invalid("The broker configuration has no folder"))?;
        create_config_parent(folder)?;
        semwright_platform_services::private_directory(folder).map_err(|error| {
            Error::new(
                error.code,
                format!("{}: {}", folder.display(), error.message),
            )
        })
    }

    /// Replace the file, keeping a backup of the previous one beside it.
    pub fn write(&mut self, text: String) -> Result<Option<PathBuf>> {
        self.prepare()?;
        let backup = connect::write(&self.path, &text, self.text.as_deref())?;
        self.text = Some(text);
        Ok(backup)
    }

    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// Put back a text returned by [`Self::text`] before a change that did not work.
    pub fn restore(&mut self, text: Option<String>) -> Result<()> {
        match text {
            Some(text) => self.write(text).map(|_| ()),
            None => {
                std::fs::remove_file(&self.path)?;
                self.text = None;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_answer_allows_a_connection() {
        for answer in ["y", "Y\n", " yes \r\n"] {
            assert!(agrees(answer, false), "{answer:?}");
        }
        for answer in ["", "\n", "n", "no", "yess", "sure"] {
            assert!(!agrees(answer, false), "{answer:?}");
        }
        assert!(agrees("\n", true));
    }

    #[test]
    fn without_a_person_a_connection_needs_the_flag() {
        let context = Context {
            machine: true,
            dry_run: false,
            config_dir: Path::new("."),
        };
        let error = context.consent("Agents can do this.", false).unwrap_err();
        assert_eq!(error.code, ErrorCode::ConsentRequired);
        assert!(error.message.contains("Agents can do this."));
        assert!(error.message.contains("--yes"));
        context.consent("Agents can do this.", true).unwrap();
    }
}
