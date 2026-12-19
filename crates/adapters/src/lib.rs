//! First-party application-native adapters. They never evaluate agent-supplied code.
pub mod blender;
#[cfg(any(unix, windows))]
pub mod chromium;
