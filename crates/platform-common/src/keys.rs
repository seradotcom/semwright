//! Portable keyboard vocabulary for `input.key`.
//!
//! The public contract names keys with X11 keysyms (Latin-1 values, the `0x0100_0000`
//! Unicode range and the `0xff..` function-key block) plus an optional, closed set of
//! modifiers. Backends translate a [`Key`] to their native code; nothing here touches
//! a desktop API, so the parsing and the shortcut policy are tested on every host.
use semwright_types::{Error, ErrorCode, Result};
use serde_json::Value;

/// A held modifier. `Meta` is the Windows key on Windows and Command on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Modifier {
    Ctrl,
    Shift,
    Alt,
    Meta,
}

impl Modifier {
    pub fn name(self) -> &'static str {
        match self {
            Modifier::Ctrl => "ctrl",
            Modifier::Shift => "shift",
            Modifier::Alt => "alt",
            Modifier::Meta => "meta",
        }
    }
}

/// A non-modifier key that the contract can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A printable character (keysym 0x20..=0x7e, 0xa0..=0xff or the Unicode keysym range).
    Char(char),
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Up,
    Right,
    Down,
    /// F1..=F24.
    Function(u8),
}

/// Map an X11 keysym to a [`Key`]. Modifier keysyms (Shift_L, Control_L, ...) are not
/// keys here: a modifier is only ever held around another key, never left pressed.
pub fn key_from_keysym(keysym: u64) -> Result<Key> {
    let key = match keysym {
        0xff0d | 0xff8d => Key::Enter,
        0xff09 => Key::Tab,
        0xff1b => Key::Escape,
        0xff08 => Key::Backspace,
        0xffff => Key::Delete,
        0xff63 => Key::Insert,
        0xff50 => Key::Home,
        0xff57 => Key::End,
        0xff55 => Key::PageUp,
        0xff56 => Key::PageDown,
        0xff51 => Key::Left,
        0xff52 => Key::Up,
        0xff53 => Key::Right,
        0xff54 => Key::Down,
        0xffbe..=0xffd5 => Key::Function((keysym - 0xffbe + 1) as u8),
        0x20..=0x7e | 0xa0..=0xff => Key::Char(char::from(keysym as u8)),
        0x0100_0020..=0x0110_ffff => {
            let scalar = (keysym - 0x0100_0000) as u32;
            let character = char::from_u32(scalar)
                .filter(|c| !c.is_control())
                .ok_or_else(|| Error::invalid("Keysym is not a printable Unicode scalar"))?;
            Key::Char(character)
        }
        _ => {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Keysym has no portable key mapping; use input.type for text",
            ));
        }
    };
    Ok(key)
}

/// Parse the optional `modifiers` argument: unique names from the closed set, returned
/// in a canonical order so the press/release sequence does not depend on argument order.
pub fn parse_modifiers(args: &Value) -> Result<Vec<Modifier>> {
    let Some(value) = args.get("modifiers") else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .ok_or_else(|| Error::invalid("modifiers must be an array"))?;
    if items.len() > 4 {
        return Err(Error::invalid("At most four modifiers are allowed"));
    }
    let mut modifiers = Vec::with_capacity(items.len());
    for item in items {
        let modifier = match item.as_str() {
            Some("ctrl") => Modifier::Ctrl,
            Some("shift") => Modifier::Shift,
            Some("alt") => Modifier::Alt,
            Some("meta") => Modifier::Meta,
            _ => {
                return Err(Error::invalid(
                    "modifiers accepts only ctrl, shift, alt and meta",
                ));
            }
        };
        if modifiers.contains(&modifier) {
            return Err(Error::invalid("modifiers must not repeat"));
        }
        modifiers.push(modifier);
    }
    modifiers.sort();
    Ok(modifiers)
}

/// Reject modifiers on a backend that cannot hold them. Silently dropping a modifier
/// would turn a shortcut into a plain key press (Ctrl+W into typing "w").
pub fn require_no_modifiers(args: &Value, backend: &str) -> Result<()> {
    if parse_modifiers(args)?.is_empty() {
        Ok(())
    } else {
        Err(Error::new(
            ErrorCode::Unsupported,
            format!("The {backend} input backend does not support key modifiers yet"),
        ))
    }
}

/// Shortcuts that act on the desktop shell rather than on the focused window: switching
/// or closing windows, opening the Start menu or Task Manager, or any Windows-key chord.
/// `input.key` is scoped to one focused window, so these are refused; window changes go
/// through `window.focus` / `window.close`, which carry their own approval.
pub fn windows_shell_shortcut(modifiers: &[Modifier], key: Key) -> bool {
    let has = |m| modifiers.contains(&m);
    if has(Modifier::Meta) {
        return true;
    }
    match key {
        Key::Tab | Key::Escape if has(Modifier::Alt) => true,
        Key::Escape if has(Modifier::Ctrl) => true,
        Key::Function(4) if has(Modifier::Alt) => true,
        Key::Delete if has(Modifier::Ctrl) && has(Modifier::Alt) => true,
        _ => false,
    }
}

/// macOS counterpart: app switching, quitting, hiding or minimizing the application, the
/// force-quit panel, Spotlight, logout and screen lock act outside the focused window.
pub fn macos_shell_shortcut(modifiers: &[Modifier], key: Key) -> bool {
    let has = |m| modifiers.contains(&m);
    let lower = match key {
        Key::Char(c) => Some(c.to_ascii_lowercase()),
        _ => None,
    };
    if has(Modifier::Meta) {
        if matches!(key, Key::Tab | Key::Escape) || lower == Some(' ') {
            return true;
        }
        // Quit (also Ctrl/Shift+Cmd+Q: lock screen, log out), hide and minimize.
        if matches!(lower, Some('q' | 'h' | 'm')) {
            return true;
        }
    }
    if has(Modifier::Ctrl) && key == Key::Function(2) {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keysyms_map_to_portable_keys() {
        assert_eq!(key_from_keysym(0x73).unwrap(), Key::Char('s'));
        assert_eq!(key_from_keysym(0x53).unwrap(), Key::Char('S'));
        assert_eq!(key_from_keysym(0x20).unwrap(), Key::Char(' '));
        assert_eq!(key_from_keysym(0xe9).unwrap(), Key::Char('é'));
        assert_eq!(key_from_keysym(0x0100_20ac).unwrap(), Key::Char('€'));
        assert_eq!(key_from_keysym(0xff0d).unwrap(), Key::Enter);
        assert_eq!(key_from_keysym(0xff1b).unwrap(), Key::Escape);
        assert_eq!(key_from_keysym(0xff53).unwrap(), Key::Right);
        assert_eq!(key_from_keysym(0xffbe).unwrap(), Key::Function(1));
        assert_eq!(key_from_keysym(0xffc9).unwrap(), Key::Function(12));
        assert_eq!(key_from_keysym(0xffd5).unwrap(), Key::Function(24));
    }

    #[test]
    fn modifier_keysyms_and_control_codes_are_not_keys() {
        // Shift_L, Control_L, Alt_L, Super_L: holding one alone would leak state.
        for keysym in [0xffe1, 0xffe3, 0xffe9, 0xffeb, 0x0, 0x1b, 0x0100_0007] {
            assert!(key_from_keysym(keysym).is_err(), "{keysym:#x}");
        }
    }

    #[test]
    fn modifiers_are_closed_unique_and_canonical() {
        assert!(parse_modifiers(&json!({})).unwrap().is_empty());
        assert_eq!(
            parse_modifiers(&json!({"modifiers": ["shift", "ctrl"]})).unwrap(),
            vec![Modifier::Ctrl, Modifier::Shift]
        );
        assert!(parse_modifiers(&json!({"modifiers": ["ctrl", "ctrl"]})).is_err());
        assert!(parse_modifiers(&json!({"modifiers": ["hyper"]})).is_err());
        assert!(parse_modifiers(&json!({"modifiers": "ctrl"})).is_err());
        assert!(require_no_modifiers(&json!({"modifiers": []}), "x11").is_ok());
        let error = require_no_modifiers(&json!({"modifiers": ["ctrl"]}), "x11").unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);
    }

    #[test]
    fn shell_shortcuts_are_refused_but_app_shortcuts_are_not() {
        use Modifier::*;
        assert!(windows_shell_shortcut(&[Alt], Key::Tab));
        assert!(windows_shell_shortcut(&[Alt], Key::Function(4)));
        assert!(windows_shell_shortcut(&[Ctrl], Key::Escape));
        assert!(windows_shell_shortcut(&[Ctrl, Shift], Key::Escape));
        assert!(windows_shell_shortcut(&[Meta], Key::Char('r')));
        assert!(windows_shell_shortcut(&[Ctrl, Alt], Key::Delete));
        assert!(!windows_shell_shortcut(&[Ctrl], Key::Char('s')));
        assert!(!windows_shell_shortcut(&[Ctrl, Shift], Key::Char('p')));
        assert!(!windows_shell_shortcut(&[], Key::Escape));
        assert!(!windows_shell_shortcut(&[Ctrl], Key::Tab));

        assert!(macos_shell_shortcut(&[Meta], Key::Char('q')));
        assert!(macos_shell_shortcut(&[Meta], Key::Tab));
        assert!(macos_shell_shortcut(&[Meta], Key::Char(' ')));
        assert!(macos_shell_shortcut(&[Alt, Meta], Key::Escape));
        assert!(!macos_shell_shortcut(&[Meta], Key::Char('s')));
        assert!(!macos_shell_shortcut(&[Meta, Shift], Key::Char('p')));
    }
}
