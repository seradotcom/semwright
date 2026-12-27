//! The permissions panel: an ordinary window the owner opens from the tray, drawn like a page of
//! Windows' settings: rows with their choices at the right, and a bar at the bottom while
//! something is unsaved. It knows nothing about permissions; the daemon sends lines and receives
//! presses. Like the card, it accepts a press only when the low-level hook saw a person's click
//! on it, so a program that posts or injects clicks cannot change what an agent may do.
use super::look::{DARK, PanelFonts, dark_title, rounded_box};
use super::*;
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, ICON_BIG, ICON_SMALL, IsIconic, MINMAXINFO, SW_RESTORE, SW_SHOW,
    SW_SHOWNOACTIVATE, SWP_NOZORDER, SendMessageW, WM_CLOSE, WM_GETMINMAXINFO, WM_SETICON,
    WM_SETTINGCHANGE, WM_SIZE, WM_THEMECHANGED, WM_WINDOWPOSCHANGED,
};

// Layout in 96-DPI pixels.
const PANEL_WIDTH: i32 = 680;
const PANEL_HEIGHT: i32 = 740;
const MIN_WIDTH: i32 = 520;
const MIN_HEIGHT: i32 = 360;
const SIDE: i32 = 24;
const TOP: i32 = 16;
const LINE_GAP: i32 = 4;
const HEADING_ABOVE: i32 = 20;
const HEADING_BELOW: i32 = 8;
const ROW_HEIGHT: i32 = 48;
const ROW_PADDING: i32 = 16;
const ROW_INSET: i32 = 8;
const CHOICE_WIDTH: i32 = 72;
/// Between the edge of a row of choices and the current one.
const CHOICE_EDGE: i32 = 2;
const SWITCH_WIDTH: i32 = 40;
const SWITCH_HEIGHT: i32 = 20;
const SWITCH_LABEL: i32 = 36;
const CORNER: i32 = 6;
const BUTTON_CORNER: i32 = 4;
const BUTTON_MIN: i32 = 96;
const BAR_PADDING: i32 = 14;

/// How a panel line is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelStyle {
    /// The name of the page, large, with its buttons at the right.
    Title,
    Heading,
    /// Text with its buttons below it.
    Text,
    Note,
    /// A row of a card: text at the left, buttons at the right. Rows that follow one another
    /// share a card.
    Row,
    /// In the bar at the bottom, which stays in place while the rest scrolls.
    Bar,
    BarNote,
}

/// How a line's buttons are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelPress {
    /// Ordinary buttons.
    Buttons,
    /// Ordinary buttons, the first one in the accent color.
    Primary,
    /// One of several choices; the selected one is current.
    Choices,
    /// One button that is a switch, on when it is selected.
    Switch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelButton {
    pub label: String,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelLine {
    pub style: PanelStyle,
    pub text: String,
    /// Smaller text under a row's.
    pub detail: String,
    pub press: PanelPress,
    pub buttons: Vec<PanelButton>,
}

/// What the panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelPage {
    /// Tells one page from another: a page the person has not seen starts at its top, and its
    /// buttons wait longer.
    pub key: String,
    pub title: String,
    pub lines: Vec<PanelLine>,
}

/// A line with its strings ready to draw.
struct Drawn {
    line: PanelLine,
    text: Vec<u16>,
    detail: Vec<u16>,
    labels: Vec<Vec<u16>>,
}

impl Drawn {
    fn new(line: PanelLine) -> Self {
        Self {
            text: wide(&line.text),
            detail: wide(&line.detail),
            labels: line.buttons.iter().map(|b| wide(&b.label)).collect(),
            line,
        }
    }

    fn in_bar(&self) -> bool {
        matches!(self.line.style, PanelStyle::Bar | PanelStyle::BarNote)
    }
}

/// Where a line is: from the top of the page, or from the top of the bar for its lines.
#[derive(Default)]
struct Laid {
    text: RECT,
    detail: RECT,
    /// The whole row of a card.
    row: RECT,
    buttons: Vec<RECT>,
}

pub(super) struct Panel {
    revision: u64,
    key: String,
    lines: Vec<Drawn>,
    laid: Vec<Laid>,
    /// The boxes behind rows that follow one another.
    cards: Vec<RECT>,
    content_height: i32,
    /// Height of the part that scrolls. The bar is below it.
    view: i32,
    scroll: i32,
    pressed: Option<(usize, usize)>,
    hover: Option<(usize, usize)>,
    /// The line pressed last, kept in view when the bar appears over it.
    keep: Option<usize>,
    /// When this content was first painted. `None` until then.
    visible_since: Option<Instant>,
    /// How long this content must have been visible before a press on it counts.
    arming: Duration,
    /// The person has not seen this page before, so its buttons look disabled until they work.
    new_page: bool,
    fonts: Option<PanelFonts>,
    theme: Theme,
    /// The window's rectangle as this thread's window procedure last saw it, in the
    /// per-monitor-aware coordinates the hook reports.
    pub(super) screen_rect: RECT,
}

impl Panel {
    /// Whether a click made at `at` can be about this content. Every press redraws the panel,
    /// so the second half of a double click would otherwise land on content nobody has read.
    fn armed(&self, at: Instant) -> bool {
        self.visible_since
            .is_some_and(|since| at.saturating_duration_since(since) >= self.arming)
    }

    /// A press begins at `at`, on `point` of the client area.
    fn press(&mut self, at: Instant, point: POINT) {
        self.pressed = self
            .armed(at)
            .then(|| button_at_point(self, point))
            .flatten();
    }
}

/// How long new content waits for its first press: past the system's double-click time, and
/// as long as the card when the page is new to the person.
fn arming(same_page: bool) -> Duration {
    // SAFETY: a plain query of a system setting, in milliseconds.
    let double_click = Duration::from_millis(unsafe { GetDoubleClickTime() }.into());
    if same_page {
        double_click
    } else {
        double_click.max(ARMING_DELAY)
    }
}

pub(super) enum PanelCommand {
    Show {
        revision: u64,
        page: PanelPage,
        activate: bool,
    },
    Close,
}

/// Whether a low-level hook point lies on the visible panel.
pub(super) fn on_panel(ui: &Ui, point: POINT) -> bool {
    let window = ui.panel_window;
    let Some(panel) = ui.panel.as_ref() else {
        return false;
    };
    // SAFETY: a plain query on the panel window this thread owns.
    if window.is_null() || unsafe { IsWindowVisible(window) } == 0 {
        return false;
    }
    contains(&panel.screen_rect, point)
}

fn dpi_of(window: HWND) -> u32 {
    // SAFETY: a plain query on a window this thread owns.
    match unsafe { GetDpiForWindow(window) } {
        0 => 96,
        dpi => dpi,
    }
}

pub(super) fn handle(command: PanelCommand) {
    match command {
        PanelCommand::Show {
            revision,
            page,
            activate,
        } => show(revision, page, activate),
        PanelCommand::Close => close(false),
    }
}

/// Give the window Semwright's icon at its scale, and a title bar in the person's colors.
fn dress(window: HWND) {
    let dpi = dpi_of(window);
    let icons = [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)].map(|(kind, metric)| {
        // SAFETY: a plain query of a system size.
        let size = unsafe { GetSystemMetricsForDpi(metric, dpi) };
        (kind, mark::mark_icon(size, Indicator::Idle))
    });
    for (kind, icon) in &icons {
        if let Some(icon) = icon {
            // SAFETY: this thread's window; the icon is kept until another replaces it.
            unsafe { SendMessageW(window, WM_SETICON, *kind as WPARAM, icon.handle() as LPARAM) };
        }
    }
    let theme = Theme::current();
    dark_title(window, theme == DARK);
    let replaced = with_ui(|ui| {
        if let Some(panel) = ui.panel.as_mut() {
            panel.theme = theme;
        }
        let icons = icons.into_iter().filter_map(|(_, icon)| icon).collect();
        std::mem::replace(&mut ui.panel_icons, icons)
    });
    drop(replaced);
}

fn show(revision: u64, page: PanelPage, activate: bool) {
    let Some(window) = with_ui(|ui| ui.panel_window) else {
        return;
    };
    let wide_title = wide(&page.title);
    // SAFETY: a plain query on the panel window this thread owns.
    let on_screen = unsafe { IsWindowVisible(window) != 0 && IsIconic(window) == 0 };
    let first = with_ui(|ui| {
        let before = ui.panel.take();
        let same_page = before.as_ref().is_some_and(|panel| panel.key == page.key);
        let (scroll, keep, fonts, screen_rect) = match before {
            Some(panel) if same_page => (panel.scroll, panel.keep, panel.fonts, panel.screen_rect),
            Some(panel) => (0, None, panel.fonts, panel.screen_rect),
            None => (0, None, None, RECT::default()),
        };
        ui.panel = Some(Panel {
            revision,
            key: page.key,
            lines: page.lines.into_iter().map(Drawn::new).collect(),
            laid: Vec::new(),
            cards: Vec::new(),
            content_height: 0,
            view: 0,
            scroll,
            pressed: None,
            hover: None,
            keep,
            visible_since: None,
            arming: arming(same_page && on_screen),
            new_page: !(same_page && on_screen),
            fonts,
            theme: Theme::current(),
            screen_rect,
        });
    });
    if first.is_none() {
        return;
    }
    if !on_screen {
        dress(window);
    }
    // SAFETY: the panel window owned by this thread; these calls send messages, so no UI state
    // is borrowed across them.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW(window, wide_title.as_ptr());
        if IsWindowVisible(window) == 0 {
            let dpi = dpi_of(window);
            let mut work = RECT::default();
            SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0);
            let width = scale(PANEL_WIDTH, dpi).min(work.right - work.left);
            let height = scale(PANEL_HEIGHT, dpi).min(work.bottom - work.top);
            let x = work.left + (work.right - work.left - width) / 2;
            let y = work.top + (work.bottom - work.top - height) / 2;
            SetWindowPos(
                window,
                std::ptr::null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            ShowWindow(window, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
        } else if IsIconic(window) != 0 {
            // A minimized window still counts as visible, and the foreground does not restore it.
            ShowWindow(
                window,
                if activate {
                    SW_RESTORE
                } else {
                    SW_SHOWNOACTIVATE
                },
            );
        }
        if activate {
            // The owner chose to open the panel from the tray; Semwright's host window had
            // the foreground for the menu, so this is allowed.
            SetForegroundWindow(window);
        }
    }
    layout(window);
    point_at(window, true);
}

/// Hide the panel. `by_person` reports it, so the daemon can drop its unsaved draft.
fn close(by_person: bool) {
    let Some(window) = with_ui(|ui| {
        ui.panel = None;
        ui.panel_window
    }) else {
        return;
    };
    // SAFETY: the panel window owned by this thread.
    unsafe { ShowWindow(window, SW_HIDE) };
    if by_person {
        emit(DesktopEvent::PanelClosed);
    }
}

/// Where a line's buttons go when they are at its right: their rectangles from `right`, all
/// `BUTTON_HEIGHT` tall from zero, and the width they take.
fn place_buttons(dc: HDC, fonts: &PanelFonts, drawn: &Drawn, right: i32) -> (Vec<RECT>, i32) {
    let px = |value| scale(value, fonts.dpi);
    let count = drawn.labels.len() as i32;
    if count == 0 {
        return (Vec::new(), 0);
    }
    let edge = px(CHOICE_EDGE);
    let (widths, gap, end) = match drawn.line.press {
        PanelPress::Choices => (vec![px(CHOICE_WIDTH); count as usize], 0, edge),
        PanelPress::Switch => (vec![px(SWITCH_LABEL + SWITCH_WIDTH)], 0, 0),
        PanelPress::Buttons | PanelPress::Primary => {
            let width = |label| {
                let text = text_rect(dc, fonts.text, label, 0, DT_SINGLELINE | DT_NOPREFIX);
                (text.right + 2 * px(BUTTON_PADDING)).max(px(BUTTON_MIN))
            };
            (drawn.labels.iter().map(|l| width(l)).collect(), px(GAP), 0)
        }
    };
    let total = widths.iter().sum::<i32>() + gap * (count - 1) + 2 * end;
    let mut left = right - total + end;
    let rects = widths
        .iter()
        .map(|width| {
            let rect = RECT {
                left,
                top: end,
                right: left + width,
                bottom: px(BUTTON_HEIGHT) - end,
            };
            left += width + gap;
            rect
        })
        .collect();
    (rects, total)
}

fn moved_down(rect: &RECT, by: i32) -> RECT {
    RECT {
        top: rect.top + by,
        bottom: rect.bottom + by,
        ..*rect
    }
}

const WRAPPED: u32 = DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX;

/// Place `lines` from the top of the page, between `left` and `right`. Returns their places, the
/// cards behind rows, and the height they take.
fn place_page(
    dc: HDC,
    fonts: &PanelFonts,
    lines: &[Drawn],
    (left, right): (i32, i32),
) -> (Vec<Laid>, Vec<RECT>, i32) {
    let px = |value| scale(value, fonts.dpi);
    let block = |font, text: &[u16], left: i32, right: i32, top: i32| {
        // An empty string still measures one line.
        if text.len() <= 1 {
            return RECT {
                left,
                top,
                right: left,
                bottom: top,
            };
        }
        let height = text_rect(dc, font, text, (right - left).max(1), WRAPPED).bottom;
        RECT {
            left,
            top,
            right,
            bottom: top + height,
        }
    };
    let mut laid: Vec<Laid> = Vec::with_capacity(lines.len());
    let mut cards: Vec<RECT> = Vec::new();
    let mut y = px(TOP);
    let (mut after_row, mut after_note) = (false, false);
    for drawn in lines {
        let style = drawn.line.style;
        if drawn.in_bar() {
            laid.push(Laid::default());
            continue;
        }
        let is_row = style == PanelStyle::Row;
        if after_row && !is_row {
            y += px(HEADING_BELOW);
        }
        // A note is as far from the rows below it as a heading.
        if is_row && after_note {
            y += px(HEADING_BELOW - LINE_GAP);
        }
        let place = match style {
            PanelStyle::Row => {
                let (inner_left, inner_right) = (left + px(ROW_PADDING), right - px(ROW_INSET));
                let (buttons, taken) = place_buttons(dc, fonts, drawn, inner_right);
                let text_right = inner_right - taken - px(ROW_PADDING);
                let inset = px(ROW_INSET);
                let text = block(fonts.text, &drawn.text, inner_left, text_right, y + inset);
                let detail = block(
                    fonts.small,
                    &drawn.detail,
                    inner_left,
                    text_right,
                    text.bottom,
                );
                let height = (detail.bottom + inset - y).max(px(ROW_HEIGHT));
                let row = RECT {
                    left,
                    top: y,
                    right,
                    bottom: y + height,
                };
                // Short rows center their text.
                let lower = (height - (detail.bottom - text.top)) / 2 - inset;
                let first = y + (height - px(BUTTON_HEIGHT)) / 2;
                match cards.last_mut() {
                    Some(card) if after_row => card.bottom = row.bottom,
                    _ => cards.push(row),
                }
                y = row.bottom;
                Laid {
                    text: moved_down(&text, lower),
                    detail: moved_down(&detail, lower),
                    row,
                    buttons: buttons.iter().map(|rect| moved_down(rect, first)).collect(),
                }
            }
            PanelStyle::Title => {
                let (buttons, taken) = place_buttons(dc, fonts, drawn, right);
                let text = block(fonts.title, &drawn.text, left, right - taken, y);
                y = text.bottom.max(text.top + px(BUTTON_HEIGHT));
                Laid {
                    text,
                    buttons: buttons
                        .iter()
                        .map(|rect| moved_down(rect, text.top))
                        .collect(),
                    ..Laid::default()
                }
            }
            _ => {
                let font = match style {
                    PanelStyle::Heading => fonts.heading,
                    PanelStyle::Note => fonts.small,
                    _ => fonts.text,
                };
                if style == PanelStyle::Heading {
                    y += px(HEADING_ABOVE);
                }
                let text = block(font, &drawn.text, left, right, y);
                if text.bottom > text.top {
                    y = text.bottom + px(LINE_GAP);
                }
                if style == PanelStyle::Heading {
                    y += px(HEADING_BELOW - LINE_GAP);
                }
                let (mut buttons, taken) = place_buttons(dc, fonts, drawn, right);
                if !buttons.is_empty() {
                    y += px(LINE_GAP);
                    for rect in &mut buttons {
                        *rect = moved_down(rect, y);
                        rect.left -= right - taken - left;
                        rect.right -= right - taken - left;
                    }
                    y += px(BUTTON_HEIGHT + LINE_GAP);
                }
                Laid {
                    text,
                    buttons,
                    ..Laid::default()
                }
            }
        };
        laid.push(place);
        after_row = is_row;
        after_note = style == PanelStyle::Note;
    }
    (laid, cards, y + px(SIDE))
}

/// Place the bar's lines, from the top of the bar. Returns its height, zero without lines.
fn place_bar(
    dc: HDC,
    fonts: &PanelFonts,
    lines: &[Drawn],
    laid: &mut [Laid],
    (left, right): (i32, i32),
) -> i32 {
    let px = |value| scale(value, fonts.dpi);
    let padding = px(BAR_PADDING);
    let (mut y, mut taken, mut found) = (padding, 0, false);
    for (drawn, place) in lines.iter().zip(laid.iter_mut()) {
        if !drawn.in_bar() {
            continue;
        }
        found = true;
        if !drawn.labels.is_empty() {
            (place.buttons, taken) = place_buttons(dc, fonts, drawn, right);
            taken += px(ROW_PADDING);
        }
        let width = (right - taken - left).max(1);
        let height = match drawn.line.style {
            PanelStyle::Bar => text_rect(dc, fonts.text, &drawn.text, width, WRAPPED).bottom,
            _ => {
                text_rect(
                    dc,
                    fonts.small,
                    &drawn.text,
                    width,
                    DT_SINGLELINE | DT_NOPREFIX,
                )
                .bottom
            }
        };
        place.text = RECT {
            left,
            top: y,
            right: left + width,
            bottom: y + height,
        };
        y += height;
    }
    if !found {
        return 0;
    }
    let height = (y + padding).max(px(BUTTON_HEIGHT) + 2 * padding);
    let lower = (height - y - padding) / 2;
    for (drawn, place) in lines.iter().zip(laid) {
        if drawn.in_bar() {
            place.text = moved_down(&place.text, lower);
            for rect in &mut place.buttons {
                *rect = moved_down(rect, (height - px(BUTTON_HEIGHT)) / 2);
            }
        }
    }
    height
}

fn layout(window: HWND) {
    let dpi = dpi_of(window);
    let mut client = RECT::default();
    // SAFETY: `client` is a RECT the call fills.
    unsafe { GetClientRect(window, &mut client) };
    with_ui(|ui| {
        let panel = ui.panel.as_mut()?;
        if panel.fonts.as_ref().is_none_or(|fonts| fonts.dpi != dpi) {
            panel.fonts = Some(PanelFonts::new(dpi));
        }
        let fonts = panel.fonts.as_ref()?;
        let across = (scale(SIDE, dpi), client.right - scale(SIDE, dpi));
        // SAFETY: a DC released below; GetDC does not send messages.
        let dc = unsafe { GetDC(window) };
        let (mut laid, cards, height) = place_page(dc, fonts, &panel.lines, across);
        let bar = place_bar(dc, fonts, &panel.lines, &mut laid, across);
        // SAFETY: the DC obtained above.
        unsafe { ReleaseDC(window, dc) };
        panel.view = (client.bottom - bar).max(0);
        // A row pressed near the bottom stays in sight when the bar appears.
        if let Some(row) = panel.keep.take().and_then(|line| laid.get(line)) {
            panel.scroll = panel.scroll.max(row.row.bottom - panel.view);
        }
        panel.laid = laid;
        panel.cards = cards;
        panel.content_height = height;
        panel.scroll = panel.scroll.clamp(0, (height - panel.view).max(0));
        Some(())
    });
    // SAFETY: the panel window owned by this thread.
    unsafe { InvalidateRect(window, std::ptr::null(), 0) };
}

/// Text in `rect`, in one font and color.
fn write_text(dc: HDC, font: HFONT, color: COLORREF, text: &[u16], rect: &RECT, flags: u32) {
    let mut rect = *rect;
    // SAFETY: a valid DC and font, and NUL-terminated text. Unclipped: the last letter of a line
    // can reach past its measured width.
    unsafe {
        let previous = SelectObject(dc, font as HGDIOBJ);
        SetTextColor(dc, color);
        DrawTextW(
            dc,
            text.as_ptr(),
            -1,
            &mut rect,
            flags | DT_NOPREFIX | DT_NOCLIP,
        );
        SelectObject(dc, previous);
    }
}

const CENTERED: u32 = DT_SINGLELINE | DT_VCENTER | DT_CENTER;

/// How a panel's controls are drawn right now.
struct Look<'a> {
    fonts: &'a PanelFonts,
    theme: &'a Theme,
    /// Whether the buttons look like they work.
    ready: bool,
    hover: Option<(usize, usize)>,
    pressed: Option<(usize, usize)>,
}

impl Look<'_> {
    fn px(&self, value: i32) -> i32 {
        scale(value, self.fonts.dpi)
    }

    /// Draw line `index`'s buttons, moved down by `by`, over the color `behind`.
    fn buttons(
        &self,
        dc: HDC,
        index: usize,
        drawn: &Drawn,
        laid: &Laid,
        by: i32,
        behind: COLORREF,
    ) {
        let rects: Vec<RECT> = laid
            .buttons
            .iter()
            .map(|rect| moved_down(rect, by))
            .collect();
        let (Some(first), Some(last)) = (rects.first(), rects.last()) else {
            return;
        };
        if drawn.line.press == PanelPress::Choices {
            let edge = self.px(CHOICE_EDGE);
            let track = RECT {
                left: first.left - edge,
                top: first.top - edge,
                right: last.right + edge,
                bottom: last.bottom + edge,
            };
            let theme = self.theme;
            rounded(
                dc,
                &track,
                self.px(BUTTON_CORNER + 1),
                theme.footer,
                theme.line,
                behind,
            );
        }
        for (number, (rect, label)) in rects.iter().zip(&drawn.labels).enumerate() {
            let this = Some((index, number));
            let hot = self.ready && self.hover == this;
            let down = hot && self.pressed == this;
            let selected = drawn.line.buttons[number].selected;
            match drawn.line.press {
                PanelPress::Choices => self.choice(dc, rect, label, selected, hot, down),
                PanelPress::Switch => self.switch(dc, rect, label, selected, down, behind),
                PanelPress::Buttons | PanelPress::Primary => {
                    let primary = drawn.line.press == PanelPress::Primary && number == 0;
                    self.button(dc, rect, label, primary, hot, down, behind);
                }
            }
        }
    }

    fn choice(&self, dc: HDC, rect: &RECT, label: &[u16], selected: bool, hot: bool, down: bool) {
        let theme = self.theme;
        let (fill, text) = match (down, selected, hot) {
            (true, ..) => (theme.pressed, theme.pressed_text),
            (_, true, _) => (theme.chosen, theme.chosen_text),
            (_, _, true) => (theme.button_hover, theme.text),
            _ => (theme.footer, theme.muted),
        };
        if fill != theme.footer {
            let edge = if selected && !down { theme.edge } else { fill };
            rounded(dc, rect, self.px(BUTTON_CORNER), fill, edge, theme.footer);
        }
        let font = if selected {
            self.fonts.heading
        } else {
            self.fonts.text
        };
        let text = if self.ready || selected {
            text
        } else {
            theme.disabled
        };
        write_text(dc, font, text, label, rect, CENTERED);
        if selected && !down {
            let middle = (rect.left + rect.right) / 2;
            let line = RECT {
                left: middle - self.px(8),
                top: rect.bottom - self.px(4),
                right: middle + self.px(8),
                bottom: rect.bottom - self.px(1),
            };
            rounded(dc, &line, self.px(1), theme.mark, theme.mark, fill);
        }
    }

    fn switch(&self, dc: HDC, rect: &RECT, label: &[u16], on: bool, down: bool, behind: COLORREF) {
        let theme = self.theme;
        let top = (rect.top + rect.bottom - self.px(SWITCH_HEIGHT)) / 2;
        let track = RECT {
            left: rect.right - self.px(SWITCH_WIDTH),
            top,
            right: rect.right,
            bottom: top + self.px(SWITCH_HEIGHT),
        };
        let words = RECT {
            right: track.left,
            ..*rect
        };
        let text = if self.ready {
            theme.text
        } else {
            theme.disabled
        };
        write_text(
            dc,
            self.fonts.text,
            text,
            label,
            &words,
            DT_SINGLELINE | DT_VCENTER,
        );
        let (fill, edge, knob) = match (down, on) {
            (true, _) => (theme.pressed, theme.pressed, theme.pressed_text),
            (_, true) => (theme.mark, theme.mark, theme.on_mark),
            _ => (theme.footer, theme.muted, theme.muted),
        };
        rounded(dc, &track, self.px(SWITCH_HEIGHT / 2), fill, edge, behind);
        let inset = self.px(4);
        let size = self.px(SWITCH_HEIGHT) - 2 * inset;
        let left = if on {
            track.right - inset - size
        } else {
            track.left + inset
        };
        let circle = RECT {
            left,
            top: track.top + inset,
            right: left + size,
            bottom: track.top + inset + size,
        };
        rounded(dc, &circle, size / 2, knob, knob, fill);
    }

    #[allow(clippy::too_many_arguments)]
    fn button(
        &self,
        dc: HDC,
        rect: &RECT,
        label: &[u16],
        primary: bool,
        hot: bool,
        down: bool,
        behind: COLORREF,
    ) {
        let theme = self.theme;
        let (fill, edge, text) = match (self.ready, down, primary) {
            (false, ..) => (theme.button, theme.edge, theme.disabled),
            (_, true, _) => (theme.pressed, theme.pressed, theme.pressed_text),
            (_, _, true) => {
                let fill = if hot {
                    theme.accent_hover
                } else {
                    theme.accent
                };
                (fill, fill, theme.accent_text)
            }
            _ if hot => (theme.button_hover, theme.edge, theme.text),
            _ => (theme.button, theme.edge, theme.text),
        };
        rounded(dc, rect, self.px(BUTTON_CORNER), fill, edge, behind);
        write_text(dc, self.fonts.text, text, label, rect, CENTERED);
    }
}

/// Draw everything on `dc`, `client` pixels large.
fn draw_panel(dc: HDC, client: &RECT, panel: &Panel, ready: bool) {
    let Some(fonts) = panel.fonts.as_ref() else {
        return;
    };
    let theme = &panel.theme;
    let look = Look {
        fonts,
        theme,
        ready,
        hover: panel.hover,
        pressed: panel.pressed,
    };
    fill_rect(dc, *client, theme.footer);
    let up = -panel.scroll;
    let seen = |rect: &RECT| rect.bottom + up >= 0 && rect.top + up <= panel.view;
    for card in panel.cards.iter().filter(|card| seen(card)) {
        let card = moved_down(card, up);
        rounded_box(
            dc,
            &card,
            look.px(CORNER),
            theme.background,
            theme.line,
            theme.footer,
        );
    }
    let lines = || panel.lines.iter().zip(&panel.laid).enumerate();
    for (index, (drawn, laid)) in lines().filter(|(_, (drawn, _))| !drawn.in_bar()) {
        let style = drawn.line.style;
        let text = moved_down(&laid.text, up);
        let is_row = style == PanelStyle::Row;
        if is_row && !seen(&laid.row) {
            continue;
        }
        let first = panel.cards.iter().any(|card| card.top == laid.row.top);
        if is_row && !first {
            let line = RECT {
                bottom: laid.row.top + 1,
                ..laid.row
            };
            fill_rect(dc, moved_down(&line, up), theme.line);
        }
        let (font, color) = match style {
            PanelStyle::Title => (fonts.title, theme.text),
            PanelStyle::Heading => (fonts.heading, theme.text),
            PanelStyle::Note => (fonts.small, theme.muted),
            _ => (fonts.text, theme.text),
        };
        write_text(dc, font, color, &drawn.text, &text, WRAPPED);
        write_text(
            dc,
            fonts.small,
            theme.muted,
            &drawn.detail,
            &moved_down(&laid.detail, up),
            WRAPPED,
        );
        let behind = if is_row {
            theme.background
        } else {
            theme.footer
        };
        look.buttons(dc, index, drawn, laid, up, behind);
    }
    if panel.content_height > panel.view && panel.view > 0 {
        let height = (panel.view * panel.view / panel.content_height).max(look.px(32));
        let travel = panel.content_height - panel.view;
        let top = (panel.view - height) * panel.scroll / travel;
        let thumb = RECT {
            left: client.right - look.px(7),
            top,
            right: client.right - look.px(4),
            bottom: top + height,
        };
        rounded(
            dc,
            &thumb,
            look.px(1),
            theme.disabled,
            theme.disabled,
            theme.footer,
        );
    }
    if panel.view >= client.bottom {
        return;
    }
    let bar = RECT {
        top: panel.view,
        ..*client
    };
    fill_rect(dc, bar, theme.bar);
    fill_rect(
        dc,
        RECT {
            bottom: bar.top + 1,
            ..bar
        },
        theme.line,
    );
    for (index, (drawn, laid)) in lines().filter(|(_, (drawn, _))| drawn.in_bar()) {
        let text = moved_down(&laid.text, panel.view);
        if drawn.line.style == PanelStyle::Bar {
            write_text(dc, fonts.text, theme.text, &drawn.text, &text, WRAPPED);
        } else {
            let flags = DT_SINGLELINE | DT_END_ELLIPSIS;
            write_text(dc, fonts.small, theme.muted, &drawn.text, &text, flags);
        }
        look.buttons(dc, index, drawn, laid, panel.view, theme.bar);
    }
}

fn paint_panel(window: HWND) {
    // SAFETY: PAINTSTRUCT is plain data; all-zero is a valid value.
    let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    // SAFETY: WM_PAINT for this window; EndPaint below.
    let dc = unsafe { BeginPaint(window, &mut paint) };
    with_ui(|ui| {
        let Some(panel) = ui.panel.as_mut() else {
            return;
        };
        let now = Instant::now();
        let since = *panel.visible_since.get_or_insert(now);
        let armed = panel.armed(now);
        if !armed {
            // Paint again once the buttons work. The margin covers the timer's resolution.
            let left = panel
                .arming
                .saturating_sub(now.saturating_duration_since(since));
            // SAFETY: a timer on this window, handled in its procedure.
            unsafe { SetTimer(window, ARMING_TIMER, left.as_millis() as u32 + 20, None) };
        }
        let mut client = RECT::default();
        // SAFETY: drawing off the screen and copied at once, so nothing flickers. Every object
        // is created, deselected and deleted here.
        unsafe {
            GetClientRect(window, &mut client);
            let memory = CreateCompatibleDC(dc);
            let bitmap = CreateCompatibleBitmap(dc, client.right.max(1), client.bottom.max(1));
            if !memory.is_null() && !bitmap.is_null() {
                let previous = SelectObject(memory, bitmap as HGDIOBJ);
                SetBkMode(memory, TRANSPARENT as i32);
                draw_panel(memory, &client, panel, armed || !panel.new_page);
                BitBlt(dc, 0, 0, client.right, client.bottom, memory, 0, 0, SRCCOPY);
                SelectObject(memory, previous);
            }
            DeleteObject(bitmap as HGDIOBJ);
            DeleteDC(memory);
        }
    });
    // SAFETY: pairs with BeginPaint above.
    unsafe { EndPaint(window, &paint) };
}

/// The button under a point of the client area. The bar covers what is scrolled behind it.
fn button_at_point(panel: &Panel, point: POINT) -> Option<(usize, usize)> {
    let in_bar = point.y >= panel.view;
    let by = if in_bar { -panel.view } else { panel.scroll };
    let point = POINT {
        x: point.x,
        y: point.y + by,
    };
    panel
        .lines
        .iter()
        .zip(&panel.laid)
        .enumerate()
        .filter(|(_, (drawn, _))| drawn.in_bar() == in_bar)
        .find_map(|(line, (_, laid))| {
            laid.buttons
                .iter()
                .position(|rect| contains(rect, point))
                .map(|button| (line, button))
        })
}

/// Mark the button under the mouse, or none once it left.
fn point_at(window: HWND, inside: bool) {
    let mut cursor = POINT::default();
    // SAFETY: `cursor` is a POINT the calls fill and convert.
    let known = inside
        && unsafe { GetCursorPos(&mut cursor) != 0 && ScreenToClient(window, &mut cursor) != 0 };
    let changed = with_ui(|ui| {
        let panel = ui.panel.as_mut()?;
        let button = known.then(|| button_at_point(panel, cursor)).flatten();
        (panel.hover != button).then(|| panel.hover = button)
    })
    .flatten()
    .is_some();
    if changed {
        leave_reported(window);
        // SAFETY: this window.
        unsafe { InvalidateRect(window, std::ptr::null(), 0) };
    }
}

/// Where a click is inside the panel. Called from its procedure, like `track_rect`.
fn client_point(window: HWND, click: HookClick) -> Option<POINT> {
    let mut point = click.point;
    // SAFETY: `point` is a POINT the call converts in place.
    let converted = unsafe { ScreenToClient(window, &mut point) } != 0;
    converted.then_some(point)
}

fn track_rect(window: HWND) {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a RECT the call fills; called from this window's own procedure, where
    // coordinates are per-monitor-aware like the hook's.
    let ok = unsafe { GetWindowRect(window, &mut rect) } != 0;
    if ok {
        with_ui(|ui| {
            if let Some(panel) = ui.panel.as_mut() {
                panel.screen_rect = rect;
            }
        });
    }
}

pub(super) unsafe extern "system" fn panel_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_PAINT => {
            paint_panel(window);
            return 0;
        }
        // As on the card, the button is the one under the click the hook saw.
        WM_LBUTTONDOWN => {
            let down = person_click(window, Over::Panel, |ui| ui.last_down.take())
                .and_then(|click| Some((click.at, client_point(window, click)?)));
            with_ui(|ui| {
                if let Some(panel) = ui.panel.as_mut() {
                    panel.pressed = None;
                    if let Some((at, point)) = down {
                        panel.press(at, point);
                    }
                }
            });
            // SAFETY: this window.
            unsafe { InvalidateRect(window, std::ptr::null(), 0) };
            return 0;
        }
        WM_LBUTTONUP => {
            let point = person_click(window, Over::Panel, |ui| ui.last_up.take())
                .and_then(|click| client_point(window, click));
            let pressed = with_ui(|ui| {
                let panel = ui.panel.as_mut()?;
                let pressed = panel.pressed.take()?;
                (button_at_point(panel, point?) == Some(pressed)).then(|| {
                    panel.keep = Some(pressed.0);
                    (panel.revision, pressed)
                })
            })
            .flatten();
            // SAFETY: this window.
            unsafe { InvalidateRect(window, std::ptr::null(), 0) };
            if let Some((revision, (line, button))) = pressed {
                emit(DesktopEvent::PanelPressed {
                    revision,
                    line,
                    button,
                });
            }
            return 0;
        }
        WM_MOUSEMOVE => {
            if wparam & MK_LBUTTON as usize == 0 {
                with_ui(|ui| ui.panel.as_mut().map(|panel| panel.pressed = None));
            }
            point_at(window, true);
            return 0;
        }
        WM_MOUSELEAVE => {
            point_at(window, false);
            return 0;
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xffff) as i16 as i32;
            let changed = with_ui(|ui| {
                let panel = ui.panel.as_mut()?;
                let dpi = panel.fonts.as_ref().map_or(96, |fonts| fonts.dpi);
                let limit = (panel.content_height - panel.view).max(0);
                let next = (panel.scroll - delta.signum() * scale(WHEEL_STEP, dpi)).clamp(0, limit);
                (next != panel.scroll).then(|| panel.scroll = next)
            })
            .flatten();
            if changed.is_some() {
                // SAFETY: this window.
                unsafe { InvalidateRect(window, std::ptr::null(), 0) };
                point_at(window, true);
            }
            return 0;
        }
        WM_TIMER if wparam == ARMING_TIMER => {
            // SAFETY: the timer and the window belong to this thread.
            unsafe {
                KillTimer(window, ARMING_TIMER);
                InvalidateRect(window, std::ptr::null(), 0);
            }
            return 0;
        }
        WM_GETMINMAXINFO => {
            let dpi = dpi_of(window);
            // SAFETY: for WM_GETMINMAXINFO, lparam points to a MINMAXINFO to change.
            if let Some(limits) = unsafe { (lparam as *mut MINMAXINFO).as_mut() } {
                limits.ptMinTrackSize = POINT {
                    x: scale(MIN_WIDTH, dpi),
                    y: scale(MIN_HEIGHT, dpi),
                };
            }
            return 0;
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            dress(window);
            layout(window);
            // Default handling follows.
        }
        WM_SIZE => {
            layout(window);
            return 0;
        }
        WM_WINDOWPOSCHANGED => {
            track_rect(window);
            // Default handling sends WM_SIZE and WM_MOVE.
        }
        WM_DPICHANGED => {
            if lparam != 0 {
                // SAFETY: for WM_DPICHANGED, lparam points to the suggested window RECT.
                let suggested = unsafe { *(lparam as *const RECT) };
                // SAFETY: the panel window owned by this thread.
                unsafe {
                    SetWindowPos(
                        window,
                        std::ptr::null_mut(),
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
            }
            dress(window);
            layout(window);
            return 0;
        }
        WM_CLOSE => {
            close(true);
            return 0;
        }
        _ => {}
    }
    // SAFETY: default handling for this window's messages.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(style: PanelStyle) -> Drawn {
        Drawn::new(PanelLine {
            style,
            text: "t".into(),
            detail: String::new(),
            press: PanelPress::Buttons,
            buttons: Vec::new(),
        })
    }

    fn panel_with(buttons: Vec<RECT>, scroll: i32) -> Panel {
        Panel {
            revision: 1,
            key: "t".into(),
            lines: vec![line(PanelStyle::Row), line(PanelStyle::Bar)],
            laid: vec![
                Laid {
                    buttons,
                    ..Laid::default()
                },
                Laid {
                    buttons: vec![RECT {
                        left: 10,
                        top: 14,
                        right: 60,
                        bottom: 46,
                    }],
                    ..Laid::default()
                },
            ],
            cards: Vec::new(),
            content_height: 1000,
            view: 400,
            scroll,
            pressed: None,
            hover: None,
            keep: None,
            visible_since: None,
            arming: ARMING_DELAY,
            new_page: true,
            fonts: None,
            theme: look::LIGHT,
            screen_rect: RECT::default(),
        }
    }

    #[test]
    fn a_double_click_does_not_press_what_the_first_click_brought_up() {
        let button = RECT {
            left: 10,
            top: 300,
            right: 60,
            bottom: 330,
        };
        let point = POINT { x: 20, y: 310 };
        let shown = Instant::now();
        let ready = shown + ARMING_DELAY;
        for (since, at, pressed) in [
            // Before the content was painted, right after it, and once it could be read.
            (None, ready, None),
            (Some(shown), shown - Duration::from_millis(50), None),
            (Some(shown), shown + Duration::from_millis(200), None),
            (Some(shown), ready - Duration::from_millis(1), None),
            (Some(shown), ready, Some((0, 0))),
        ] {
            let mut panel = panel_with(vec![button], 0);
            panel.visible_since = since;
            panel.press(at, point);
            assert_eq!(panel.pressed, pressed);
        }
        // SAFETY: a plain query of a system setting.
        let double_click = Duration::from_millis(unsafe { GetDoubleClickTime() }.into());
        assert!(!double_click.is_zero());
        assert!(arming(true) >= double_click && arming(false) >= double_click);
        assert!(arming(false) >= ARMING_DELAY);
    }

    #[test]
    fn presses_map_through_the_scroll_offset() {
        let rect = RECT {
            left: 10,
            top: 300,
            right: 60,
            bottom: 330,
        };
        let panel = panel_with(vec![rect], 0);
        assert_eq!(
            button_at_point(&panel, POINT { x: 20, y: 310 }),
            Some((0, 0))
        );
        let scrolled = panel_with(vec![rect], 200);
        assert_eq!(
            button_at_point(&scrolled, POINT { x: 20, y: 110 }),
            Some((0, 0))
        );
        assert_eq!(button_at_point(&scrolled, POINT { x: 20, y: 310 }), None);
    }

    #[test]
    fn the_bar_covers_the_rows_behind_it() {
        // A row's button that scrolled behind the bar, exactly under one of the bar's.
        let hidden = RECT {
            left: 10,
            top: 510,
            right: 60,
            bottom: 540,
        };
        let panel = panel_with(vec![hidden], 100);
        assert_eq!(
            button_at_point(&panel, POINT { x: 20, y: 420 }),
            Some((1, 0))
        );
        // Beside the bar's button nothing is pressed, also not the row behind.
        assert_eq!(button_at_point(&panel, POINT { x: 70, y: 420 }), None);
        let panel = panel_with(vec![hidden], 200);
        assert_eq!(
            button_at_point(&panel, POINT { x: 20, y: 320 }),
            Some((0, 0))
        );
    }
}
