//! How a command affects the person's desktop while an agent works.
//!
//! Safety and interference are separate questions: an agent allowed to change a Blender
//! scene is not thereby allowed to take the keyboard focus or move the cursor while the
//! person types in another application. This table is the single place that answers the
//! interference question for built-in commands, so project policy, `permissions check`
//! and the permissions window describe the same behaviour.
//!
//! The table is conservative: when a command's effect depends on the application (a UI
//! Automation invoke that some apps answer by activating their window), it says
//! [`FocusEffect::Possible`] rather than promising nothing happens.
use serde::Serialize;
use serde_json::Value;

/// Whether running a command can move keyboard focus to another window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusEffect {
    /// The command never changes the foreground window.
    Never,
    /// The command asks the system not to activate anything, but the target application
    /// can still activate itself when the system allows it (Windows only lets it while the
    /// person is not using the computer).
    Unlikely,
    /// The target application decides, for example a dialog it opens in response.
    Possible,
    /// Changing the foreground window is what the command does.
    Always,
}

/// The desktop side effects of one command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DesktopEffects {
    pub focus: FocusEffect,
    /// Moves the person's real cursor or presses its buttons.
    pub moves_pointer: bool,
    /// Sends synthetic key presses to the foreground window.
    pub sends_keys: bool,
    /// Only works while its target is the foreground window, so a task built on it needs
    /// the person to hand over the window (or a `window.focus` that takes it).
    pub needs_foreground: bool,
}

impl DesktopEffects {
    pub const BACKGROUND: Self = Self {
        focus: FocusEffect::Never,
        moves_pointer: false,
        sends_keys: false,
        needs_foreground: false,
    };

    const fn focus(focus: FocusEffect) -> Self {
        Self {
            focus,
            ..Self::BACKGROUND
        }
    }

    /// Runs without touching focus, cursor or keyboard.
    pub fn is_background(&self) -> bool {
        *self == Self::BACKGROUND
    }

    /// Uses the person's pointer or keyboard (the "move the cursor or type" policy row).
    pub fn uses_pointer_or_keyboard(&self) -> bool {
        self.moves_pointer || self.sends_keys
    }
}

/// Whether `app.launch` on this platform can start an application without activating it.
pub const fn launch_can_stay_in_background() -> bool {
    cfg!(target_os = "windows")
}

/// The desktop effects of `command` with `args`. Commands this table does not name
/// (drivers, filesystem, jobs, reads) run in the background.
pub fn desktop_effects(command: &str, args: &Value) -> DesktopEffects {
    use FocusEffect::*;
    match command {
        "window.focus" | "browser.tab.focus" => DesktopEffects::focus(Always),
        "app.launch" => {
            let foreground = args
                .get("foreground")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if foreground {
                DesktopEffects::focus(Always)
            } else if launch_can_stay_in_background() {
                DesktopEffects::focus(Unlikely)
            } else {
                DesktopEffects::focus(Possible)
            }
        }
        // The system capture picker is a window the person has to answer.
        "screen.capture" | "screen.stream.start" => DesktopEffects::focus(Always),
        // Closing can raise a "save changes?" prompt; UI Automation patterns and
        // browser windows are answered by the application, which may activate itself.
        "app.close" | "window.close" | "ui.invoke" | "ui.set_text" | "ui.set_value"
        | "ui.toggle" | "ui.select" | "ui.expand" | "browser.launch" | "browser.tab.open" => {
            DesktopEffects::focus(Possible)
        }
        "input.key" | "input.type" => DesktopEffects {
            sends_keys: true,
            needs_foreground: true,
            ..DesktopEffects::BACKGROUND
        },
        "pointer.move" | "pointer.click" | "pointer.scroll" | "pointer.click_at"
        | "pointer.drag" => DesktopEffects {
            moves_pointer: true,
            needs_foreground: true,
            ..DesktopEffects::BACKGROUND
        },
        // Observation and window geometry never activate a window.
        "app.list"
        | "window.list"
        | "window.move"
        | "window.resize"
        | "ui.snapshot"
        | "ui.find"
        | "ui.hit_test"
        | "ui.inspect"
        | "ui.read_text"
        | "ui.get_value"
        | "screen.capture_window"
        | "screen.read_elements"
        | "screen.stream_info"
        | "screen.stream.capture"
        | "screen.stream.stop"
        | "clipboard.read"
        | "clipboard.write" => DesktopEffects::BACKGROUND,
        // The private browser is driven over CDP: no system cursor or keyboard.
        command if command.starts_with("browser.") => DesktopEffects::BACKGROUND,
        // An unlisted command of a desktop family is treated cautiously.
        command if command.starts_with("input.") || command.starts_with("pointer.") => {
            DesktopEffects {
                focus: Possible,
                moves_pointer: true,
                sends_keys: true,
                needs_foreground: true,
            }
        }
        command
            if DESKTOP_FAMILIES
                .iter()
                .any(|family| command.starts_with(family)) =>
        {
            DesktopEffects::focus(Possible)
        }
        // Drivers, files, jobs and the rest of the core do not touch the desktop.
        _ => DesktopEffects::BACKGROUND,
    }
}

/// Command families that act on the person's desktop. A command in one of them that the
/// table does not name is assumed to be able to take focus.
const DESKTOP_FAMILIES: &[&str] = &["app.", "window.", "ui.", "screen.", "portal.", "desktop."];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn focus_changes_are_named() {
        assert_eq!(
            desktop_effects("window.focus", &json!({})).focus,
            FocusEffect::Always
        );
        assert_eq!(
            desktop_effects(
                "app.launch",
                &json!({"application":"blender","foreground":true})
            )
            .focus,
            FocusEffect::Always
        );
        let background_launch = desktop_effects("app.launch", &json!({"application":"blender"}));
        if cfg!(target_os = "windows") {
            assert_eq!(background_launch.focus, FocusEffect::Unlikely);
        } else {
            assert_eq!(background_launch.focus, FocusEffect::Possible);
        }
        assert_eq!(
            desktop_effects("ui.invoke", &json!({})).focus,
            FocusEffect::Possible
        );
    }

    #[test]
    fn pointer_and_keyboard_need_the_foreground() {
        for command in ["input.key", "input.type"] {
            let effects = desktop_effects(command, &json!({}));
            assert!(effects.sends_keys && effects.needs_foreground);
            assert!(effects.uses_pointer_or_keyboard());
        }
        for command in [
            "pointer.move",
            "pointer.click",
            "pointer.scroll",
            "pointer.click_at",
            "pointer.drag",
        ] {
            let effects = desktop_effects(command, &json!({}));
            assert!(effects.moves_pointer && effects.needs_foreground);
            assert_eq!(effects.focus, FocusEffect::Never);
        }
    }

    #[test]
    fn drivers_reads_and_browser_dom_work_in_the_background() {
        for command in [
            "blender.object.create",
            "ui.snapshot",
            "ui.find",
            "window.list",
            "window.move",
            "window.resize",
            "screen.capture_window",
            "screen.read_elements",
            "browser.element.click",
            "browser.dom.fill",
            "filesystem.read",
        ] {
            assert!(
                desktop_effects(command, &json!({})).is_background(),
                "{command} should run in the background"
            );
        }
    }

    #[test]
    fn every_builtin_desktop_command_is_classified_on_purpose() {
        // A new window/input/pointer/app command must be added to the table above (or to
        // this list of background commands) rather than defaulting silently.
        let commands: Vec<Value> =
            serde_json::from_str(include_str!("../../../schemas/commands.json")).unwrap();
        let background = ["app.list", "window.list", "window.move", "window.resize"];
        for command in commands {
            let name = command["name"].as_str().unwrap();
            let family = name.split('.').next().unwrap();
            if !matches!(family, "app" | "window" | "input" | "pointer") {
                continue;
            }
            let effects = desktop_effects(name, &json!({}));
            assert!(
                !effects.is_background() || background.contains(&name),
                "{name} is not classified in desktop_effects"
            );
        }
    }

    #[test]
    fn unlisted_desktop_commands_are_cautious() {
        assert_eq!(
            desktop_effects("window.minimize", &json!({})).focus,
            FocusEffect::Possible
        );
        let unknown_input = desktop_effects("pointer.long_press", &json!({}));
        assert!(unknown_input.moves_pointer && unknown_input.sends_keys);
        assert_eq!(unknown_input.focus, FocusEffect::Possible);
        assert!(desktop_effects("driver.godot.adoption.scan", &json!({})).is_background());
    }
}
