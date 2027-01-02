//! Blender Composition profile and effect comparison; authority remains in the Broker and Driver Host.
pub mod authoring;
pub mod consequences;
pub mod effect;

/// The longest a session runner waits for Blender to start and answer for the first time. Windows
/// takes all of it, because the system checks every file of the release on its first start.
pub const BLENDER_STARTUP_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
