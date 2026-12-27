//! How the approval card looks: colors for the person's light, dark or high-contrast setting,
//! fonts, rounded shapes, button rows and the program's own icon. Nothing here decides anything.
use super::*;
use std::path::Path;
use windows_sys::Win32::{
    Graphics::{
        Dwm::{
            DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
            DwmSetWindowAttribute,
        },
        Gdi::{
            BS_SOLID, BeginPath, COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT,
            COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateCompatibleBitmap,
            CreateCompatibleDC, DeleteDC, EndPath, ExtCreatePen, GetStockObject, GetSysColor,
            HALFTONE, LOGBRUSH, NULL_PEN, PS_ENDCAP_SQUARE, PS_GEOMETRIC, PS_JOIN_MITER,
            PolyBezierTo, SRCCOPY, SetBrushOrgEx, SetStretchBltMode, StretchBlt, StrokePath,
        },
    },
    Storage::FileSystem::GetDriveTypeW,
    System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        Shell::SHDefExtractIconW,
        WindowsAndMessaging::{DestroyIcon, SPI_GETHIGHCONTRAST},
    },
};

/// Shapes are drawn this many times larger and scaled down, which smooths their corners.
const SMOOTHING: i32 = 4;
const DRIVE_FIXED: u32 = 3;
const MARK_BLUE: COLORREF = rgb(35, 78, 162);
const MARK_CREAM: COLORREF = rgb(250, 247, 239);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Theme {
    pub background: COLORREF,
    pub footer: COLORREF,
    pub line: COLORREF,
    pub text: COLORREF,
    pub muted: COLORREF,
    pub disabled: COLORREF,
    pub button: COLORREF,
    pub button_hover: COLORREF,
    pub edge: COLORREF,
    pub accent: COLORREF,
    pub accent_hover: COLORREF,
    pub accent_text: COLORREF,
    /// Any button while the mouse holds it down.
    pub pressed: COLORREF,
    pub pressed_text: COLORREF,
    /// The top line of a question that needs care.
    pub caution: COLORREF,
    /// The last seconds of any question, on a button.
    pub caution_text: COLORREF,
    /// Behind the count of questions that wait.
    pub badge: COLORREF,
    pub badge_edge: COLORREF,
    pub warning: COLORREF,
    pub warning_text: COLORREF,
    pub details: COLORREF,
    /// Behind the bar at the bottom of the permissions window.
    pub bar: COLORREF,
    /// The current one of a row's choices.
    pub chosen: COLORREF,
    pub chosen_text: COLORREF,
    /// The line under the current choice, and a switch that is on.
    pub mark: COLORREF,
    pub on_mark: COLORREF,
}

/// The colors of Windows' own dialogs, with its default accent.
pub(super) const LIGHT: Theme = Theme {
    background: rgb(255, 255, 255),
    footer: rgb(243, 243, 243),
    line: rgb(229, 229, 229),
    text: rgb(27, 27, 27),
    muted: rgb(93, 93, 93),
    disabled: rgb(160, 160, 160),
    button: rgb(253, 253, 253),
    button_hover: rgb(246, 246, 246),
    edge: rgb(204, 204, 204),
    accent: rgb(0, 103, 192),
    accent_hover: rgb(25, 117, 197),
    accent_text: rgb(255, 255, 255),
    pressed: rgb(0, 62, 115),
    pressed_text: rgb(255, 255, 255),
    caution: rgb(196, 118, 0),
    caution_text: rgb(157, 93, 0),
    badge: rgb(238, 238, 238),
    badge_edge: rgb(238, 238, 238),
    warning: rgb(255, 244, 206),
    warning_text: rgb(122, 75, 0),
    details: rgb(246, 246, 246),
    bar: rgb(249, 249, 249),
    chosen: rgb(255, 255, 255),
    chosen_text: rgb(27, 27, 27),
    mark: rgb(0, 103, 192),
    on_mark: rgb(255, 255, 255),
};

pub(super) const DARK: Theme = Theme {
    background: rgb(43, 43, 43),
    footer: rgb(32, 32, 32),
    line: rgb(58, 58, 58),
    text: rgb(255, 255, 255),
    muted: rgb(200, 200, 200),
    disabled: rgb(130, 130, 130),
    button: rgb(58, 58, 58),
    button_hover: rgb(70, 70, 70),
    edge: rgb(84, 84, 84),
    accent: rgb(96, 205, 255),
    accent_hover: rgb(91, 189, 233),
    accent_text: rgb(4, 38, 58),
    pressed: rgb(0, 120, 180),
    pressed_text: rgb(255, 255, 255),
    caution: rgb(240, 170, 50),
    caution_text: rgb(240, 170, 50),
    badge: rgb(61, 61, 61),
    badge_edge: rgb(61, 61, 61),
    warning: rgb(67, 53, 25),
    warning_text: rgb(255, 213, 138),
    details: rgb(36, 36, 36),
    bar: rgb(26, 26, 26),
    chosen: rgb(69, 69, 69),
    chosen_text: rgb(255, 255, 255),
    mark: rgb(96, 205, 255),
    on_mark: rgb(4, 38, 58),
};

impl Theme {
    /// The colors the person chose in Windows, read each time a card is placed.
    pub fn current() -> Self {
        if high_contrast() {
            // SAFETY: plain queries of system colors.
            let color = |index| unsafe { GetSysColor(index) };
            let (window, text) = (color(COLOR_WINDOW), color(COLOR_WINDOWTEXT));
            let (highlight, highlight_text) = (color(COLOR_HIGHLIGHT), color(COLOR_HIGHLIGHTTEXT));
            return Self {
                background: window,
                footer: window,
                line: text,
                text,
                muted: text,
                disabled: color(COLOR_GRAYTEXT),
                button: color(COLOR_BTNFACE),
                button_hover: color(COLOR_BTNFACE),
                edge: color(COLOR_BTNTEXT),
                // The recommended button is not set apart, so pressing always changes it.
                accent: color(COLOR_BTNFACE),
                accent_hover: color(COLOR_BTNFACE),
                accent_text: color(COLOR_BTNTEXT),
                caution: highlight,
                caution_text: color(COLOR_BTNTEXT),
                badge: window,
                badge_edge: text,
                pressed: highlight,
                pressed_text: highlight_text,
                warning: window,
                warning_text: text,
                details: window,
                bar: window,
                chosen: highlight,
                chosen_text: highlight_text,
                mark: highlight,
                on_mark: highlight_text,
            };
        }
        if light_apps() { LIGHT } else { DARK }
    }
}

fn high_contrast() -> bool {
    let mut state = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        // SAFETY: HIGHCONTRASTW is plain data; all-zero is a valid value.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: a structure whose size is set.
    let known = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            state.cbSize,
            (&mut state as *mut HIGHCONTRASTW).cast(),
            0,
        )
    };
    known != 0 && state.dwFlags & HCF_HIGHCONTRASTON != 0
}

/// Windows' "app mode" setting. Light when it is not set.
fn light_apps() -> bool {
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut value = 1u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: NUL-terminated names and a buffer of the stated size.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    status != 0 || value != 0
}

/// Give an ordinary window's title bar the dark colors, or the light ones back. Windows
/// versions without them keep their own.
pub(super) fn dark_title(window: HWND, dark: bool) {
    let dark = i32::from(dark);
    // SAFETY: this thread's window and a value of the stated size.
    unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    };
}

/// Ask Windows 11 to round the window and give it a shadow. False on older versions, where the
/// card draws its own edge.
pub(super) fn round_window(window: HWND) -> bool {
    let preference = DWMWCP_ROUND;
    // SAFETY: this thread's window and a value of the stated size.
    unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&preference as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        ) >= 0
    }
}

/// Makes `base` in a height, in 96-DPI pixels, and a weight.
fn sizes_of(base: LOGFONTW, dpi: u32) -> impl Fn(i32, i32) -> HFONT {
    move |height, weight| {
        let mut font = base;
        font.lfHeight = -scale(height, dpi);
        font.lfWeight = weight;
        font.lfQuality = 5; // CLEARTYPE_QUALITY
        // SAFETY: a valid LOGFONTW copied from the system metrics.
        unsafe { CreateFontIndirectW(&font) }
    }
}

/// The permissions window's fonts for one scale.
pub(super) struct PanelFonts {
    pub dpi: u32,
    pub title: HFONT,
    pub heading: HFONT,
    pub text: HFONT,
    pub small: HFONT,
}

impl PanelFonts {
    pub fn new(dpi: u32) -> Self {
        let font = sizes_of(message_font(dpi), dpi);
        Self {
            dpi,
            title: font(24, 600),
            heading: font(14, 600),
            text: font(14, 400),
            small: font(12, 400),
        }
    }
}

impl Drop for PanelFonts {
    fn drop(&mut self) {
        for font in [self.title, self.heading, self.text, self.small] {
            // SAFETY: fonts created by this struct and no longer selected into any DC.
            unsafe { DeleteObject(font as HGDIOBJ) };
        }
    }
}

/// The card's fonts for one scale, all in the person's Windows message typeface.
pub(super) struct CardFonts {
    pub dpi: u32,
    pub title: HFONT,
    pub text: HFONT,
    pub small: HFONT,
    pub small_bold: HFONT,
}

impl CardFonts {
    pub fn new(dpi: u32) -> Self {
        let font = sizes_of(message_font(dpi), dpi);
        Self {
            dpi,
            title: font(18, 600),
            text: font(14, 400),
            small: font(12, 400),
            small_bold: font(12, 600),
        }
    }
}

impl Drop for CardFonts {
    fn drop(&mut self) {
        for font in [self.title, self.text, self.small, self.small_bold] {
            // SAFETY: fonts created by this struct and no longer selected into any DC.
            unsafe { DeleteObject(font as HGDIOBJ) };
        }
    }
}

/// Fill a rounded rectangle with a one-pixel edge, over `behind`.
pub(super) fn rounded(
    dc: HDC,
    rect: &RECT,
    radius: i32,
    fill: COLORREF,
    edge: COLORREF,
    behind: COLORREF,
) {
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    smoothed(dc, rect, behind, |memory, scale| {
        round_rect(memory, scale, [0, 0, width, height], radius, fill, edge);
    });
}

/// [`rounded`] for a large box: only the corners are smoothed, so scrolling stays quick.
pub(super) fn rounded_box(
    dc: HDC,
    rect: &RECT,
    radius: i32,
    fill: COLORREF,
    edge: COLORREF,
    behind: COLORREF,
) {
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    let side = radius + 1;
    if width < 2 * side || height < 2 * side {
        return rounded(dc, rect, radius, fill, edge, behind);
    }
    fill_rect(dc, *rect, edge);
    let inside = RECT {
        left: rect.left + 1,
        top: rect.top + 1,
        right: rect.right - 1,
        bottom: rect.bottom - 1,
    };
    fill_rect(dc, inside, fill);
    for (x, y) in [
        (0, 0),
        (width - side, 0),
        (0, height - side),
        (width - side, height - side),
    ] {
        let corner = RECT {
            left: rect.left + x,
            top: rect.top + y,
            right: rect.left + x + side,
            bottom: rect.top + y + side,
        };
        smoothed(dc, &corner, behind, |memory, scale| {
            round_rect(
                memory,
                scale,
                [-x, -y, width - x, height - y],
                radius,
                fill,
                edge,
            );
        });
    }
}

/// A rounded rectangle with left, top, right and bottom `at`, all of it enlarged by `scale`.
fn round_rect(memory: HDC, scale: i32, at: [i32; 4], radius: i32, fill: COLORREF, edge: COLORREF) {
    // SAFETY: a valid DC; the brush and pen are created, deselected and deleted here.
    unsafe {
        let brush = CreateSolidBrush(fill);
        let pen = CreatePen(PS_SOLID, scale, edge);
        let previous_brush = SelectObject(memory, brush as HGDIOBJ);
        let previous_pen = SelectObject(memory, pen as HGDIOBJ);
        let half = scale / 2;
        RoundRect(
            memory,
            at[0] * scale + half,
            at[1] * scale + half,
            at[2] * scale - half + 1,
            at[3] * scale - half + 1,
            2 * radius * scale,
            2 * radius * scale,
        );
        SelectObject(memory, previous_brush);
        SelectObject(memory, previous_pen);
        DeleteObject(brush as HGDIOBJ);
        DeleteObject(pen as HGDIOBJ);
    }
}

/// Draw enlarged on a scratch bitmap filled with `behind`, then scale it down into `rect`.
/// `draw` gets the scratch DC and how much larger it is.
fn smoothed(dc: HDC, rect: &RECT, behind: COLORREF, draw: impl FnOnce(HDC, i32)) {
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    if width <= 0 || height <= 0 {
        return;
    }
    let large = RECT {
        left: 0,
        top: 0,
        right: width * SMOOTHING,
        bottom: height * SMOOTHING,
    };
    // SAFETY: every object is created here, checked, deselected and deleted here.
    unsafe {
        let memory = CreateCompatibleDC(dc);
        let bitmap = CreateCompatibleBitmap(dc, large.right, large.bottom);
        if !memory.is_null() && !bitmap.is_null() {
            let previous_bitmap = SelectObject(memory, bitmap as HGDIOBJ);
            let brush = CreateSolidBrush(behind);
            FillRect(memory, &large, brush);
            DeleteObject(brush as HGDIOBJ);
            draw(memory, SMOOTHING);
            SetStretchBltMode(dc, HALFTONE);
            SetBrushOrgEx(dc, 0, 0, std::ptr::null_mut());
            StretchBlt(
                dc,
                rect.left,
                rect.top,
                width,
                height,
                memory,
                0,
                0,
                large.right,
                large.bottom,
                SRCCOPY,
            );
            SelectObject(memory, previous_bitmap);
        }
        DeleteObject(bitmap as HGDIOBJ);
        DeleteDC(memory);
    }
}

/// Semwright's mark: `docs/assets/semwright-mark.svg`, 40 units a side, drawn as a shape so it
/// is sharp at every scale.
pub(super) fn draw_mark(dc: HDC, left: i32, top: i32, size: i32, behind: COLORREF) {
    const UNITS: i32 = 40;
    let rect = RECT {
        left,
        top,
        right: left + size,
        bottom: top + size,
    };
    smoothed(dc, &rect, behind, |memory, scale| {
        let large = size * scale;
        let at = |units: i32| (units * large + UNITS / 2) / UNITS;
        // SAFETY: a valid DC; the brush and pens are created, deselected and deleted here.
        unsafe {
            let brush = CreateSolidBrush(MARK_BLUE);
            let previous_brush = SelectObject(memory, brush as HGDIOBJ);
            let previous_pen = SelectObject(memory, GetStockObject(NULL_PEN));
            RoundRect(memory, 0, 0, large + 1, large + 1, at(22), at(22));
            let stroke = LOGBRUSH {
                lbStyle: BS_SOLID,
                lbColor: MARK_CREAM,
                lbHatch: 0,
            };
            let pen = ExtCreatePen(
                (PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_SQUARE | PS_JOIN_MITER) as u32,
                at(3) as u32,
                &stroke,
                0,
                std::ptr::null(),
            );
            SelectObject(memory, pen as HGDIOBJ);
            let null = std::ptr::null_mut();
            BeginPath(memory);
            MoveToEx(memory, at(28), at(11), null);
            LineTo(memory, at(14), at(11));
            // Both bends as curves: 0.5523 of the radius approximates a quarter circle.
            let bend = |from: i32, to: i32, x: i32, out: i32| {
                let middle = (from + to) / 2;
                let radius = (to - from).abs() / 2;
                let reach = radius * 5523 / 10000;
                [
                    (x + out * reach, from),
                    (x + out * radius, middle - reach),
                    (x + out * radius, middle),
                    (x + out * radius, middle + reach),
                    (x + out * reach, to),
                    (x, to),
                ]
                .map(|(x, y)| POINT { x, y })
            };
            PolyBezierTo(memory, bend(at(11), at(21), at(14), -1).as_ptr(), 6);
            LineTo(memory, at(26), at(21));
            PolyBezierTo(memory, bend(at(21), at(29), at(26), 1).as_ptr(), 6);
            LineTo(memory, at(11), at(29));
            MoveToEx(memory, at(28), at(7), null);
            LineTo(memory, at(28), at(15));
            MoveToEx(memory, at(11), at(25), null);
            LineTo(memory, at(11), at(33));
            EndPath(memory);
            StrokePath(memory);
            SelectObject(memory, previous_pen);
            SelectObject(memory, previous_brush);
            DeleteObject(pen as HGDIOBJ);
            DeleteObject(brush as HGDIOBJ);
        }
    });
}

/// Where each button goes: its row, left edge and width. One row when every label fits,
/// otherwise rows of two, with a leading button of its own when the count is odd.
pub(super) fn arrange(widths: &[i32], inner: i32, gap: i32) -> Vec<(i32, i32, i32)> {
    let count = widths.len() as i32;
    let row = |number: i32, widths: &[i32]| {
        let count = widths.len() as i32;
        let room = inner - gap * (count - 1).max(0);
        let share = room / count.max(1);
        let even = widths.iter().all(|width| *width <= share);
        let spare = (room - widths.iter().sum::<i32>()).max(0) / count.max(1);
        let mut left = 0;
        widths
            .iter()
            .enumerate()
            .map(|(index, natural)| {
                let width = if index as i32 == count - 1 {
                    inner - left
                } else if even {
                    share
                } else {
                    natural + spare
                };
                let placed = (number, left, width);
                left += width + gap;
                placed
            })
            .collect::<Vec<_>>()
    };
    if widths.iter().sum::<i32>() + gap * (count - 1).max(0) <= inner {
        return row(0, widths);
    }
    let (first, rest) = widths.split_at(widths.len() % 2);
    let mut placed = Vec::new();
    if !first.is_empty() {
        placed.extend(row(0, first));
    }
    for pair in rest.chunks(2) {
        // Two equal halves: a label too long for one is cut with an ellipsis when drawn.
        let half = (inner - gap) / 2;
        let number = placed.last().map_or(0, |(number, _, _)| number + 1);
        placed.extend(row(number, &[pair[0].min(half), pair[1].min(half)]));
    }
    placed
}

/// An icon that is destroyed with its owner.
pub(super) struct Icon(HICON);

// SAFETY: an HICON is a process-wide handle that any thread may use and destroy.
unsafe impl Send for Icon {}

impl Icon {
    /// Take over `icon`, unless it is null.
    pub fn owned(icon: HICON) -> Option<Self> {
        (!icon.is_null()).then_some(Self(icon))
    }

    pub fn handle(&self) -> HICON {
        self.0
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: an icon this struct owns.
        unsafe { DestroyIcon(self.0) };
    }
}

/// The program's icon, read from its file as Explorer does, without running it. Only from a
/// fixed local drive: a network path could stall or reach another computer. Blocks on the
/// disk, so never call it on the desktop thread.
pub(super) fn program_icon(program: &Path, size: i32) -> Option<Icon> {
    let text = program.to_str()?;
    let drive = text.get(..3)?;
    let mut letters = drive.chars();
    if !(letters.next()?.is_ascii_alphabetic() && letters.as_str() == ":\\") {
        return None;
    }
    // SAFETY: a NUL-terminated drive root.
    if unsafe { GetDriveTypeW(wide(drive).as_ptr()) } != DRIVE_FIXED {
        return None;
    }
    let mut icon: HICON = std::ptr::null_mut();
    // SAFETY: a NUL-terminated path and one output handle, owned by the result.
    let status = unsafe {
        SHDefExtractIconW(
            wide(text).as_ptr(),
            0,
            0,
            &mut icon,
            std::ptr::null_mut(),
            size as u32,
        )
    };
    (status == 0 && !icon.is_null()).then_some(Icon(icon))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_share_one_row_when_they_fit() {
        assert_eq!(arrange(&[90, 60], 380, 8), [(0, 0, 186), (0, 194, 186)]);
        // A long label keeps its width and the rest is shared.
        let placed = arrange(&[90, 180, 60], 380, 8);
        assert!(placed.iter().all(|(row, _, _)| *row == 0));
        assert!(placed[1].2 >= 180 && placed[0].2 >= 90);
        assert_eq!(placed[2].1 + placed[2].2, 380);
    }

    #[test]
    fn buttons_that_do_not_fit_wrap_without_overlapping() {
        for widths in [vec![110, 160, 190, 70], vec![200, 200, 70]] {
            let placed = arrange(&widths, 380, 8);
            assert_eq!(placed.len(), widths.len());
            assert!(
                placed
                    .iter()
                    .all(|(_, left, width)| *width > 0 && left + width <= 380)
            );
            for pair in placed.windows(2) {
                assert!(pair[1].0 > pair[0].0 || pair[1].1 >= pair[0].1 + pair[0].2 + 8);
            }
        }
        assert_eq!(arrange(&[200, 200, 70], 380, 8)[0], (0, 0, 380));
        assert!(arrange(&[], 380, 8).is_empty());
    }

    #[test]
    fn icons_come_only_from_local_drives() {
        for path in [
            "\\\\server\\share\\a.exe",
            "relative.exe",
            "",
            "\\\\?\\C:\\a.exe",
        ] {
            assert!(program_icon(Path::new(path), 40).is_none());
        }
    }
}
