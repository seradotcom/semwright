//! The permissions panel: an ordinary window the owner opens from the tray, drawn as lines of
//! text with buttons. It knows nothing about permissions; the daemon sends lines and receives
//! presses. Like the card, it accepts a press only when the low-level hook saw a person's click
//! on it, so a program that posts or injects clicks cannot change what an agent may do.
use super::*;
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOZORDER, WM_CLOSE, WM_SIZE,
    WM_WINDOWPOSCHANGED,
};

const PANEL_WIDTH: i32 = 720;
const PANEL_HEIGHT: i32 = 640;
const LINE_GAP: i32 = 6;
const HEADING_GAP: i32 = 14;
const SELECTED_FILL: COLORREF = rgb(32, 96, 192);
const SELECTED_TEXT: COLORREF = rgb(255, 255, 255);

/// How a panel line is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelStyle {
    Heading,
    Text,
    Note,
}

/// A button on a panel line; `selected` draws it filled, for a row's current setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelButton {
    pub label: String,
    pub selected: bool,
}

/// One line of the panel: wrapped text, then its buttons in a row below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelLine {
    pub style: PanelStyle,
    pub text: String,
    pub buttons: Vec<PanelButton>,
}

struct Laid {
    text: RECT,
    buttons: Vec<RECT>,
}

pub(super) struct Panel {
    revision: u64,
    title: String,
    lines: Vec<(PanelLine, Vec<u16>, Vec<Vec<u16>>)>,
    laid: Vec<Laid>,
    content_height: i32,
    scroll: i32,
    pressed: Option<(usize, usize)>,
    fonts: Option<Fonts>,
    /// The window's rectangle as this thread's window procedure last saw it, in the
    /// per-monitor-aware coordinates the hook reports.
    pub(super) screen_rect: RECT,
}

pub(super) enum PanelCommand {
    Show {
        revision: u64,
        title: String,
        lines: Vec<PanelLine>,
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
            title,
            lines,
            activate,
        } => show(revision, title, lines, activate),
        PanelCommand::Close => close(false),
    }
}

fn show(revision: u64, title: String, lines: Vec<PanelLine>, activate: bool) {
    let Some(window) = with_ui(|ui| ui.panel_window) else {
        return;
    };
    let wide_title = wide(&title);
    let first = with_ui(|ui| {
        let keep = ui.panel.take();
        let same_page = keep.as_ref().is_some_and(|panel| panel.title == title);
        let (scroll, fonts, screen_rect) = match keep {
            Some(panel) => (
                if same_page { panel.scroll } else { 0 },
                panel.fonts,
                panel.screen_rect,
            ),
            None => (0, None, RECT::default()),
        };
        ui.panel = Some(Panel {
            revision,
            title,
            lines: lines
                .into_iter()
                .map(|line| {
                    let text = wide(&line.text);
                    let labels = line.buttons.iter().map(|b| wide(&b.label)).collect();
                    (line, text, labels)
                })
                .collect(),
            laid: Vec::new(),
            content_height: 0,
            scroll,
            pressed: None,
            fonts,
            screen_rect,
        });
    });
    if first.is_none() {
        return;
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
        }
        if activate {
            // The owner chose to open the panel from the tray; Semwright's host window had
            // the foreground for the menu, so this is allowed.
            SetForegroundWindow(window);
        }
    }
    layout(window);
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

fn layout(window: HWND) {
    let dpi = dpi_of(window);
    let mut client = RECT::default();
    // SAFETY: `client` is a RECT the call fills.
    unsafe { GetClientRect(window, &mut client) };
    with_ui(|ui| {
        let panel = ui.panel.as_mut()?;
        if panel.fonts.as_ref().is_none_or(|fonts| fonts.dpi != dpi) {
            panel.fonts = Some(Fonts::new(dpi));
        }
        let fonts = panel.fonts.as_ref()?;
        let padding = scale(PADDING, dpi);
        let gap = scale(GAP, dpi);
        let line_gap = scale(LINE_GAP, dpi);
        let heading_gap = scale(HEADING_GAP, dpi);
        let button_height = scale(BUTTON_HEIGHT, dpi);
        let inner = (client.right - client.left - 2 * padding).max(scale(120, dpi));
        // SAFETY: a DC released below; GetDC does not send messages.
        let dc = unsafe { GetDC(window) };
        let mut y = padding;
        let mut laid = Vec::with_capacity(panel.lines.len());
        for (index, (line, text, labels)) in panel.lines.iter().enumerate() {
            if line.style == PanelStyle::Heading && index > 0 {
                y += heading_gap;
            }
            let font = if line.style == PanelStyle::Heading {
                fonts.bold
            } else {
                fonts.normal
            };
            let mut text_rect = RECT::default();
            if !line.text.is_empty() {
                let measured = text_rect_for(dc, font, text, inner);
                text_rect = RECT {
                    left: padding,
                    top: y,
                    right: padding + inner,
                    bottom: y + measured.bottom,
                };
                y = text_rect.bottom + line_gap;
            }
            let mut buttons = Vec::with_capacity(labels.len());
            let mut x = padding;
            for label in labels {
                let mut size = SIZE::default();
                // SAFETY: NUL-terminated label; the length excludes the terminator.
                unsafe {
                    let previous = SelectObject(dc, fonts.normal as HGDIOBJ);
                    GetTextExtentPoint32W(dc, label.as_ptr(), label.len() as i32 - 1, &mut size);
                    SelectObject(dc, previous);
                }
                let width = (size.cx + 2 * scale(BUTTON_PADDING, dpi)).min(inner);
                if x > padding && x + width > padding + inner {
                    x = padding;
                    y += button_height + gap;
                }
                buttons.push(RECT {
                    left: x,
                    top: y,
                    right: x + width,
                    bottom: y + button_height,
                });
                x += width + gap;
            }
            if !buttons.is_empty() {
                y += button_height + line_gap;
            }
            laid.push(Laid {
                text: text_rect,
                buttons,
            });
        }
        // SAFETY: the DC obtained above.
        unsafe { ReleaseDC(window, dc) };
        panel.laid = laid;
        panel.content_height = y + padding;
        let visible = client.bottom - client.top;
        panel.scroll = panel
            .scroll
            .clamp(0, (panel.content_height - visible).max(0));
        Some(())
    });
    // SAFETY: the panel window owned by this thread.
    unsafe { InvalidateRect(window, std::ptr::null(), 1) };
}

fn text_rect_for(dc: HDC, font: HFONT, text: &[u16], width: i32) -> RECT {
    text_rect(dc, font, text, width, DT_WORDBREAK | DT_NOPREFIX)
}

fn paint_panel(window: HWND) {
    // SAFETY: PAINTSTRUCT is plain data; all-zero is a valid value.
    let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    // SAFETY: WM_PAINT for this window; EndPaint below.
    let dc = unsafe { BeginPaint(window, &mut paint) };
    with_ui(|ui| {
        let Some(panel) = ui.panel.as_ref() else {
            return;
        };
        let Some(fonts) = panel.fonts.as_ref() else {
            return;
        };
        let dpi = fonts.dpi;
        let mut client = RECT::default();
        // SAFETY: drawing on the DC from BeginPaint with objects created and deleted here.
        unsafe {
            GetClientRect(window, &mut client);
            let background = CreateSolidBrush(BACKGROUND);
            FillRect(dc, &client, background);
            DeleteObject(background as HGDIOBJ);
            SetBkMode(dc, TRANSPARENT as i32);
            let previous_font = SelectObject(dc, fonts.normal as HGDIOBJ);
            let plain = CreateSolidBrush(BUTTON_FILL);
            let chosen = CreateSolidBrush(SELECTED_FILL);
            let edge = CreatePen(PS_SOLID, 1, BUTTON_EDGE);
            let previous_brush = SelectObject(dc, plain as HGDIOBJ);
            let previous_pen = SelectObject(dc, edge as HGDIOBJ);
            let corner = scale(6, dpi);
            let shift = |rect: &RECT| RECT {
                left: rect.left,
                top: rect.top - panel.scroll,
                right: rect.right,
                bottom: rect.bottom - panel.scroll,
            };
            for ((line, text, labels), laid) in panel.lines.iter().zip(&panel.laid) {
                if !line.text.is_empty() {
                    let mut rect = shift(&laid.text);
                    if rect.bottom >= 0 && rect.top <= client.bottom {
                        let font = if line.style == PanelStyle::Heading {
                            fonts.bold
                        } else {
                            fonts.normal
                        };
                        SelectObject(dc, font as HGDIOBJ);
                        SetTextColor(
                            dc,
                            if line.style == PanelStyle::Note {
                                MUTED
                            } else {
                                TEXT
                            },
                        );
                        DrawTextW(dc, text.as_ptr(), -1, &mut rect, DT_WORDBREAK | DT_NOPREFIX);
                    }
                }
                SelectObject(dc, fonts.normal as HGDIOBJ);
                for ((rect, label), button) in laid.buttons.iter().zip(labels).zip(&line.buttons) {
                    let rect = shift(rect);
                    if rect.bottom < 0 || rect.top > client.bottom {
                        continue;
                    }
                    SelectObject(dc, if button.selected { chosen } else { plain } as HGDIOBJ);
                    RoundRect(
                        dc,
                        rect.left,
                        rect.top,
                        rect.right,
                        rect.bottom,
                        corner,
                        corner,
                    );
                    SetTextColor(dc, if button.selected { SELECTED_TEXT } else { TEXT });
                    let mut text = rect;
                    DrawTextW(
                        dc,
                        label.as_ptr(),
                        -1,
                        &mut text,
                        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_CENTER | DT_END_ELLIPSIS,
                    );
                }
            }
            SelectObject(dc, previous_brush);
            SelectObject(dc, previous_pen);
            SelectObject(dc, previous_font);
            DeleteObject(plain as HGDIOBJ);
            DeleteObject(chosen as HGDIOBJ);
            DeleteObject(edge as HGDIOBJ);
        }
    });
    // SAFETY: pairs with BeginPaint above.
    unsafe { EndPaint(window, &paint) };
}

fn button_at_point(panel: &Panel, point: POINT) -> Option<(usize, usize)> {
    let point = POINT {
        x: point.x,
        y: point.y + panel.scroll,
    };
    panel.laid.iter().enumerate().find_map(|(line, laid)| {
        laid.buttons
            .iter()
            .position(|rect| contains(rect, point))
            .map(|button| (line, button))
    })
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
            let point = person_click(window, Over::Panel, |ui| ui.last_down.take())
                .and_then(|click| client_point(window, click));
            with_ui(|ui| {
                if let Some(panel) = ui.panel.as_mut() {
                    panel.pressed = point.and_then(|point| button_at_point(panel, point));
                }
            });
            return 0;
        }
        WM_LBUTTONUP => {
            let point = person_click(window, Over::Panel, |ui| ui.last_up.take())
                .and_then(|click| client_point(window, click));
            let pressed = with_ui(|ui| {
                let panel = ui.panel.as_mut()?;
                let pressed = panel.pressed.take()?;
                (button_at_point(panel, point?) == Some(pressed))
                    .then_some((panel.revision, pressed))
            })
            .flatten();
            if let Some((revision, (line, button))) = pressed {
                emit(DesktopEvent::PanelPressed {
                    revision,
                    line,
                    button,
                });
            }
            return 0;
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xffff) as i16 as i32;
            let mut client = RECT::default();
            // SAFETY: `client` is a RECT the call fills.
            unsafe { GetClientRect(window, &mut client) };
            let changed = with_ui(|ui| {
                let panel = ui.panel.as_mut()?;
                let dpi = panel.fonts.as_ref().map_or(96, |fonts| fonts.dpi);
                let limit = (panel.content_height - (client.bottom - client.top)).max(0);
                let next = (panel.scroll - delta.signum() * scale(WHEEL_STEP, dpi)).clamp(0, limit);
                (next != panel.scroll).then(|| panel.scroll = next)
            })
            .flatten();
            if changed.is_some() {
                // SAFETY: this window.
                unsafe { InvalidateRect(window, std::ptr::null(), 1) };
            }
            return 0;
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

    fn panel_with(buttons: Vec<RECT>, scroll: i32) -> Panel {
        Panel {
            revision: 1,
            title: "t".into(),
            lines: Vec::new(),
            laid: vec![Laid {
                text: RECT::default(),
                buttons,
            }],
            content_height: 1000,
            scroll,
            pressed: None,
            fonts: None,
            screen_rect: RECT::default(),
        }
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
}
