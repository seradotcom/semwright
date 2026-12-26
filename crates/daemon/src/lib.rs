//! Owner configuration, local IPC service and trusted operator console.
pub mod approval_card;
pub mod approval_dialog;
pub mod card_text;
pub mod client_questions;
pub mod config;
#[cfg(unix)]
pub mod console;
#[cfg(target_os = "windows")]
#[path = "console_windows.rs"]
pub mod console;
pub mod permissions_view;
pub mod permissions_window;
pub mod project_card;
pub mod safety;
pub mod server;
