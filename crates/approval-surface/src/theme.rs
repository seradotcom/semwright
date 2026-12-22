//! Colors, kept equal to the Windows card's.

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
    /// The top line of a risky question and the last seconds of any.
    pub caution: Color,
    pub warning: Color,
    pub warning_text: Color,
    pub details: Color,
}

pub(crate) const MARK_BLUE: Color = rgb(0x23, 0x4e, 0xa2);
pub(crate) const MARK_CREAM: Color = rgb(0xfa, 0xf7, 0xef);
pub(crate) const BLACK: Color = rgb(0, 0, 0);
pub(crate) const BADGE_WORKING: Color = rgb(0x2e, 0xa0, 0x5b);
pub(crate) const BADGE_WAITING: Color = rgb(0xf0, 0x9a, 0x1a);
pub(crate) const BADGE_PAUSED: Color = rgb(0x6b, 0x72, 0x80);

const LIGHT: Theme = Theme {
    background: rgb(255, 254, 250),
    footer: rgb(247, 245, 238),
    line: rgb(226, 223, 213),
    text: rgb(27, 27, 25),
    muted: rgb(91, 94, 100),
    disabled: rgb(150, 148, 142),
    button: rgb(255, 255, 255),
    button_hover: rgb(250, 248, 242),
    edge: rgb(206, 202, 190),
    accent: rgb(35, 78, 162),
    accent_hover: rgb(47, 93, 182),
    accent_text: rgb(255, 255, 255),
    pressed: rgb(20, 46, 98),
    pressed_text: rgb(255, 255, 255),
    caution: rgb(214, 138, 0),
    warning: rgb(255, 241, 214),
    warning_text: rgb(122, 75, 0),
    details: rgb(245, 242, 234),
};

const DARK: Theme = Theme {
    background: rgb(36, 36, 34),
    footer: rgb(27, 27, 26),
    line: rgb(60, 59, 55),
    text: rgb(250, 247, 239),
    muted: rgb(188, 184, 174),
    disabled: rgb(120, 117, 110),
    button: rgb(52, 51, 48),
    button_hover: rgb(64, 63, 59),
    edge: rgb(80, 78, 72),
    accent: rgb(139, 167, 255),
    accent_hover: rgb(160, 183, 255),
    accent_text: rgb(16, 26, 56),
    pressed: rgb(35, 78, 162),
    pressed_text: rgb(255, 255, 255),
    caution: rgb(240, 170, 50),
    warning: rgb(74, 53, 0),
    warning_text: rgb(255, 213, 138),
    details: rgb(47, 46, 43),
};

impl Theme {
    pub fn of(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Light => LIGHT,
            Appearance::Dark => DARK,
        }
    }
}
