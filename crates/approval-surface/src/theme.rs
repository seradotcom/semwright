//! Colors close to each system's own dialogs. The card has the Windows card's layout and rules.

/// An opaque color.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Color(pub u8, pub u8, pub u8);

const fn rgb(red: u8, green: u8, blue: u8) -> Color {
    Color(red, green, blue)
}

/// The person's light or dark setting.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Appearance {
    #[default]
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Theme {
    pub background: Color,
    pub footer: Color,
    pub line: Color,
    pub text: Color,
    pub muted: Color,
    pub disabled: Color,
    pub button: Color,
    pub button_hover: Color,
    pub edge: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub accent_text: Color,
    /// Any button while the mouse holds it down.
    pub pressed: Color,
    pub pressed_text: Color,
    /// The top line of a risky question, which others do not have.
    pub caution: Color,
    pub warning: Color,
    pub warning_text: Color,
    pub details: Color,
    /// The last seconds, on a button.
    pub hurry: Color,
    /// The card's own edge. macOS draws a shadow instead.
    pub outline: Color,
    /// How round the buttons are, in pixels at normal scale.
    pub corner: f32,
}

/// Whose dialogs the card resembles.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum System {
    Mac,
    Linux,
}

impl System {
    pub const HERE: Self = if cfg!(target_os = "macos") {
        Self::Mac
    } else {
        Self::Linux
    };
}

pub(crate) const MARK_BLUE: Color = rgb(0x23, 0x4e, 0xa2);
pub(crate) const MARK_CREAM: Color = rgb(0xfa, 0xf7, 0xef);
pub(crate) const BLACK: Color = rgb(0, 0, 0);
pub(crate) const BADGE_WORKING: Color = rgb(0x2e, 0xa0, 0x5b);
pub(crate) const BADGE_WAITING: Color = rgb(0xf0, 0x9a, 0x1a);
pub(crate) const BADGE_PAUSED: Color = rgb(0x6b, 0x72, 0x80);

const MAC_LIGHT: Theme = Theme {
    background: rgb(246, 246, 246),
    footer: rgb(246, 246, 246),
    line: rgb(246, 246, 246),
    text: rgb(30, 30, 30),
    muted: rgb(92, 92, 96),
    disabled: rgb(160, 160, 164),
    button: rgb(225, 225, 228),
    button_hover: rgb(214, 214, 218),
    edge: rgb(225, 225, 228),
    accent: rgb(0, 106, 226),
    accent_hover: rgb(0, 95, 205),
    accent_text: rgb(255, 255, 255),
    pressed: rgb(0, 74, 166),
    pressed_text: rgb(255, 255, 255),
    caution: rgb(214, 120, 0),
    warning: rgb(255, 240, 210),
    warning_text: rgb(122, 72, 0),
    details: rgb(234, 234, 236),
    hurry: rgb(144, 70, 0),
    outline: rgb(246, 246, 246),
    corner: 6.0,
};

const MAC_DARK: Theme = Theme {
    background: rgb(44, 44, 46),
    footer: rgb(44, 44, 46),
    line: rgb(44, 44, 46),
    text: rgb(245, 245, 247),
    muted: rgb(212, 212, 217),
    disabled: rgb(122, 122, 128),
    button: rgb(76, 76, 80),
    button_hover: rgb(90, 90, 95),
    edge: rgb(76, 76, 80),
    accent: rgb(10, 108, 230),
    accent_hover: rgb(8, 94, 204),
    accent_text: rgb(255, 255, 255),
    pressed: rgb(0, 74, 166),
    pressed_text: rgb(255, 255, 255),
    caution: rgb(255, 170, 50),
    warning: rgb(78, 56, 10),
    warning_text: rgb(255, 214, 140),
    details: rgb(56, 56, 59),
    hurry: rgb(255, 204, 130),
    outline: rgb(44, 44, 46),
    corner: 6.0,
};

const LINUX_LIGHT: Theme = Theme {
    background: rgb(250, 250, 251),
    footer: rgb(250, 250, 251),
    line: rgb(250, 250, 251),
    text: rgb(46, 46, 50),
    muted: rgb(94, 94, 100),
    disabled: rgb(160, 160, 165),
    button: rgb(230, 230, 231),
    button_hover: rgb(220, 220, 222),
    edge: rgb(230, 230, 231),
    accent: rgb(42, 116, 208),
    accent_hover: rgb(35, 103, 190),
    accent_text: rgb(255, 255, 255),
    pressed: rgb(26, 80, 150),
    pressed_text: rgb(255, 255, 255),
    caution: rgb(205, 120, 0),
    warning: rgb(255, 240, 205),
    warning_text: rgb(120, 72, 0),
    details: rgb(240, 240, 241),
    hurry: rgb(145, 72, 0),
    outline: rgb(205, 205, 208),
    corner: 9.0,
};

const LINUX_DARK: Theme = Theme {
    background: rgb(54, 54, 58),
    footer: rgb(54, 54, 58),
    line: rgb(54, 54, 58),
    text: rgb(255, 255, 255),
    muted: rgb(212, 212, 217),
    disabled: rgb(130, 130, 136),
    button: rgb(76, 76, 81),
    button_hover: rgb(88, 88, 94),
    edge: rgb(76, 76, 81),
    accent: rgb(42, 116, 208),
    accent_hover: rgb(35, 103, 190),
    accent_text: rgb(255, 255, 255),
    pressed: rgb(26, 80, 150),
    pressed_text: rgb(255, 255, 255),
    caution: rgb(255, 190, 80),
    warning: rgb(84, 62, 16),
    warning_text: rgb(255, 218, 150),
    details: rgb(66, 66, 71),
    hurry: rgb(255, 200, 115),
    outline: rgb(80, 80, 86),
    corner: 9.0,
};

impl Theme {
    pub fn of(system: System, appearance: Appearance) -> Self {
        match (system, appearance) {
            (System::Mac, Appearance::Light) => MAC_LIGHT,
            (System::Mac, Appearance::Dark) => MAC_DARK,
            (System::Linux, Appearance::Light) => LINUX_LIGHT,
            (System::Linux, Appearance::Dark) => LINUX_DARK,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How far apart two colors are for reading, from 1 to 21.
    fn contrast(one: Color, other: Color) -> f64 {
        let light = |color: Color| {
            let part = |value: u8| {
                let value = f64::from(value) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * part(color.0) + 0.7152 * part(color.1) + 0.0722 * part(color.2) + 0.05
        };
        let (one, other) = (light(one), light(other));
        one.max(other) / one.min(other)
    }

    #[test]
    fn every_text_can_be_read() {
        for system in [System::Mac, System::Linux] {
            for appearance in [Appearance::Light, Appearance::Dark] {
                let theme = Theme::of(system, appearance);
                for (text, behind) in [
                    (theme.text, theme.background),
                    (theme.muted, theme.background),
                    (theme.muted, theme.details),
                    (theme.text, theme.details),
                    (theme.text, theme.button),
                    (theme.text, theme.button_hover),
                    (theme.muted, theme.button),
                    (theme.muted, theme.button_hover),
                    (theme.hurry, theme.button),
                    (theme.hurry, theme.button_hover),
                    (theme.accent_text, theme.accent),
                    (theme.accent_text, theme.accent_hover),
                    (theme.pressed_text, theme.pressed),
                    (theme.warning_text, theme.warning),
                ] {
                    let contrast = contrast(text, behind);
                    assert!(
                        contrast >= 4.5,
                        "{system:?} {appearance:?} {text:?} on {behind:?}: {contrast:.2}"
                    );
                }
            }
        }
    }
}
