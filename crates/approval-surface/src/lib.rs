//! The approval card for desktops other than Windows: one layout, one look and one set of
//! rules for what counts as an answer, with a thin window layer for each system.
//!
//! The card never takes focus and has no child controls, so nothing exposes a button another
//! program could invoke. A press counts only when the window layer can tie it to a person's
//! input device, after the card has been on screen for a moment, and only if press and release
//! are on the same button. Each window layer documents what its system lets it prove; see
//! [`ClickProof`].
//!
//! Windows has its own card, so this crate is empty there.
#![cfg(any(target_os = "linux", target_os = "macos"))]
mod card;
mod draw;
mod text;
mod theme;

#[cfg(target_os = "linux")]
mod linux;
mod model;
mod own_input;
#[cfg(target_os = "linux")]
mod services;
mod tray;
#[cfg(target_os = "linux")]
mod tray_linux;
#[cfg(target_os = "macos")]
mod tray_macos;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
pub use macos::{Desktop, with_desktop};

#[cfg(target_os = "linux")]
pub use linux::{Desktop, Display};

use std::{path::PathBuf, time::Duration};

pub use draw::IconImage;
pub use theme::Appearance;

/// What the person did on the surface. Delivered on the UI thread: handlers must not block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopEvent {
    /// A card button was pressed by a person.
    Pressed { card: u64, button: usize },
    /// The stop shortcut, or the stop item in the status icon's menu.
    Stop,
    /// The pause item in the status icon's menu.
    Pause,
    /// The resume item in the status icon's menu. Not proof of a person; see [`ClickProof`] for
    /// what is.
    Resume,
    /// Real keyboard or mouse button input outside Semwright's own windows. Reported at most
    /// every 250 ms.
    PersonInput,
    /// The display was lost, or the surface failed. No card can be shown or answered any more,
    /// and nobody's use of the computer is noticed. Stop, pause and resume still arrive.
    Closed,
}

/// What the status icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indicator {
    Idle,
    Working,
    /// A question waits for an answer.
    Waiting,
    Paused,
}

/// How well the system lets the card tell a person's click from one another program made.
///
/// This is only about who clicked. On every system the caller must also keep Semwright's own
/// pointer still while a card is open: moving it under a person's click needs no forged one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickProof {
    /// The system names the device behind each click, and clicks made through its test
    /// interface are rejected. A virtual device created with system privileges still looks
    /// real.
    Device,
    /// The system records which program posted a click, and those are rejected, but it does not
    /// promise that the record cannot be changed.
    Reported,
    /// The system does not say where a click came from. Other programs that already control the
    /// pointer cannot be recognised.
    None,
}

/// The global stop shortcut, as shown in menus and documentation.
pub const STOP_SHORTCUT: &str = "Ctrl+Alt+Shift+S";

/// What a card says. Every string is drawn as plain text; the caller has already made any
/// text it did not write itself safe to show.
#[derive(Debug, Clone, Default)]
pub struct CardContent {
    pub heading: String,
    pub lead: String,
    /// A short label that stands out, for actions that need care.
    pub warning: Option<String>,
    /// Always visible, in smaller text. May be empty.
    pub notes: String,
    /// The exact request, behind a "Details" line the person can open. May be empty.
    pub details: String,
    /// Whether the details start open.
    pub details_open: bool,
    /// The program the question is about: its name, for a letter while there is no icon.
    pub program: Option<String>,
    /// Its file. Only a path the broker resolved.
    pub executable: Option<PathBuf>,
    pub buttons: Vec<String>,
    /// The button drawn as the usual answer, if any.
    pub primary: Option<usize>,
    /// The button that says no. Running out of time counts as the same answer, so the time left
    /// is shown on it.
    pub decline: Option<usize>,
    /// How long the question stays open. Only the caller ends it. Needs `decline`.
    pub expires_in: Option<Duration>,
}
