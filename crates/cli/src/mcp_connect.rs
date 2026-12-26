//! Helpers for `semwright mcp connect` and `semwright mcp import`.
//!
//! These commands are owner actions on the local machine, like `semwright connect`; no
//! broker or MCP command reaches them. They put an MCP server behind Semwright in one step:
//! add the definition, review its tools, and (with the owner's consent) grant the policy
//! scope the broker needs to use it.
use crate::connect::{ClientKind, Roots};
use semwright_federation::ReviewedRisk;
use semwright_types::*;
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

/// A server found in an MCP client's configuration.
#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub client: &'static str,
    /// Entry name in the client's configuration.
    pub name: String,
    /// Semwright name proposed for it.
    pub slug: Option<String>,
    #[serde(serialize_with = "shown_url")]
    pub url: Option<String>,
    #[serde(skip)]
    pub token: Option<String>,
    pub has_token: bool,
    /// Why this entry cannot be imported, if it cannot.
    pub skipped: Option<String>,
}

fn shown_url<S: serde::Serializer>(
    url: &Option<String>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    url.as_deref()
        .map(semwright_federation::remote::display_url)
        .serialize(serializer)
}

/// `policy.confirm_mutations` in the owner's daemon configuration text. Missing means off,
/// as in the broker.
pub fn confirm_mutations(text: &str) -> Result<bool> {
    let document: toml::Value = toml::from_str(text)
        .map_err(|_| Error::invalid("Cannot parse the Semwright daemon configuration"))?;
    Ok(document
        .get("policy")
        .and_then(|policy| policy.get("confirm_mutations"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false))
}

/// The same, read from the daemon configuration at `path`; no file means the default, off.
pub fn confirm_mutations_in(path: &Path) -> Result<bool> {
    confirm_mutations(&crate::connect::read_existing(path)?.unwrap_or_default())
}

/// Ask whether to use the server's suggestions, saying what will happen afterwards.
/// `outcome` holds, for every tool of the server, the risk it would have after a yes; `None`
/// stays unreviewed. `config` is where `confirm_mutations` was read.
pub fn suggestion_question(
    suggestions: usize,
    outcome: &[Option<ReviewedRisk>],
    confirm_mutations: bool,
    config: &Path,
) -> String {
    let unasked: Vec<_> = outcome
        .iter()
        .flatten()
        .filter(|risk| !risk.asks(confirm_mutations))
        .collect();
    let reads = unasked
        .iter()
        .filter(|risk| ***risk == ReviewedRisk::ReadOnly)
        .count();
    let changes = unasked.len() - reads;
    let mut effect = Vec::new();
    if reads > 0 {
        effect.push(format!(
            "{reads} read-only tool(s) will run without asking."
        ));
    }
    if changes > 0 {
        effect.push(format!(
            "{changes} tool(s) that make ordinary changes will also run without asking, because confirm_mutations is off in {}.",
            config.display()
        ));
    }
    let asking = outcome.len() - unasked.len();
    if asking > 0 {
        effect.push(format!("{asking} tool(s) will ask every time."));
    }
    format!(
        "Use the suggested risk for {suggestions} of {} tool(s)? It comes from what the server says about itself. {}",
        outcome.len(),
        effect.join(" ")
    )
}

/// A canonical Semwright upstream name derived from free text, such as a client entry
/// name or a server's reported name.
pub fn slug_from(text: &str) -> Option<String> {
    let mut slug = String::new();
    for ch in text.chars() {
        let ch = ch.to_ascii_lowercase();
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            slug.push(ch);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let mut slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() {
        return None;
    }
    if !slug.as_bytes()[0].is_ascii_lowercase() {
        slug.insert_str(0, "mcp-");
    }
    slug.truncate(40);
    let slug = slug.trim_end_matches('-').to_owned();
    semwright_types::provider::canonical_slug(&slug).then_some(slug)
}

fn bearer(headers: Option<&Value>) -> std::result::Result<Option<String>, String> {
    let Some(headers) = headers else {
        return Ok(None);
    };
    let Some(headers) = headers.as_object() else {
        return Err("its headers are not a JSON object".into());
    };
    let mut token = None;
    for (name, value) in headers {
        if !name.eq_ignore_ascii_case("authorization") {
            return Err(format!(
                "it sends a custom header ({name}); only a bearer token is supported"
            ));
        }
        let text = value.as_str().unwrap_or_default();
        let Some(secret) = text
            .strip_prefix("Bearer ")
            .or_else(|| text.strip_prefix("bearer "))
        else {
            return Err("its Authorization header is not a bearer token".into());
        };
        if secret.contains("${") || secret.trim().is_empty() {
            return Err(
                "its token comes from a variable or prompt; add it with --token-stdin".into(),
            );
        }
        token = Some(secret.trim().to_owned());
    }
    Ok(token)
}

/// Servers listed in one client's JSON configuration. `text` is the file content.
pub fn candidates(client: ClientKind, text: &str) -> Vec<Candidate> {
    let Ok(document) = serde_json::from_str::<Value>(text) else {
        return vec![];
    };
    let key = if client == ClientKind::Vscode {
        "servers"
    } else {
        "mcpServers"
    };
    let Some(servers) = document.get(key).and_then(Value::as_object) else {
        return vec![];
    };
    let mut found = Vec::new();
    for (name, entry) in servers {
        if name == crate::connect::SERVER_NAME {
            continue;
        }
        let mut candidate = Candidate {
            client: client.slug(),
            name: name.clone(),
            slug: slug_from(name),
            url: None,
            token: None,
            has_token: false,
            skipped: None,
        };
        let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
        let url = entry
            .get("url")
            .or_else(|| entry.get("serverUrl"))
            .or_else(|| entry.get("httpUrl"))
            .and_then(Value::as_str);
        candidate.skipped = if entry.get("command").is_some() {
            Some("it is a local command; Semwright imports servers reached by URL".into())
        } else if kind == "sse" {
            Some("it uses the older SSE transport; Semwright supports Streamable HTTP".into())
        } else if let Some(url) = url {
            match semwright_federation::validate_remote_url(url) {
                Err(error) => Some(error.message),
                Ok(_) => match bearer(entry.get("headers")) {
                    Ok(token) => {
                        candidate.url = Some(url.to_owned());
                        candidate.has_token = token.is_some();
                        candidate.token = token;
                        None
                    }
                    Err(reason) => Some(reason),
                },
            }
        } else {
            Some("it has no URL".into())
        };
        if candidate.skipped.is_none() && candidate.slug.is_none() {
            candidate.skipped = Some("its name cannot be turned into a Semwright name".into());
        }
        found.push(candidate);
    }
    found
}

/// Servers listed by each client whose configuration exists.
pub fn detect(roots: &Roots, clients: &[ClientKind]) -> Vec<Candidate> {
    let mut found = Vec::new();
    for client in clients {
        if *client == ClientKind::Codex {
            continue;
        }
        let path = roots.config_path(*client);
        if let Ok(Some(text)) = crate::connect::read_existing(&path) {
            found.extend(candidates(*client, &text));
        }
    }
    found
}

/// Add `scope` to `[policy].allow` in the owner's daemon configuration text, keeping
/// everything else as written. Returns `None` when the scope is already granted.
pub fn grant_scope(text: &str, scope: &str) -> Result<Option<String>> {
    let mut document: toml_edit::DocumentMut = text
        .parse()
        .map_err(|_| Error::invalid("Cannot parse the Semwright daemon configuration"))?;
    let policy = document
        .entry("policy")
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| Error::invalid("[policy] in the daemon configuration is not a table"))?;
    let allow = policy
        .entry("allow")
        .or_insert_with(|| toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or_else(|| Error::invalid("policy.allow in the daemon configuration is not a list"))?;
    if allow.iter().any(|value| value.as_str() == Some(scope)) {
        return Ok(None);
    }
    allow.push(scope);
    Ok(Some(document.to_string()))
}

/// Whether the daemon configuration at `path` already grants `scope`.
pub fn scope_granted_in(path: &Path, scope: &str) -> Result<bool> {
    match crate::connect::read_existing(path)? {
        Some(text) => Ok(grant_scope(&text, scope)?.is_none()),
        None => Ok(false),
    }
}

/// Grant `scope` in the daemon configuration at `path`. Returns true when it changed.
pub fn grant_scope_in(path: &Path, scope: &str) -> Result<bool> {
    let original = crate::connect::read_existing(path)?.ok_or_else(|| {
        Error::new(
            ErrorCode::NotFound,
            format!(
                "{} does not exist; run `semwright setup` first",
                path.display()
            ),
        )
    })?;
    match grant_scope(&original, scope)? {
        None => Ok(false),
        Some(updated) => {
            crate::connect::write(path, &updated, Some(&original))?;
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_canonical() {
        assert_eq!(
            slug_from("Figma Dev Mode").as_deref(),
            Some("figma-dev-mode")
        );
        assert_eq!(slug_from("blender_mcp").as_deref(), Some("blender-mcp"));
        assert_eq!(slug_from("3d-tool").as_deref(), Some("mcp-3d-tool"));
        assert_eq!(slug_from("--"), None);
        assert!(slug_from(&"x".repeat(80)).unwrap().len() <= 40);
    }

    #[test]
    fn only_url_servers_are_imported_and_tokens_stay_out_of_output() {
        let text = r#"{"mcpServers":{
            "semwright":{"command":"/opt/semwright-mcp"},
            "figma":{"type":"http","url":"http://127.0.0.1:3845/mcp"},
            "linear":{"url":"https://mcp.example.com/mcp","headers":{"Authorization":"Bearer abc"}},
            "vars":{"url":"https://mcp.example.com/mcp","headers":{"Authorization":"Bearer ${input:tok}"}},
            "custom":{"url":"https://mcp.example.com/mcp","headers":{"X-Key":"1"}},
            "plain":{"url":"http://mcp.example.com/mcp"},
            "old":{"type":"sse","url":"https://mcp.example.com/sse"},
            "blender":{"command":"uvx","args":["blender-mcp"]}
        }}"#;
        let found = candidates(ClientKind::ClaudeDesktop, text);
        let by = |name: &str| found.iter().find(|c| c.name == name).unwrap();
        assert!(found.iter().all(|c| c.name != "semwright"));
        assert!(by("figma").skipped.is_none());
        assert_eq!(by("linear").token.as_deref(), Some("abc"));
        assert!(by("linear").has_token);
        for skipped in ["vars", "custom", "plain", "old", "blender"] {
            assert!(by(skipped).skipped.is_some(), "{skipped}");
        }
        let shown = serde_json::to_string(&found).unwrap();
        assert!(!shown.contains("abc"));
        let vscode = candidates(
            ClientKind::Vscode,
            r#"{"servers":{"gh":{"type":"http","url":"https://api.example.com/mcp/"}}}"#,
        );
        assert_eq!(vscode.len(), 1);
        assert!(vscode[0].skipped.is_none());
    }

    #[test]
    fn the_question_says_what_the_broker_will_do() {
        use ReviewedRisk::*;
        let config = Path::new("daemon.toml");
        let outcome = [Some(ReadOnly), Some(Mutating), Some(CodeExecution), None];
        let off = suggestion_question(3, &outcome, false, config);
        assert!(off.contains("1 read-only tool(s) will run without asking."));
        assert!(off.contains("1 tool(s) that make ordinary changes will also run without asking"));
        assert!(off.contains("2 tool(s) will ask every time."));
        let on = suggestion_question(3, &outcome, true, config);
        assert!(!on.contains("ordinary changes"));
        assert!(on.contains("3 tool(s) will ask every time."));

        // A missing setting is off, as in the policy crate.
        assert!(!confirm_mutations("").unwrap());
        assert!(!confirm_mutations("[policy]\nprofile = \"desktop\"\n").unwrap());
        assert!(confirm_mutations("[policy]\nconfirm_mutations = true\n").unwrap());
        assert!(confirm_mutations("[policy").is_err());
    }

    #[test]
    fn asks_agrees_with_the_policy_for_every_risk() {
        for confirm in [false, true] {
            let mut config = semwright_policy::PolicyConfig {
                confirm_mutations: confirm,
                ..Default::default()
            };
            config.allow.insert("external-mcp:x".into());
            let policy = semwright_policy::Policy::new(config).unwrap();
            for risk in ReviewedRisk::ALL {
                let command = CommandDescriptor {
                    name: "external.x.tool".into(),
                    version: "1".into(),
                    description: String::new(),
                    input_schema: serde_json::json!({}),
                    output_schema: serde_json::json!({}),
                    requires: vec!["external-mcp:x".into()],
                    risk: risk.risk(),
                    idempotency: risk.idempotency(),
                    timeout_ms: 1_000,
                    dry_run: false,
                    interactive_consent: risk.risk().sensitive(),
                    backends: vec!["external-mcp:x".into()],
                };
                let asks = policy
                    .enforce(&command, &serde_json::json!({}), None)
                    .unwrap();
                assert_eq!(risk.asks(confirm), asks, "{risk:?} {confirm}");
            }
        }
    }

    #[test]
    fn grants_are_added_once_and_keep_the_rest_of_the_file() {
        let original =
            "# Owner notes\n[policy]\nprofile = \"desktop\" # keep\nallow = [\"input.keyboard\"]\n";
        let updated = grant_scope(original, "external-mcp:figma")
            .unwrap()
            .unwrap();
        assert!(updated.contains("# Owner notes"));
        assert!(updated.contains("# keep"));
        let parsed: toml::Value = toml::from_str(&updated).unwrap();
        let allow = parsed["policy"]["allow"].as_array().unwrap();
        assert_eq!(allow.len(), 2);
        assert!(
            grant_scope(&updated, "external-mcp:figma")
                .unwrap()
                .is_none()
        );
        let fresh = grant_scope("", "external-mcp:figma").unwrap().unwrap();
        let parsed: toml::Value = toml::from_str(&fresh).unwrap();
        assert_eq!(
            parsed["policy"]["allow"][0].as_str(),
            Some("external-mcp:figma")
        );
        assert!(grant_scope("policy = 1\n", "external-mcp:figma").is_err());
    }
}
