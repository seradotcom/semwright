//! Application-neutral effect governance model.
//!
//! An adapter describes the object model it can read as an [`ApiSchema`], reports
//! document state as a [`StateTree`], and changes documents only through the closed
//! [`EffectOp`] algebra. Every operation is validated against the schema before it can
//! appear in an [`EffectPlan`]. The typed surface is derived from the schema; nothing
//! here can express generic operator invocation or code execution.
//!
//! This crate is pure: no I/O, native APIs or execution authority. Canonical JSON and
//! digests are shared with `semwright-semantic-composition`.

mod coverage;
mod engine;
pub mod governed;
mod op;
mod plan;
pub mod reference;
mod schema;
mod state;

pub use coverage::*;
pub use engine::*;
pub use op::*;
pub use plan::*;
pub use schema::*;
pub use semwright_semantic_composition::{
    ContractError, Digest, Result, canonical_bytes, canonical_digest, strict_decode,
};
pub use state::*;

/// Version of the effect governance contract carried by schemas, states and plans.
pub const EFFECT_CONTRACT_VERSION: u32 = 1;

/// Upper bound for types in one schema and for nodes in one state tree.
pub const MAX_TYPES: usize = 4096;
/// Upper bound for properties or collections declared on one type.
pub const MAX_MEMBERS_PER_TYPE: usize = 1024;
/// Upper bound for enum items in one value specification.
pub const MAX_ENUM_ITEMS: usize = 512;
/// Upper bound for parameters of one constructor.
pub const MAX_CONSTRUCTOR_PARAMS: usize = 32;
/// Upper bound for address path depth and state tree nesting.
pub const MAX_PATH_DEPTH: usize = 32;
/// Upper bound for state tree nodes.
pub const MAX_STATE_NODES: usize = 65_536;
/// Upper bound for operations in one plan.
pub const MAX_PLAN_OPS: usize = 4096;
/// Upper bound for a string value carried by a typed operation.
pub const MAX_STRING_VALUE_BYTES: usize = 65_536;
/// Upper bound for elements of an array value carried by a typed operation.
pub const MAX_ARRAY_ELEMENTS: usize = 4096;
/// Upper bound for the bytes a single bulk channel write may declare.
pub const MAX_BULK_BYTES: u64 = 1 << 34;
/// Upper bound for evidence items attached to one opaque change.
pub const MAX_EVIDENCE_ITEMS: usize = 64;
/// Upper bound for the text of one evidence value. Evidence reaches approval prompts,
/// so it stays short and scalar.
pub const MAX_EVIDENCE_VALUE_BYTES: usize = 512;

pub(crate) fn invalid(message: impl Into<String>) -> ContractError {
    ContractError::Invalid(message.into())
}

pub(crate) fn check(condition: bool, message: impl Into<String>) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(invalid(message))
    }
}

/// Identifiers are nonempty, bounded and free of control characters. The characters
/// `:`, `[` and `]` are reserved because they delimit operation keys.
pub(crate) fn identifier(value: &str, what: &str) -> Result<()> {
    check(
        !value.is_empty()
            && value.len() <= 256
            && !value
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '[' | ']')),
        format!("{what} must be a nonempty, bounded identifier without control or key delimiters"),
    )
}

/// Type and member identifiers also reserve `.`, which joins them in operation keys:
/// otherwise type `A.b` with member `c` and type `A` with member `b.c` would share the
/// key `app:A.b.c:set`, and keys are policy and audit subjects.
pub(crate) fn member_identifier(value: &str, what: &str) -> Result<()> {
    identifier(value, what)?;
    check(
        !value.contains('.'),
        format!("{what} must not contain the key separator `.`"),
    )
}

/// Keys name document content (datablock names, member names) and may contain any
/// printable text, so only length and control characters are restricted.
pub(crate) fn content_key(value: &str, what: &str) -> Result<()> {
    check(
        !value.is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control),
        format!("{what} must be nonempty, bounded and control-free"),
    )
}
