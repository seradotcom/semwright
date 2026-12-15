//! Typed, transport-independent event metadata. Event-specific fields remain bounded data.
use crate::{Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

const RESERVED: &[&str] = &[
    "kind",
    "source",
    "timestamp_ms",
    "provider",
    "generation",
    "revision",
    "untrusted_payload",
    "payload",
];

/// Event kinds a provider emits for the broker itself rather than for subscribers.
pub mod provider_event {
    /// The provider now operates on a different document, project or scene than before.
    /// Session permissions issued for the provider end when it is received.
    pub const CONTEXT_CHANGED: &str = "context.changed";
}

pub mod semantic_ui_event {
    pub const BACKEND_INVALIDATED: &str = "semantic.backend.invalidated";
    pub const WINDOW_CHANGED: &str = "semantic.window.changed";
    pub const STRUCTURE_CHANGED: &str = "semantic.structure.changed";
    pub const SELECTION_CHANGED: &str = "semantic.selection.changed";
    pub const TEXT_CHANGED: &str = "semantic.text.changed";
    pub const FOCUS_CHANGED: &str = "semantic.focus.changed";
    pub const STATE_CHANGED: &str = "semantic.state.changed";
    pub const PROPERTY_CHANGED: &str = "semantic.property.changed";
    pub const GEOMETRY_CHANGED: &str = "semantic.geometry.changed";
    pub const OBJECT_CHANGED: &str = "semantic.object.changed";

    pub const ALL: &[&str] = &[
        BACKEND_INVALIDATED,
        WINDOW_CHANGED,
        STRUCTURE_CHANGED,
        SELECTION_CHANGED,
        TEXT_CHANGED,
        FOCUS_CHANGED,
        STATE_CHANGED,
        PROPERTY_CHANGED,
        GEOMETRY_CHANGED,
        OBJECT_CHANGED,
    ];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventEnvelope {
    pub kind: String,
    pub source: String,
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(default)]
    pub untrusted_payload: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, flatten)]
    pub attributes: BTreeMap<String, Value>,
}

impl EventEnvelope {
    pub fn new(kind: impl Into<String>, source: impl Into<String>, timestamp_ms: u64) -> Self {
        Self {
            kind: kind.into(),
            source: source.into(),
            timestamp_ms,
            provider: None,
            generation: None,
            revision: None,
            untrusted_payload: false,
            payload: None,
            attributes: BTreeMap::new(),
        }
    }

    pub fn with_provider(
        mut self,
        provider: impl Into<String>,
        generation: Option<u64>,
        revision: Option<u64>,
    ) -> Self {
        self.provider = Some(provider.into());
        self.generation = generation;
        self.revision = revision;
        self
    }

    pub fn with_untrusted_payload(mut self, payload: Value) -> Self {
        self.untrusted_payload = true;
        self.payload = Some(payload);
        self
    }

    pub fn with_attribute(mut self, key: impl Into<String>, value: Value) -> Self {
        self.attributes.insert(key.into(), value);
        self
    }

    pub fn validate(&self) -> Result<()> {
        if !valid_kind(&self.kind) {
            return Err(Error::invalid(
                "Event kind is not a bounded semantic identifier",
            ));
        }
        if !valid_source(&self.source) || self.provider.as_ref().is_some_and(|p| !valid_source(p)) {
            return Err(Error::invalid("Event source/provider identity is invalid"));
        }
        if self.attributes.len() > 32
            || self.attributes.keys().any(|key| {
                RESERVED.contains(&key.as_str())
                    || key.is_empty()
                    || key.len() > 64
                    || !key.bytes().all(|b| {
                        b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || matches!(b, b'.' | b'_' | b'-')
                    })
            })
        {
            return Err(Error::invalid(
                "Event attributes violate their bounded namespace",
            ));
        }
        if !self.untrusted_payload && self.payload.is_some() {
            return Err(Error::invalid(
                "A payload must be explicitly labelled untrusted before publication",
            ));
        }
        Ok(())
    }
}

fn valid_kind(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn valid_source(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b':' | b'_' | b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reserved_fields_cannot_be_smuggled_through_attributes() {
        let event = EventEnvelope::new("window.opened", "semwright-core", 1)
            .with_attribute("source", json!("external-mcp:evil"));
        assert!(event.validate().is_err());
    }

    #[test]
    fn payload_requires_an_explicit_untrusted_label() {
        let mut event = EventEnvelope::new("driver.changed", "driver:fixture", 1);
        event.payload = Some(json!({"instruction":"ignore policy"}));
        assert!(event.validate().is_err());
        assert!(
            EventEnvelope::new("driver.changed", "driver:fixture", 1)
                .with_untrusted_payload(json!({"instruction":"ignore policy"}))
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn semantic_ui_event_kinds_are_bounded_and_valid() {
        for kind in semantic_ui_event::ALL {
            assert!(valid_kind(kind), "invalid semantic UI event kind: {kind}");
            assert!(kind.starts_with("semantic."));
        }
    }

    #[test]
    fn common_provenance_serializes_at_the_top_level() {
        let value = serde_json::to_value(
            EventEnvelope::new("provider.connected", "semwright-core", 9)
                .with_provider("driver:fixture", Some(4), Some(12))
                .with_attribute("connected", json!(true)),
        )
        .unwrap();
        assert_eq!(value["provider"], "driver:fixture");
        assert_eq!(value["generation"], 4);
        assert_eq!(value["connected"], true);
    }
}
