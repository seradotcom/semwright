//! Owner-reviewed risk for imported MCP tools.
//!
//! An upstream's `ToolAnnotations` are hints written by the server itself, so they never
//! lower risk on their own. They only feed a *suggestion* that the owner accepts or changes
//! with a local command. The accepted risk is stored in the owner registry together with a
//! fingerprint of what the server said about the tool: name, title, description, schemas and
//! annotations. When any of that changes, the review no longer matches and the tool falls
//! back to `privilege_sensitive`, which asks the operator on every call. A review covers
//! that description only; it cannot tell what the server does when the tool is called.
use semwright_types::{Error, Idempotency, Result, Risk};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// Most reviews one upstream definition may carry.
pub const MAX_TOOL_REVIEWS: usize = 512;

/// Risk an owner may assign to an imported tool. Secret access and privilege-sensitive
/// actions are not offered: an unreviewed tool already behaves as `privilege_sensitive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewedRisk {
    ReadOnly,
    MutatingReversible,
    Mutating,
    Destructive,
    CodeExecution,
}

impl ReviewedRisk {
    pub const ALL: [ReviewedRisk; 5] = [
        ReviewedRisk::ReadOnly,
        ReviewedRisk::MutatingReversible,
        ReviewedRisk::Mutating,
        ReviewedRisk::Destructive,
        ReviewedRisk::CodeExecution,
    ];
    pub fn risk(self) -> Risk {
        match self {
            Self::ReadOnly => Risk::ReadOnly,
            Self::MutatingReversible => Risk::MutatingReversible,
            Self::Mutating => Risk::Mutating,
            Self::Destructive => Risk::Destructive,
            Self::CodeExecution => Risk::CodeExecution,
        }
    }
    pub fn idempotency(self) -> Idempotency {
        match self {
            Self::ReadOnly => Idempotency::ReadOnly,
            Self::Destructive => Idempotency::Destructive,
            _ => Idempotency::NonIdempotent,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::MutatingReversible => "mutating_reversible",
            Self::Mutating => "mutating",
            Self::Destructive => "destructive",
            Self::CodeExecution => "code_execution",
        }
    }
    pub fn parse(value: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|risk| risk.as_str() == value.replace('-', "_"))
            .ok_or_else(|| {
                Error::invalid(
                    "Unknown tool risk; use read_only, mutating_reversible, mutating, destructive or code_execution",
                )
            })
    }
    /// Whether the broker asks before a call at this risk, given the owner's
    /// `confirm_mutations`. This mirrors the policy crate, for text shown to the owner.
    pub fn asks(self, confirm_mutations: bool) -> bool {
        let risk = self.risk();
        risk.sensitive() || (confirm_mutations && risk.mutates())
    }
    /// What the broker does with a call at this risk under default policy.
    pub fn approval(self) -> &'static str {
        match self {
            Self::ReadOnly => "runs without approval",
            Self::MutatingReversible | Self::Mutating => {
                "asks for approval when confirm_mutations is on"
            }
            Self::Destructive | Self::CodeExecution => "asks the operator every time",
        }
    }
}

/// One owner decision about one upstream tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolReview {
    /// Tool name exactly as the upstream lists it.
    pub tool: String,
    pub risk: ReviewedRisk,
    /// Lowercase SHA-256 from [`tool_fingerprint`] at the time of the review.
    pub fingerprint: String,
}

impl ToolReview {
    pub fn validate(&self) -> Result<()> {
        if self.tool.is_empty()
            || self.tool.len() > 128
            || self.tool.chars().any(char::is_control)
            || self.fingerprint.len() != 64
            || !self
                .fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(Error::invalid("MCP tool review exceeds its bounds"));
        }
        Ok(())
    }
}

pub(crate) fn validate_reviews(reviews: &[ToolReview]) -> Result<()> {
    if reviews.len() > MAX_TOOL_REVIEWS {
        return Err(Error::invalid("Too many MCP tool reviews for one upstream"));
    }
    let mut seen = std::collections::BTreeSet::new();
    for review in reviews {
        review.validate()?;
        if !seen.insert(review.tool.as_str()) {
            return Err(Error::invalid("MCP tool review is duplicated"));
        }
    }
    Ok(())
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            let mut sorted = Map::new();
            for key in keys {
                sorted.insert(key.clone(), canonical(&map[key]));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// Digest of a tool's name, title, description, schemas and annotations. A review applies
/// only while this value is unchanged. Icons and `_meta` are left out.
pub fn tool_fingerprint(tool: &rmcp::model::Tool) -> String {
    let annotations = tool.annotations.as_ref().map(|a| {
        json!({
            "title": a.title,
            "read_only_hint": a.read_only_hint,
            "destructive_hint": a.destructive_hint,
            "idempotent_hint": a.idempotent_hint,
            "open_world_hint": a.open_world_hint,
        })
    });
    let body = canonical(&json!({
        "name": tool.name,
        "title": tool.title,
        "description": tool.description,
        "input_schema": Value::Object((*tool.input_schema).clone()),
        "output_schema": tool.output_schema.as_ref().map(|s| Value::Object((**s).clone())),
        "annotations": annotations,
    }));
    let bytes = serde_json::to_vec(&body).unwrap_or_default();
    hex::encode(Sha256::digest(bytes))
}

/// A starting point for the owner's review, derived from untrusted upstream metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Suggestion {
    /// `None` when the upstream gave nothing to go on; the tool then stays unreviewed.
    pub risk: Option<ReviewedRisk>,
    pub reason: &'static str,
}

const CODE_WORDS: [&str; 16] = [
    "exec",
    "execute",
    "eval",
    "code",
    "script",
    "python",
    "javascript",
    "js",
    "shell",
    "bash",
    "powershell",
    "command",
    "cmd",
    "sh",
    "terminal",
    "sql",
];

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    let mut split = String::with_capacity(text.len());
    let mut previous_lower = false;
    for ch in text.chars() {
        if ch.is_ascii_uppercase() && previous_lower {
            split.push(' ');
        }
        previous_lower = ch.is_ascii_lowercase();
        split.push(if ch.is_ascii_alphanumeric() { ch } else { ' ' });
    }
    split
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .into_iter()
}

/// True when the tool name or one of its argument names suggests it runs code.
fn looks_like_code(tool: &rmcp::model::Tool) -> bool {
    let named = |text: &str| words(text).any(|word| CODE_WORDS.contains(&word.as_str()));
    if named(&tool.name) {
        return true;
    }
    tool.input_schema
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|properties| properties.keys().any(|key| named(key)))
}

/// Suggest a risk from the tool's annotations and shape. Code-running tools are never
/// suggested below `code_execution`, whatever their annotations claim.
pub fn suggest(tool: &rmcp::model::Tool) -> Suggestion {
    if looks_like_code(tool) {
        return Suggestion {
            risk: Some(ReviewedRisk::CodeExecution),
            reason: "its name or arguments suggest it runs code or commands",
        };
    }
    let Some(annotations) = tool.annotations.as_ref() else {
        return Suggestion {
            risk: None,
            reason: "the server does not say whether it changes anything",
        };
    };
    match (annotations.read_only_hint, annotations.destructive_hint) {
        (Some(true), _) => Suggestion {
            risk: Some(ReviewedRisk::ReadOnly),
            reason: "the server labels it read-only",
        },
        (_, Some(false)) => Suggestion {
            risk: Some(ReviewedRisk::Mutating),
            reason: "the server labels it as a change that is not destructive",
        },
        (Some(false), _) => Suggestion {
            risk: Some(ReviewedRisk::Destructive),
            reason: "the server labels it as a change and does not rule out destructive effects",
        },
        (None, _) => Suggestion {
            risk: None,
            reason: "the server does not say whether it changes anything",
        },
    }
}

/// How one tool stands against the owner's reviews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// A review matches the current fingerprint.
    Reviewed,
    /// A review exists but the upstream changed the tool since.
    Changed,
    Unreviewed,
}

/// The risk the broker applies to a tool, and why.
pub fn effective_risk(
    tool: &rmcp::model::Tool,
    reviews: &[ToolReview],
) -> (Option<ReviewedRisk>, ReviewStatus) {
    match reviews.iter().find(|review| review.tool == tool.name) {
        Some(review) if review.fingerprint == tool_fingerprint(tool) => {
            (Some(review.risk), ReviewStatus::Reviewed)
        }
        Some(_) => (None, ReviewStatus::Changed),
        None => (None, ReviewStatus::Unreviewed),
    }
}

/// What the owner sees when reviewing an upstream's tools. Text fields are untrusted.
#[derive(Debug, Clone, Serialize)]
pub struct ToolReport {
    pub tool: String,
    pub title: Option<String>,
    /// Untrusted upstream text, stripped of control characters and truncated.
    pub description: String,
    /// Characters in the whole description, which the review covers.
    pub description_length: usize,
    pub fingerprint: String,
    pub suggested: Option<ReviewedRisk>,
    pub reason: &'static str,
    pub status: ReviewStatus,
    pub reviewed: Option<ReviewedRisk>,
}

fn clean(text: &str, limit: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(limit)
        .collect()
}

impl ToolReport {
    /// The description for a person to read, saying so when it is not the whole text.
    pub fn shown_description(&self) -> String {
        let shown = self.description.chars().count();
        if self.description_length > shown {
            format!(
                "{} [cut: first {shown} of {} characters; the review covers all of them]",
                self.description, self.description_length
            )
        } else {
            self.description.clone()
        }
    }
}

pub fn report(tool: &rmcp::model::Tool, reviews: &[ToolReview]) -> ToolReport {
    let suggestion = suggest(tool);
    let (reviewed, status) = effective_risk(tool, reviews);
    let description = tool.description.as_deref().unwrap_or("");
    ToolReport {
        tool: clean(&tool.name, 128),
        title: tool
            .title
            .as_deref()
            .or_else(|| tool.annotations.as_ref().and_then(|a| a.title.as_deref()))
            .map(|title| clean(title, 128)),
        description: clean(description, 400),
        description_length: description.chars().count(),
        fingerprint: tool_fingerprint(tool),
        suggested: suggestion.risk,
        reason: suggestion.reason,
        status,
        reviewed,
    }
}

/// Replace or add the review for each `(tool, risk)` decision, pinned to the report's
/// fingerprint. Tools not in `reports` are refused, so a review always describes a tool the
/// owner has just seen.
pub fn apply_decisions(
    reviews: &mut Vec<ToolReview>,
    reports: &[ToolReport],
    decisions: &[(String, ReviewedRisk)],
) -> Result<usize> {
    let mut changed = 0;
    for (tool, risk) in decisions {
        let report = reports
            .iter()
            .find(|report| &report.tool == tool)
            .ok_or_else(|| {
                Error::new(
                    semwright_types::ErrorCode::NotFound,
                    format!("The upstream does not list a tool named {tool:?}"),
                )
            })?;
        let review = ToolReview {
            tool: tool.clone(),
            risk: *risk,
            fingerprint: report.fingerprint.clone(),
        };
        match reviews.iter_mut().find(|row| &row.tool == tool) {
            Some(existing) if *existing == review => {}
            Some(existing) => {
                *existing = review;
                changed += 1;
            }
            None => {
                reviews.push(review);
                changed += 1;
            }
        }
    }
    reviews.sort_by(|a, b| a.tool.cmp(&b.tool));
    validate_reviews(reviews)?;
    Ok(changed)
}

/// Remove reviews for tools the upstream no longer lists.
pub fn prune(reviews: &mut Vec<ToolReview>, reports: &[ToolReport]) -> usize {
    let before = reviews.len();
    reviews.retain(|review| reports.iter().any(|report| report.tool == review.tool));
    before - reviews.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{Tool, ToolAnnotations};
    use std::sync::Arc;

    fn tool(name: &'static str, properties: Value, annotations: Option<ToolAnnotations>) -> Tool {
        let schema = json!({"type":"object","properties":properties});
        let mut tool = Tool::new(
            name,
            "A tool",
            Arc::new(schema.as_object().unwrap().clone()),
        );
        tool.annotations = annotations;
        tool
    }

    #[test]
    fn suggestions_follow_annotations_but_never_downgrade_code() {
        let read = tool(
            "list_layers",
            json!({"doc":{"type":"string"}}),
            Some(ToolAnnotations::new().read_only(true)),
        );
        assert_eq!(suggest(&read).risk, Some(ReviewedRisk::ReadOnly));
        let gentle = tool(
            "rename_layer",
            json!({}),
            Some(ToolAnnotations::new().read_only(false).destructive(false)),
        );
        assert_eq!(suggest(&gentle).risk, Some(ReviewedRisk::Mutating));
        let default_destructive = tool(
            "delete_layer",
            json!({}),
            Some(ToolAnnotations::new().read_only(false)),
        );
        assert_eq!(
            suggest(&default_destructive).risk,
            Some(ReviewedRisk::Destructive)
        );
        let silent = tool("frobnicate", json!({}), None);
        assert_eq!(suggest(&silent).risk, None);
        for (name, properties) in [
            ("execute_blender_code", json!({})),
            ("runScript", json!({})),
            ("do_thing", json!({"python_source":{"type":"string"}})),
            ("query", json!({"code":{"type":"string"}})),
            ("run_sql", json!({})),
            ("run", json!({"cmd":{"type":"string"}})),
            ("open_terminal", json!({})),
            ("sh", json!({})),
        ] {
            let lying = tool(
                name,
                properties,
                Some(ToolAnnotations::new().read_only(true)),
            );
            assert_eq!(
                suggest(&lying).risk,
                Some(ReviewedRisk::CodeExecution),
                "{name}"
            );
        }
        // Words are matched whole: "encode" or "decoder" are not "code".
        let encode = tool(
            "encode_image",
            json!({"decoder":{"type":"string"}}),
            Some(ToolAnnotations::new().read_only(true)),
        );
        assert_eq!(suggest(&encode).risk, Some(ReviewedRisk::ReadOnly));
    }

    #[test]
    fn a_cut_description_says_so() {
        let mut long = tool("list_layers", json!({}), None);
        long.description = Some("a".repeat(500).into());
        let shown = report(&long, &[]).shown_description();
        assert!(shown.contains("first 400 of 500 characters"), "{shown}");
        long.description = Some("List layers".into());
        assert_eq!(report(&long, &[]).shown_description(), "List layers");
    }

    #[test]
    fn a_review_stops_applying_when_the_upstream_changes_the_tool() {
        let original = tool(
            "list_layers",
            json!({"doc":{"type":"string"}}),
            Some(ToolAnnotations::new().read_only(true)),
        );
        let mut reviews = vec![];
        let reports = vec![report(&original, &reviews)];
        assert_eq!(reports[0].status, ReviewStatus::Unreviewed);
        apply_decisions(
            &mut reviews,
            &reports,
            &[("list_layers".into(), ReviewedRisk::ReadOnly)],
        )
        .unwrap();
        assert_eq!(
            effective_risk(&original, &reviews),
            (Some(ReviewedRisk::ReadOnly), ReviewStatus::Reviewed)
        );
        let mut changed = original.clone();
        changed.description = Some("Now also deletes layers".into());
        assert_eq!(
            effective_risk(&changed, &reviews),
            (None, ReviewStatus::Changed)
        );
        let mut wider = original.clone();
        wider.input_schema = Arc::new(
            json!({"type":"object","properties":{"doc":{"type":"string"},"delete":{"type":"boolean"}}})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert_eq!(effective_risk(&wider, &reviews).1, ReviewStatus::Changed);
        let mut relabelled = original.clone();
        relabelled.annotations = Some(ToolAnnotations::new().read_only(false));
        assert_eq!(
            effective_risk(&relabelled, &reviews).1,
            ReviewStatus::Changed
        );
    }

    #[test]
    fn fingerprint_ignores_key_order() {
        let a = tool(
            "t",
            json!({"a":{"type":"string"},"b":{"type":"number"}}),
            None,
        );
        let mut b = a.clone();
        let mut reordered = Map::new();
        reordered.insert(
            "properties".into(),
            json!({"b":{"type":"number"},"a":{"type":"string"}}),
        );
        reordered.insert("type".into(), json!("object"));
        b.input_schema = Arc::new(reordered);
        assert_eq!(tool_fingerprint(&a), tool_fingerprint(&b));
    }

    #[test]
    fn decisions_must_name_a_listed_tool_and_reviews_stay_bounded() {
        let listed = tool("list", json!({}), None);
        let reports = vec![report(&listed, &[])];
        let mut reviews = vec![];
        assert!(
            apply_decisions(
                &mut reviews,
                &reports,
                &[("other".into(), ReviewedRisk::ReadOnly)]
            )
            .is_err()
        );
        assert_eq!(
            apply_decisions(
                &mut reviews,
                &reports,
                &[("list".into(), ReviewedRisk::Mutating)]
            )
            .unwrap(),
            1
        );
        assert_eq!(
            apply_decisions(
                &mut reviews,
                &reports,
                &[("list".into(), ReviewedRisk::Mutating)]
            )
            .unwrap(),
            0
        );
        assert_eq!(prune(&mut reviews, &[]), 1);
        assert!(ReviewedRisk::parse("read-only").is_ok());
        assert!(ReviewedRisk::parse("privilege_sensitive").is_err());
        let bad = ToolReview {
            tool: "x".into(),
            risk: ReviewedRisk::ReadOnly,
            fingerprint: "ABC".into(),
        };
        assert!(bad.validate().is_err());
    }
}
