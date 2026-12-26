//! Offline semantic video editing. No network client, shell, Python runtime or native FFI to MLT.
//! Linux confinement is a separate module. All native application support is conservatively gated.
// The imported bounded parsers intentionally use sequential guards so every rejected condition
// keeps its own error classification. Collapsing them would make that review surface less clear.
#![allow(clippy::collapsible_if, clippy::type_complexity)]
pub mod adapters;
pub mod app;
pub mod caption_pixels;
pub mod catalog;
pub mod color;
pub mod domain;
pub mod edit;
pub mod error;
pub mod fs;
pub mod hash;
pub mod jobs;
pub mod join;
pub mod json;
pub mod model;
#[doc(hidden)]
pub mod originals;
pub mod refs;
pub mod runtime;
pub mod sync;
pub mod time;
pub mod wire;
pub mod xml;
pub use error::{Error, Result};
