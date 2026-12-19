//! First-party application-native adapters. They never evaluate agent-supplied code.
#[cfg(unix)]
pub mod blender;
#[cfg(any(unix, windows))]
pub mod chromium;
