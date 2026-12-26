//! The broker's own desktop surface: an approval card that never takes focus, a notification
//! area indicator with pause and stop, a global stop shortcut, and detection of the person's
//! real keyboard and mouse input.
//!
//! Everything runs on one dedicated UI thread. Answers and controls reach the broker only
//! through the `events` callback; nothing is exposed over IPC.
//!
//! Only real hardware input can press a card button. Low-level hooks see the injected flag on
//! every synthetic event (SendInput from any process, Semwright's own included), and a click
//! counts only when the hook saw a real button press and release over the card. The button is the
//! one under the point the hook saw, never one named by a window message, so posted messages
//! and accessibility Invoke calls cannot answer: the card has no child controls, so it exposes
//! no invokable buttons. Buttons stay disabled until the card has been on screen for a moment,
//! so a click meant for something else never answers a card that just appeared. The hooks record that input happened and where,
//! never which key.
use semwright_types::{Error, Result};
use std::{
    cell::RefCell,
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
    Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontIndirectW,
        CreatePen, CreateRectRgn, CreateSolidBrush, DT_CALCRECT, DT_CENTER, DT_EDITCONTROL,
        DT_END_ELLIPSIS, DT_NOCLIP, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteDC,
        DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect, GetDC, GetMonitorInfoW,
        GetTextExtentPoint32W, HDC, HFONT, HGDIOBJ, InvalidateRect, LOGFONTW, LineTo,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MoveToEx, PAINTSTRUCT, PS_SOLID,
        ReleaseDC, RoundRect, SRCCOPY, SelectClipRgn, SelectObject, SetBkMode, SetTextColor,
        TRANSPARENT, UpdateWindow,
    },
    System::{
        LibraryLoader::GetModuleHandleW, SystemServices::MK_LBUTTON, Threading::GetCurrentProcessId,
    },
    UI::{
        Controls::WM_MOUSELEAVE,
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
            SetThreadDpiAwarenessContext, SystemParametersInfoForDpi,
        },
        Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, ReleaseCapture,
            SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, UnregisterHotKey,
        },
        Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
            Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CS_HREDRAW, CS_VREDRAW, CallNextHookEx, CreatePopupMenu, CreateWindowExW,
            DI_NORMAL, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, DrawIconEx,
            GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, GetMessageW,
            GetWindowThreadProcessId, HHOOK, HICON, HWND_TOPMOST, IDC_ARROW, IDI_APPLICATION,
            IDI_INFORMATION, IDI_WARNING, IsWindowVisible, KBDLLHOOKSTRUCT, KillTimer,
            LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED,
            LoadCursorW, LoadIconW, MA_NOACTIVATE, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG,
            MSLLHOOKSTRUCT, NONCLIENTMETRICSW, PostMessageW, PostQuitMessage, RegisterClassExW,
            RegisterWindowMessageW, SPI_GETNONCLIENTMETRICS, SPI_GETWORKAREA, SW_HIDE,
            SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow,
            SetTimer, SetWindowPos, SetWindowsHookExW, ShowWindow, SystemParametersInfoW,
            TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_CAPTURECHANGED,
            WM_CONTEXTMENU, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_HOTKEY, WM_KEYDOWN,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL,
            WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
            WM_TIMER, WM_XBUTTONDOWN, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_OVERLAPPED, WS_OVERLAPPEDWINDOW, WS_POPUP,
        },
    },
};

mod look;
mod panel;
use look::{CardFonts, Icon, Theme, arrange, draw_mark, program_icon, round_window, rounded};
use panel::{Panel, PanelCommand};
pub use panel::{PanelButton, PanelLine, PanelStyle};

/// What the person did on the surface. Delivered on the UI thread: handlers must not block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopEvent {
    /// A card button was pressed with real input.
    Pressed { card: u64, button: usize },
    /// The stop shortcut or the tray's stop item.
    Stop,
    /// The tray's pause or resume item.
    TogglePause,
    /// Real keyboard or mouse button input outside Semwright's own windows. Reported at most
    /// every 250 ms.
    PersonInput,
    /// The tray's permissions item.
    OpenPermissions,
    /// A permissions panel button was pressed with real input, on the content sent with
    /// `revision`.
    PanelPressed {
        revision: u64,
        line: usize,
        button: usize,
    },
    /// The person closed the permissions panel.
    PanelClosed,
}

/// The notification area icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indicator {
    Idle,
    Working,
    Waiting,
    Paused,
}

/// The global stop shortcut, shown in the tray menu and documentation.
pub const STOP_SHORTCUT: &str = "Ctrl+Alt+Shift+S";
const STOP_KEY: u32 = b'S' as u32;

const WM_COMMANDS: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const TRAY_ID: u32 = 1;
const HOTKEY_ID: i32 = 1;
const MENU_PAUSE: usize = 10;
const MENU_STOP: usize = 11;
const MENU_PERMISSIONS: usize = 12;
/// A press and release count as one click only when both were real and recent.
const REAL_CLICK_WINDOW: Duration = Duration::from_millis(500);
/// How long a card must have been on screen before a press on it counts.
const ARMING_DELAY: Duration = Duration::from_millis(700);
const ARMING_TIMER: usize = 1;
/// Repaints the time left, once a second while a card is up.
const COUNTDOWN_TIMER: usize = 2;
/// The time left stands out from here on.
const LAST_CALL: Duration = Duration::from_secs(30);
const ACTIVITY_REPORT_INTERVAL: Duration = Duration::from_millis(250);

// Layout in 96-DPI pixels.
const CARD_WIDTH: i32 = 420;
/// Height of the label that says how many more questions wait.
const BADGE: i32 = 22;
const MARGIN: i32 = 16;
const PADDING: i32 = 16;
/// The card's own spacing.
const CARD_PADDING: i32 = 20;
const MARK: i32 = 16;
/// The line along the top edge of a question that needs care.
const STRIPE: i32 = 3;
const ICON: i32 = 40;
const ICON_GAP: i32 = 14;
const DETAILS_INSET: i32 = 8;
const GAP: i32 = 8;
const BUTTON_HEIGHT: i32 = 32;
const BUTTON_PADDING: i32 = 14;
const WHEEL_STEP: i32 = 48;
/// Created at this size; the panel sizes itself when first shown.
const PANEL_DEFAULT: i32 = 640;

const fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    red as u32 | (green as u32) << 8 | (blue as u32) << 16
}
const BACKGROUND: COLORREF = rgb(250, 250, 250);
const TEXT: COLORREF = rgb(28, 28, 28);
const MUTED: COLORREF = rgb(96, 96, 96);
const BUTTON_FILL: COLORREF = rgb(255, 255, 255);
const BUTTON_EDGE: COLORREF = rgb(160, 160, 160);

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
    /// Its file, to read its icon from. Only a path the broker resolved.
    pub executable: Option<PathBuf>,
    /// The last one declines, and shows the time left when there is a limit.
    pub buttons: Vec<String>,
    /// The button drawn as the usual answer, if any.
    pub primary: Option<usize>,
    /// How long the caller waits before it declines the question. Only shown: the caller ends
    /// the question itself. `None` shows no time.
    pub expires_in: Option<Duration>,
}

enum Command {
    Show {
        id: u64,
        content: Box<CardContent>,
        waiting: usize,
    },
    Icon {
        id: u64,
        icon: Icon,
    },
    Waiting {
        id: u64,
        waiting: usize,
    },
    Hide {
        id: u64,
    },
    Status {
        tooltip: String,
        indicator: Indicator,
        paused: bool,
    },
    Panel(PanelCommand),
    Quit,
}

type Handler = Arc<dyn Fn(DesktopEvent) + Send + Sync>;

/// A running surface. Dropping it removes the tray icon, the hooks and the shortcut.
pub struct Desktop {
    host: isize,
    commands: Arc<Mutex<VecDeque<Command>>>,
    thread: Option<JoinHandle<()>>,
    shortcut: bool,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copy into a fixed NUL-terminated buffer, truncating.
fn fill(buffer: &mut [u16], text: &str) {
    let limit = buffer.len().saturating_sub(1);
    let mut written = 0;
    for (slot, unit) in buffer.iter_mut().zip(text.encode_utf16().take(limit)) {
        *slot = unit;
        written += 1;
    }
    if let Some(end) = buffer.get_mut(written) {
        *end = 0;
    }
}

impl Desktop {
    /// Start the UI thread. Fails when this session has no interactive desktop.
    pub fn start(events: impl Fn(DesktopEvent) + Send + Sync + 'static) -> Result<Self> {
        let commands = Arc::new(Mutex::new(VecDeque::new()));
        let (ready, started) = mpsc::channel();
        let handler: Handler = Arc::new(events);
        let queue = commands.clone();
        let thread = std::thread::Builder::new()
            .name("semwright-desktop".into())
            .spawn(move || run(handler, queue, ready))
            .map_err(|_| Error::unavailable("The desktop approval thread could not start"))?;
        match started.recv() {
            Ok(Ok((host, shortcut))) => Ok(Self {
                host,
                commands,
                thread: Some(thread),
                shortcut,
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(Error::unavailable("The desktop approval thread stopped"))
            }
        }
    }

    /// Whether the global stop shortcut was registered; another program may already own it.
    pub fn shortcut_registered(&self) -> bool {
        self.shortcut
    }

    fn send(&self, command: Command) {
        if let Ok(mut commands) = self.commands.lock() {
            commands.push_back(command);
        }
        // SAFETY: posting to a window owned by the UI thread; a stale handle only fails.
        unsafe { PostMessageW(self.host as HWND, WM_COMMANDS, 0, 0) };
    }

    /// Show a card in the center of the primary work area, or where the person last dragged
    /// one, without activating it, replacing any card shown. `waiting` is how many more questions are queued behind it.
    pub fn show_card(&self, id: u64, content: CardContent, waiting: usize) {
        self.send(Command::Show {
            id,
            content: Box::new(content),
            waiting,
        });
    }

    pub fn set_waiting(&self, id: u64, waiting: usize) {
        self.send(Command::Waiting { id, waiting });
    }

    /// Hide the card if it is still the one shown.
    pub fn hide_card(&self, id: u64) {
        self.send(Command::Hide { id });
    }

    /// Show the permissions panel with `lines`, replacing what it shows. Presses report
    /// `revision`, so a press on content that was since replaced can be ignored. `activate`
    /// brings it to the front; leave it false when the panel opens without the person asking.
    pub fn show_panel(&self, revision: u64, title: &str, lines: Vec<PanelLine>, activate: bool) {
        self.send(Command::Panel(PanelCommand::Show {
            revision,
            title: title.to_owned(),
            lines,
            activate,
        }));
    }

    pub fn close_panel(&self) {
        self.send(Command::Panel(PanelCommand::Close));
    }

    pub fn set_status(&self, tooltip: &str, indicator: Indicator, paused: bool) {
        self.send(Command::Status {
            tooltip: tooltip.to_owned(),
            indicator,
            paused,
        });
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Fonts {
    dpi: u32,
    normal: HFONT,
    bold: HFONT,
}

/// The font Windows uses for messages, at `dpi`.
fn message_font(dpi: u32) -> LOGFONTW {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        // SAFETY: NONCLIENTMETRICSW is plain data; all-zero is a valid value.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: `metrics` is a correctly sized NONCLIENTMETRICSW.
    unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS,
            metrics.cbSize,
            (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
            0,
            dpi,
        )
    };
    metrics.lfMessageFont
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let mut regular = message_font(dpi);
        let mut heavy = regular;
        heavy.lfWeight = 700;
        heavy.lfHeight = regular.lfHeight * 6 / 5;
        regular.lfQuality = 5; // CLEARTYPE_QUALITY
        heavy.lfQuality = 5;
        // SAFETY: valid LOGFONTW values copied from the system metrics.
        unsafe {
            Self {
                dpi,
                normal: CreateFontIndirectW(&regular),
                bold: CreateFontIndirectW(&heavy),
            }
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        // SAFETY: fonts created by this struct and no longer selected into any DC.
        unsafe {
            DeleteObject(self.normal as HGDIOBJ);
            DeleteObject(self.bold as HGDIOBJ);
        }
    }
}

struct Card {
    id: u64,
    content: CardContent,
    waiting: usize,
    shown_at: Instant,
    icon: Option<Icon>,
    /// Client-area rectangles, computed by layout.
    button_rects: Vec<RECT>,
    heading_rect: RECT,
    /// The part of the card that scrolls when it does not fit.
    body_rect: RECT,
    /// What the body holds, positioned from its top before scrolling.
    parts: Vec<(Part, RECT)>,
    /// Where the card was placed on screen, in the coordinates this thread used to place it.
    screen_rect: RECT,
    body_height: i32,
    scroll: i32,
    /// When this card was first painted where it is now. `None` until then, and again each
    /// time the card is placed, so its buttons arm only once the person could see them.
    visible_since: Option<Instant>,
    /// The button under a real press, until release.
    pressed: Option<Press>,
    /// The button under the mouse, only for how it looks.
    hover: Option<Press>,
    /// While the person drags the card: where on it they hold it, from its top-left corner.
    grip: Option<POINT>,
}

/// One block of the card's body.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Lead,
    Warning,
    Notes,
    /// Opens and closes the details. It works like a button, so only a person can press it.
    Toggle,
    Details,
}

/// What a finished click did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Press {
    Button(usize),
    Toggle,
}

impl Card {
    fn new(id: u64, content: CardContent, waiting: usize) -> Self {
        Self {
            id,
            content,
            waiting,
            shown_at: Instant::now(),
            icon: None,
            button_rects: Vec::new(),
            heading_rect: RECT::default(),
            body_rect: RECT::default(),
            parts: Vec::new(),
            screen_rect: RECT::default(),
            body_height: 0,
            scroll: 0,
            visible_since: None,
            pressed: None,
            hover: None,
            grip: None,
        }
    }

    /// The time left to answer.
    fn time_left(&self, now: Instant) -> Option<Duration> {
        let total = self.content.expires_in?;
        Some(total.saturating_sub(now.saturating_duration_since(self.shown_at)))
    }

    /// Whether this is the button that declines, which is also what the end of the time does.
    fn declines(&self, button: usize) -> bool {
        button + 1 == self.content.buttons.len()
    }

    fn armed(&self, at: Instant) -> bool {
        self.visible_since
            .is_some_and(|since| at.saturating_duration_since(since) >= ARMING_DELAY)
    }

    /// The button a person's click is on. The point comes from the low-level hook and is tested
    /// against where the card was placed; what a window message says is never used.
    fn button_under(&self, click: HookClick) -> Option<Press> {
        self.button_at(click.point)
    }

    fn button_at(&self, screen: POINT) -> Option<Press> {
        if !contains(&self.screen_rect, screen) {
            return None;
        }
        let point = POINT {
            x: screen.x - self.screen_rect.left,
            y: screen.y - self.screen_rect.top,
        };
        if let Some(index) = self
            .button_rects
            .iter()
            .position(|rect| contains(rect, point))
        {
            return Some(Press::Button(index));
        }
        // Only where it is visible: the body can be scrolled.
        let toggle = self
            .parts
            .iter()
            .find(|(part, _)| *part == Part::Toggle)
            .map(|(_, rect)| self.in_body(*rect))?;
        (contains(&self.body_rect, point) && contains(&toggle, point)).then_some(Press::Toggle)
    }

    /// A body block's rectangle in the client area, at the current scroll position.
    fn in_body(&self, rect: RECT) -> RECT {
        let (x, y) = (self.body_rect.left, self.body_rect.top - self.scroll);
        moved(
            rect,
            POINT {
                x: rect.left + x,
                y: rect.top + y,
            },
        )
    }

    /// A press begins. It counts only if the card had been on screen long enough when the
    /// person pressed, which also drops a press that started before this card replaced another.
    fn press(&mut self, down: Option<HookClick>) {
        self.pressed = down
            .filter(|click| self.armed(click.at))
            .and_then(|click| self.button_under(click));
        // A press anywhere but on a button, working or not yet, takes hold of the card.
        self.grip = down
            .filter(|click| {
                contains(&self.screen_rect, click.point) && self.button_under(*click).is_none()
            })
            .map(|click| POINT {
                x: click.point.x - self.screen_rect.left,
                y: click.point.y - self.screen_rect.top,
            });
    }

    /// Follow the mouse while the person holds the card. Returns the new top-left corner if it
    /// changed.
    fn drag_to(&mut self, cursor: POINT) -> Option<POINT> {
        let grip = self.grip?;
        let origin = POINT {
            x: cursor.x - grip.x,
            y: cursor.y - grip.y,
        };
        if (origin.x, origin.y) == (self.screen_rect.left, self.screen_rect.top) {
            return None;
        }
        self.screen_rect = moved(self.screen_rect, origin);
        Some(origin)
    }

    /// The press ends: the button, if the release is on the same one.
    fn release(&mut self, up: Option<HookClick>) -> Option<Press> {
        let pressed = self.pressed.take()?;
        (self.button_under(up?) == Some(pressed)).then_some(pressed)
    }
}

struct Ui {
    handler: Handler,
    commands: Arc<Mutex<VecDeque<Command>>>,
    host: HWND,
    card_window: HWND,
    card: Option<Card>,
    panel_window: HWND,
    panel: Option<Panel>,
    /// Where the person last dragged a card, for the next ones. Kept until the broker ends.
    moved_to: Option<POINT>,
    fonts: Option<CardFonts>,
    theme: Theme,
    /// Windows rounds the card and gives it a shadow; otherwise the card draws its edge.
    rounded: bool,
    tooltip: String,
    indicator: Indicator,
    paused: bool,
    taskbar_created: u32,
    mouse_hook: HHOOK,
    keyboard_hook: HHOOK,
    shortcut: bool,
    own_process: u32,
    /// The latest left-button press and release the low-level hook saw, anywhere on the
    /// screen, and whether Windows marked it as injected. The card consumes these.
    last_down: Option<HookClick>,
    last_up: Option<HookClick>,
    last_report: Option<Instant>,
}

/// Which of Semwright's answering windows a hook point lies on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Over {
    Elsewhere,
    Card,
    Panel,
}

/// One left-button event as the low-level mouse hook saw it.
#[derive(Clone, Copy)]
struct HookClick {
    at: Instant,
    injected: bool,
    /// Where it happened, in per-monitor-aware screen coordinates.
    point: POINT,
    /// Which visible Semwright window that point lies on.
    over: Over,
}

/// The click behind a button message a window received, if a person made it: the hook must
/// have seen it moments ago, not injected, on that window. A synthetic click fails because the
/// hook marks it injected; a posted message fails because the hook saw no matching person's
/// click on the window.
fn real_click(seen: Option<HookClick>, on: Over) -> Option<HookClick> {
    seen.filter(|click| {
        !click.injected && click.over == on && click.at.elapsed() < REAL_CLICK_WINDOW
    })
}

/// The person's click behind a button message `window` just received. Another window can cover
/// it; a click on that window is not a click on this one, even if a message is posted here at
/// the same time. Call from the window's procedure, where coordinates are per-monitor aware
/// like the hook's; inside the hook this query can answer in scaled coordinates.
fn person_click(
    window: HWND,
    on: Over,
    take: impl FnOnce(&mut Ui) -> Option<HookClick>,
) -> Option<HookClick> {
    let click = with_ui(|ui| real_click(take(ui), on)).flatten()?;
    // SAFETY: a plain query with a point value.
    let under =
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::WindowFromPoint(click.point) };
    (under == window).then_some(click)
}

/// Whether a low-level hook point lies on the visible card. The hook reports per-monitor-aware
/// coordinates, the ones the card was placed in. Window queries made inside the hook answered
/// in scaled coordinates on a 125% display, so the placement is the reference.
fn on_card(ui: &Ui, point: POINT) -> bool {
    let window = ui.card_window;
    // SAFETY: a plain query on the card window this thread owns.
    !window.is_null()
        && unsafe { IsWindowVisible(window) } != 0
        && ui
            .card
            .as_ref()
            .is_some_and(|card| contains(&card.screen_rect, point))
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Run `f` with the UI state. Never call into Win32 functions that send messages (window
/// creation, show, position, menus, DefWindowProc) inside `f`: they re-enter the window
/// procedure. A re-entrant call finds the state busy and gets `None`.
fn with_ui<T>(f: impl FnOnce(&mut Ui) -> T) -> Option<T> {
    UI.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        slot.as_mut().map(f)
    })
}

fn emit(event: DesktopEvent) {
    if let Some(handler) = with_ui(|ui| ui.handler.clone()) {
        handler(event);
    }
}

fn class(
    name: &[u16],
    procedure: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> bool {
    // SAFETY: a fully initialized WNDCLASSEXW whose strings outlive the call.
    unsafe {
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(procedure),
            hInstance: GetModuleHandleW(std::ptr::null()),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            lpszClassName: name.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&class) != 0
    }
}

type Started = std::result::Result<(isize, bool), Error>;

fn run(handler: Handler, commands: Arc<Mutex<VecDeque<Command>>>, ready: mpsc::Sender<Started>) {
    // SAFETY: thread-local DPI context for this UI thread only.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let host_class = wide("SemwrightDesktopHost");
    let card_class = wide("SemwrightApprovalCard");
    let panel_class = wide("SemwrightPermissions");
    if !class(&host_class, host_procedure)
        || !class(&card_class, card_procedure)
        || !class(&panel_class, panel::panel_procedure)
    {
        let _ = ready.send(Err(Error::unavailable(
            "The desktop approval window class could not be registered",
        )));
        return;
    }
    let title = wide("Semwright");
    // SAFETY: registered classes and NUL-terminated strings; no parent window.
    let (host, card_window, panel_window) = unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let host = CreateWindowExW(
            0,
            host_class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        let card = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            card_class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            CARD_WIDTH,
            200,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        let panel = CreateWindowExW(
            0,
            panel_class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            PANEL_DEFAULT,
            PANEL_DEFAULT,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        (host, card, panel)
    };
    if host.is_null() || card_window.is_null() || panel_window.is_null() {
        let _ = ready.send(Err(Error::unavailable(
            "The desktop approval window could not be created on this desktop",
        )));
        return;
    }
    // SAFETY: plain registrations owned by this thread; undone in `shutdown`.
    let (mouse_hook, keyboard_hook, shortcut, taskbar_created) = unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        (
            SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), instance, 0),
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), instance, 0),
            RegisterHotKey(
                host,
                HOTKEY_ID,
                MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
                STOP_KEY,
            ) != 0,
            RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
        )
    };
    if mouse_hook.is_null() {
        // Without the mouse hook no click can be proven real, so no card could be answered.
        // SAFETY: windows and registrations created above on this thread.
        unsafe {
            if !keyboard_hook.is_null() {
                UnhookWindowsHookEx(keyboard_hook);
            }
            if shortcut {
                UnregisterHotKey(host, HOTKEY_ID);
            }
            DestroyWindow(panel_window);
            DestroyWindow(card_window);
            DestroyWindow(host);
        }
        let _ = ready.send(Err(Error::unavailable(
            "The desktop approval card needs a low-level mouse hook, which Windows refused",
        )));
        return;
    }
    UI.with(|cell| {
        *cell.borrow_mut() = Some(Ui {
            handler,
            commands,
            host,
            card_window,
            card: None,
            panel_window,
            panel: None,
            moved_to: None,
            fonts: None,
            theme: look::LIGHT,
            rounded: round_window(card_window),
            tooltip: "Semwright: Idle".into(),
            indicator: Indicator::Idle,
            paused: false,
            taskbar_created,
            mouse_hook,
            keyboard_hook,
            shortcut,
            // SAFETY: no preconditions.
            own_process: unsafe { GetCurrentProcessId() },
            last_down: None,
            last_up: None,
            last_report: None,
        })
    });
    tray(NIM_ADD);
    let _ = ready.send(Ok((host as isize, shortcut)));
    // SAFETY: MSG is plain data; all-zero is a valid value.
    let mut message: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: standard message loop on the thread that owns the windows.
    while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {
        // SAFETY: `message` was filled by GetMessageW above.
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    UI.with(|cell| cell.borrow_mut().take());
}

fn icon(indicator: Indicator) -> HICON {
    let name = match indicator {
        Indicator::Idle | Indicator::Working => {
            if indicator == Indicator::Idle {
                IDI_APPLICATION
            } else {
                IDI_INFORMATION
            }
        }
        Indicator::Waiting | Indicator::Paused => IDI_WARNING,
    };
    // SAFETY: a predefined system icon.
    unsafe { LoadIconW(std::ptr::null_mut(), name) }
}

/// Add, update or remove the tray icon.
fn tray(message: u32) {
    let Some((host, tooltip, indicator)) =
        with_ui(|ui| (ui.host, ui.tooltip.clone(), ui.indicator))
    else {
        return;
    };
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: host,
        uID: TRAY_ID,
        uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
        uCallbackMessage: WM_TRAY,
        hIcon: icon(indicator),
        ..Default::default()
    };
    fill(&mut data.szTip, &tooltip);
    // SAFETY: `data` is a fully initialized NOTIFYICONDATAW for this thread's window.
    unsafe { Shell_NotifyIconW(message, &data) };
}

fn shutdown() {
    tray(NIM_DELETE);
    if let Some((host, card, panel, mouse, keyboard, shortcut)) = with_ui(|ui| {
        ui.fonts = None;
        ui.panel = None;
        (
            ui.host,
            ui.card_window,
            ui.panel_window,
            ui.mouse_hook,
            ui.keyboard_hook,
            ui.shortcut,
        )
    }) {
        // SAFETY: handles created on this thread in `run`.
        unsafe {
            UnhookWindowsHookEx(mouse);
            if !keyboard.is_null() {
                UnhookWindowsHookEx(keyboard);
            }
            if shortcut {
                UnregisterHotKey(host, HOTKEY_ID);
            }
            DestroyWindow(panel);
            DestroyWindow(card);
            DestroyWindow(host);
            PostQuitMessage(0);
        }
    }
}

fn drain_commands() {
    loop {
        let Some(command) =
            with_ui(|ui| ui.commands.lock().ok().and_then(|mut q| q.pop_front())).flatten()
        else {
            return;
        };
        match command {
            Command::Show {
                id,
                content,
                waiting,
            } => {
                let executable = content.executable.clone();
                with_ui(|ui| ui.card = Some(Card::new(id, *content, waiting)));
                place_card();
                if let Some(executable) = executable {
                    load_icon(id, executable);
                }
            }
            Command::Icon { id, icon } => {
                let window = with_ui(|ui| match &mut ui.card {
                    Some(card) if card.id == id => {
                        card.icon = Some(icon);
                        Some(ui.card_window)
                    }
                    _ => None,
                })
                .flatten();
                if let Some(window) = window {
                    // SAFETY: the card window owned by this thread.
                    unsafe { InvalidateRect(window, std::ptr::null(), 0) };
                }
            }
            Command::Waiting { id, waiting } => {
                let window = with_ui(|ui| match &mut ui.card {
                    Some(card) if card.id == id => {
                        card.waiting = waiting;
                        Some(ui.card_window)
                    }
                    _ => None,
                })
                .flatten();
                if let Some(window) = window {
                    // SAFETY: the card window owned by this thread.
                    unsafe { InvalidateRect(window, std::ptr::null(), 1) };
                }
            }
            Command::Hide { id } => {
                let window = with_ui(|ui| match &ui.card {
                    Some(card) if card.id == id => {
                        ui.card = None;
                        Some(ui.card_window)
                    }
                    _ => None,
                })
                .flatten();
                if let Some(window) = window {
                    // SAFETY: the card window owned by this thread.
                    unsafe {
                        KillTimer(window, COUNTDOWN_TIMER);
                        ShowWindow(window, SW_HIDE);
                    }
                }
            }
            Command::Status {
                tooltip,
                indicator,
                paused,
            } => {
                with_ui(|ui| {
                    ui.tooltip = tooltip;
                    ui.indicator = indicator;
                    ui.paused = paused;
                });
                tray(NIM_MODIFY);
            }
            Command::Panel(command) => panel::handle(command),
            Command::Quit => {
                shutdown();
                return;
            }
        }
    }
}

/// Read the program's icon on its own thread; the card shows a letter until it arrives, or
/// for good if it never does.
fn load_icon(id: u64, executable: PathBuf) {
    let Some((commands, host, dpi)) = with_ui(|ui| {
        let dpi = ui.fonts.as_ref().map_or(96, |fonts| fonts.dpi);
        (ui.commands.clone(), ui.host as isize, dpi)
    }) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("semwright-card-icon".into())
        .spawn(move || {
            let Some(icon) = program_icon(&executable, scale(ICON, dpi)) else {
                return;
            };
            if let Ok(mut commands) = commands.lock() {
                commands.push_back(Command::Icon { id, icon });
            }
            // SAFETY: posting to a window owned by the UI thread; a stale handle only fails.
            unsafe { PostMessageW(host as HWND, WM_COMMANDS, 0, 0) };
        });
}

fn scale(value: i32, dpi: u32) -> i32 {
    value * dpi as i32 / 96
}

fn text_rect(dc: HDC, font: HFONT, text: &[u16], width: i32, flags: u32) -> RECT {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: 0,
    };
    // SAFETY: a valid DC and font; `text` is NUL-terminated.
    unsafe {
        let previous = SelectObject(dc, font as HGDIOBJ);
        DrawTextW(dc, text.as_ptr(), -1, &mut rect, flags | DT_CALCRECT);
        SelectObject(dc, previous);
    }
    rect
}

/// `rect` with its top-left corner at `origin`.
fn moved(rect: RECT, origin: POINT) -> RECT {
    RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + rect.right - rect.left,
        bottom: origin.y + rect.bottom - rect.top,
    }
}

/// `rect` in the center of `work`.
fn centered(rect: RECT, work: RECT) -> RECT {
    let x = work.left + (work.right - work.left - (rect.right - rect.left)) / 2;
    let y = work.top + (work.bottom - work.top - (rect.bottom - rect.top)) / 2;
    inside(moved(rect, POINT { x, y }), work)
}

/// `rect` moved by the least that puts it inside `work`; the top-left corner wins if it does
/// not fit.
fn inside(rect: RECT, work: RECT) -> RECT {
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    let x = rect.left.min(work.right - width).max(work.left);
    let y = rect.top.min(work.bottom - height).max(work.top);
    moved(rect, POINT { x, y })
}

fn primary_work_area() -> RECT {
    let mut work = RECT::default();
    // SAFETY: `work` is a RECT the call fills.
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0) };
    work
}

/// The work area of the monitor that holds most of `rect`, or the nearest one.
fn work_area_at(rect: RECT) -> RECT {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: a valid RECT, and a MONITORINFO whose size is set.
    let found =
        unsafe { GetMonitorInfoW(MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST), &mut info) };
    if found == 0 {
        primary_work_area()
    } else {
        info.rcWork
    }
}

/// Move the card with the mouse while the person holds it. The position comes from the cursor,
/// not from the message, and only a real press can have started the drag.
fn drag_card(window: HWND) {
    let mut cursor = POINT::default();
    // SAFETY: `cursor` is a POINT the call fills.
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return;
    }
    let origin = with_ui(|ui| {
        let origin = ui.card.as_mut()?.drag_to(cursor)?;
        ui.moved_to = Some(origin);
        Some(origin)
    })
    .flatten();
    if let Some(origin) = origin {
        // SAFETY: the card window owned by this thread; the flags keep focus, size and order.
        unsafe {
            SetWindowPos(
                window,
                std::ptr::null_mut(),
                origin.x,
                origin.y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            )
        };
    }
}

/// Highlight the button under the mouse. It only changes how the button looks.
fn hover(window: HWND, inside: bool) {
    let mut cursor = POINT::default();
    // SAFETY: `cursor` is a POINT the call fills.
    let known = inside && unsafe { GetCursorPos(&mut cursor) } != 0;
    let changed = with_ui(|ui| {
        let card = ui.card.as_mut()?;
        let button = known.then(|| card.button_at(cursor)).flatten();
        (card.hover != button).then(|| card.hover = button)
    })
    .flatten()
    .is_some();
    if changed {
        let mut track = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: window,
            dwHoverTime: 0,
        };
        // SAFETY: this window and a structure whose size is set.
        unsafe {
            if inside {
                TrackMouseEvent(&mut track);
            }
            InvalidateRect(window, std::ptr::null(), 0);
        }
    }
}

/// The person let go of the card. If it ended partly off the screen, or on a monitor with
/// another scale, place it again there; that also makes its buttons wait again.
fn drop_card(window: HWND) {
    // SAFETY: a plain query on the card window this thread owns.
    let dpi = unsafe { GetDpiForWindow(window) };
    let dropped = with_ui(|ui| {
        let card = ui.card.as_mut()?;
        // A press that lost the mouse without a release answers nothing.
        card.pressed = None;
        card.grip.take()?;
        let same_scale = ui.fonts.as_ref().is_some_and(|fonts| fonts.dpi == dpi);
        Some((card.screen_rect, same_scale))
    })
    .flatten();
    if let Some((rect, same_scale)) = dropped {
        let fits = inside(rect, work_area_at(rect));
        if !same_scale || (fits.left, fits.top) != (rect.left, rect.top) {
            with_ui(|ui| {
                ui.moved_to = Some(POINT {
                    x: fits.left,
                    y: fits.top,
                })
            });
            place_card();
        }
    }
}

/// Position the blocks of the card's body for `width`, and return them with their height.
fn body_parts(
    dc: HDC,
    fonts: &CardFonts,
    content: &CardContent,
    width: i32,
) -> (Vec<(Part, RECT)>, i32) {
    let dpi = fonts.dpi;
    let wrap = DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL;
    let mut parts = Vec::new();
    let mut bottom = 0;
    let mut place = |part, size: RECT, space: i32| {
        let top = if bottom == 0 {
            0
        } else {
            bottom + scale(space, dpi)
        };
        bottom = top + size.bottom;
        parts.push((
            part,
            RECT {
                left: 0,
                top,
                right: size.right,
                bottom,
            },
        ));
    };
    if !content.lead.is_empty() {
        let mut size = text_rect(dc, fonts.text, &wide(&content.lead), width, wrap);
        size.right = width;
        place(Part::Lead, size, 0);
    }
    if let Some(warning) = &content.warning {
        let mut size = text_rect(
            dc,
            fonts.small_bold,
            &wide(warning),
            width,
            DT_SINGLELINE | DT_NOPREFIX,
        );
        size.right = (size.right + scale(16, dpi)).min(width);
        size.bottom += scale(8, dpi);
        place(Part::Warning, size, 10);
    }
    if !content.notes.is_empty() {
        let mut size = text_rect(dc, fonts.small, &wide(&content.notes), width, wrap);
        size.right = width;
        place(Part::Notes, size, 10);
    }
    if !content.details.is_empty() {
        let mut size = text_rect(
            dc,
            fonts.small_bold,
            &wide(toggle_label(content)),
            width,
            DT_SINGLELINE,
        );
        size.right += scale(12, dpi);
        size.bottom += scale(8, dpi);
        place(Part::Toggle, size, 6);
        if content.details_open {
            let inset = scale(DETAILS_INSET, dpi);
            let mut size = text_rect(
                dc,
                fonts.small,
                &wide(&content.details),
                width - 2 * inset,
                wrap,
            );
            size.right = width;
            size.bottom += 2 * inset;
            place(Part::Details, size, 4);
        }
    }
    (parts, bottom)
}

fn toggle_label(content: &CardContent) -> &'static str {
    if content.details_open {
        "Hide details"
    } else {
        "Details"
    }
}

/// Lay the card out for its window's DPI, size it to its content (at most 85% of the work
/// area), and show it without activating it: in the center of the primary work area, or where
/// the person last dragged a card, moved as needed to be fully on that screen. A card that is
/// already up stays where it is.
fn place_card() {
    let Some(window) = with_ui(|ui| ui.card_window) else {
        return;
    };
    // SAFETY: the card window owned by this thread.
    let dpi = match unsafe { GetDpiForWindow(window) } {
        0 => 96,
        dpi => dpi,
    };
    let theme = Theme::current();
    let origin = with_ui(|ui| {
        let placed = ui.card.as_ref().map(|card| card.screen_rect);
        ui.moved_to.or(placed
            .filter(|rect| rect.right > rect.left)
            .map(|rect| POINT {
                x: rect.left,
                y: rect.top,
            }))
    })
    .flatten();
    let work = match origin {
        // A point just inside the corner, so the monitor is the one the card is mostly read on.
        Some(origin) => work_area_at(moved(
            RECT {
                left: 0,
                top: 0,
                right: scale(CARD_WIDTH, dpi),
                bottom: scale(BUTTON_HEIGHT, dpi),
            },
            origin,
        )),
        None => primary_work_area(),
    };
    let geometry = with_ui(|ui| {
        ui.theme = theme;
        if ui.fonts.as_ref().is_none_or(|fonts| fonts.dpi != dpi) {
            ui.fonts = Some(CardFonts::new(dpi));
        }
        let fonts = ui.fonts.as_ref()?;
        let card = ui.card.as_mut()?;
        let padding = scale(CARD_PADDING, dpi);
        let gap = scale(GAP, dpi);
        let width = scale(CARD_WIDTH, dpi).min((work.right - work.left) - 2 * scale(MARGIN, dpi));
        let inner = width - 2 * padding;
        let beside = if card.content.program.is_some() {
            scale(ICON + ICON_GAP, dpi)
        } else {
            0
        };
        // SAFETY: a screen DC released below; GetDC does not send messages.
        let dc = unsafe { GetDC(window) };
        let widths: Vec<i32> = card
            .content
            .buttons
            .iter()
            .enumerate()
            .map(|(index, label)| {
                // Room for the longest time shown, so the buttons do not move as it runs.
                let time = card.content.expires_in.filter(|_| card.declines(index));
                let text = wide(&format!(
                    "{label}{}",
                    time.map(countdown).unwrap_or_default()
                ));
                text_rect(dc, fonts.text, &text, inner, DT_SINGLELINE | DT_NOPREFIX).right
                    + 2 * scale(BUTTON_PADDING, dpi)
            })
            .collect();
        let caption = text_rect(dc, fonts.small, &wide("Semwright"), inner, DT_SINGLELINE).bottom;
        let heading = text_rect(
            dc,
            fonts.title,
            &wide(&card.content.heading),
            inner - beside,
            DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
        )
        .bottom;
        let (parts, body_height) = body_parts(dc, fonts, &card.content, inner - beside);
        // SAFETY: the DC obtained above.
        unsafe { ReleaseDC(window, dc) };

        let caption_height = caption.max(scale(MARK, dpi));
        let heading_top = scale(14, dpi) + caption_height + scale(14, dpi);
        let body_top = heading_top + heading + scale(4, dpi);
        let button_height = scale(BUTTON_HEIGHT, dpi);
        let placed = arrange(&widths, inner, gap);
        let rows = placed.last().map_or(0, |(row, _, _)| row + 1);
        let footer = 2 * scale(14, dpi) + rows * button_height + (rows - 1).max(0) * gap;
        let below = scale(16, dpi) + footer;
        let max_height = (work.bottom - work.top) * 17 / 20;
        let body_visible = body_height.min((max_height - body_top - below).max(scale(48, dpi)));
        // Never shorter than the icon beside the text.
        let content = (body_top + body_visible)
            .max(heading_top + if beside > 0 { scale(ICON, dpi) } else { 0 });
        let height = content + below;
        card.heading_rect = RECT {
            left: padding + beside,
            top: heading_top,
            right: width - padding,
            bottom: heading_top + heading,
        };
        card.body_rect = RECT {
            left: padding + beside,
            top: body_top,
            right: width - padding,
            bottom: body_top + body_visible,
        };
        card.parts = parts;
        card.body_height = body_height;
        card.scroll = 0;
        card.visible_since = None;
        card.pressed = None;
        card.hover = None;
        card.grip = None;
        let buttons_top = height - footer + scale(14, dpi);
        card.button_rects = placed
            .iter()
            .map(|(row, left, button_width)| {
                let top = buttons_top + row * (button_height + gap);
                RECT {
                    left: padding + left,
                    top,
                    right: padding + left + button_width,
                    bottom: top + button_height,
                }
            })
            .collect();
        let size = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        card.screen_rect = match origin {
            Some(origin) => inside(moved(size, origin), work),
            None => centered(size, work),
        };
        let (x, y) = (card.screen_rect.left, card.screen_rect.top);
        Some((x, y, width, height))
    })
    .flatten();
    if let Some((x, y, width, height)) = geometry {
        // SAFETY: the card window owned by this thread. SWP_NOACTIVATE keeps focus where it is.
        unsafe {
            SetWindowPos(
                window,
                HWND_TOPMOST,
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            SetTimer(window, COUNTDOWN_TIMER, 1000, None);
            InvalidateRect(window, std::ptr::null(), 0);
        }
    }
}

fn paint(window: HWND) {
    // SAFETY: PAINTSTRUCT is plain data; all-zero is a valid value.
    let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let mut client = RECT::default();
    // SAFETY: WM_PAINT for this window; EndPaint below. The card is drawn off screen and
    // copied at once, so it never flickers; those objects are created and deleted here.
    unsafe {
        let dc = BeginPaint(window, &mut paint);
        windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut client);
        let memory = CreateCompatibleDC(dc);
        let bitmap = CreateCompatibleBitmap(dc, client.right.max(1), client.bottom.max(1));
        let previous = SelectObject(memory, bitmap as HGDIOBJ);
        SetBkMode(memory, TRANSPARENT as i32);
        with_ui(|ui| draw_card(ui, window, memory, client));
        BitBlt(dc, 0, 0, client.right, client.bottom, memory, 0, 0, SRCCOPY);
        SelectObject(memory, previous);
        DeleteObject(bitmap as HGDIOBJ);
        DeleteDC(memory);
        EndPaint(window, &paint);
    }
}

fn draw_text(dc: HDC, font: HFONT, color: COLORREF, text: &str, mut rect: RECT, flags: u32) {
    let text = wide(text);
    // SAFETY: a valid DC and font; `text` is NUL-terminated and DT_NOPREFIX leaves it as is.
    unsafe {
        let previous = SelectObject(dc, font as HGDIOBJ);
        SetTextColor(dc, color);
        DrawTextW(dc, text.as_ptr(), -1, &mut rect, flags | DT_NOPREFIX);
        SelectObject(dc, previous);
    }
}

fn fill_rect(dc: HDC, rect: RECT, color: COLORREF) {
    // SAFETY: a valid DC and a brush created and deleted here.
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &rect, brush);
        DeleteObject(brush as HGDIOBJ);
    }
}

/// The time left as it follows a button's label. Rounded up, so it never says 0:00 while an
/// answer still counts.
fn countdown(left: Duration) -> String {
    let seconds = left.as_millis().div_ceil(1000);
    format!(" ({}:{:02})", seconds / 60, seconds % 60)
}

fn draw_card(ui: &mut Ui, window: HWND, dc: HDC, client: RECT) {
    let theme = ui.theme;
    let (Some(fonts), Some(card)) = (ui.fonts.as_ref(), ui.card.as_mut()) else {
        return;
    };
    let now = Instant::now();
    let since = *card.visible_since.get_or_insert(now);
    let armed = card.armed(now);
    if !armed {
        // Paint again once the buttons work. The margin covers the timer's resolution.
        let left = ARMING_DELAY.saturating_sub(now.saturating_duration_since(since));
        // SAFETY: a timer on this window, handled in its procedure.
        unsafe { SetTimer(window, ARMING_TIMER, left.as_millis() as u32 + 20, None) };
    }
    let card = &*card;
    let dpi = fonts.dpi;
    let padding = scale(CARD_PADDING, dpi);
    fill_rect(dc, client, theme.background);

    if card.content.warning.is_some() {
        // An action that needs care is marked along the top edge too.
        let top = RECT {
            bottom: scale(STRIPE, dpi),
            ..client
        };
        fill_rect(dc, top, theme.caution);
    }

    // Who is asking and how many more questions wait.
    let mark = scale(MARK, dpi);
    let caption = RECT {
        left: padding,
        top: scale(14, dpi),
        right: client.right - padding,
        bottom: card.heading_rect.top - scale(14, dpi),
    };
    let mark_top = (caption.top + caption.bottom - mark) / 2;
    draw_mark(dc, padding, mark_top, mark, theme.background);
    let name = RECT {
        left: padding + mark + scale(8, dpi),
        ..caption
    };
    let line = DT_SINGLELINE | DT_VCENTER;
    draw_text(dc, fonts.small_bold, theme.muted, "Semwright", name, line);
    if card.waiting > 0 {
        let text = format!("{} more waiting", card.waiting);
        let width = text_rect(dc, fonts.small, &wide(&text), client.right, DT_SINGLELINE).right;
        let height = scale(BADGE, dpi);
        let top = (caption.top + caption.bottom - height) / 2;
        let badge = RECT {
            left: caption.right - width - 2 * scale(10, dpi),
            top,
            right: caption.right,
            bottom: top + height,
        };
        let (fill, edge) = (theme.badge, theme.badge_edge);
        rounded(dc, &badge, height / 2, fill, edge, theme.background);
        draw_text(dc, fonts.small, theme.text, &text, badge, line | DT_CENTER);
    }

    if let Some(program) = &card.content.program {
        draw_program(dc, fonts, &theme, card, program);
    }
    let wrap = DT_WORDBREAK | DT_EDITCONTROL | DT_NOCLIP;
    draw_text(
        dc,
        fonts.title,
        theme.text,
        &card.content.heading,
        card.heading_rect,
        wrap,
    );

    let clip = card.body_rect;
    // Only the top and bottom cut the text: a letter may reach slightly past its line's width.
    // SAFETY: a region created and deleted here, on this DC.
    unsafe {
        let region = CreateRectRgn(0, clip.top, client.right, clip.bottom);
        SelectClipRgn(dc, region);
        DeleteObject(region as HGDIOBJ);
    }
    for (part, rect) in &card.parts {
        let rect = card.in_body(*rect);
        match part {
            Part::Lead => draw_text(dc, fonts.text, theme.muted, &card.content.lead, rect, wrap),
            Part::Notes => draw_text(
                dc,
                fonts.small,
                theme.muted,
                &card.content.notes,
                rect,
                wrap,
            ),
            Part::Warning => {
                rounded(
                    dc,
                    &rect,
                    scale(4, dpi),
                    theme.warning,
                    theme.warning,
                    theme.background,
                );
                let text = card.content.warning.as_deref().unwrap_or_default();
                draw_text(
                    dc,
                    fonts.small_bold,
                    theme.warning_text,
                    text,
                    rect,
                    line | DT_CENTER | DT_END_ELLIPSIS,
                );
            }
            Part::Toggle => {
                let hot = card.hover == Some(Press::Toggle) || card.pressed == Some(Press::Toggle);
                let color = match (armed, hot) {
                    (false, _) => theme.disabled,
                    (true, true) => theme.text,
                    (true, false) => theme.muted,
                };
                let text = toggle_label(&card.content);
                draw_text(dc, fonts.small_bold, color, text, rect, line);
                chevron(dc, rect, color, card.content.details_open, dpi);
            }
            Part::Details => {
                rounded(
                    dc,
                    &rect,
                    scale(6, dpi),
                    theme.details,
                    theme.details,
                    theme.background,
                );
                let inset = scale(DETAILS_INSET, dpi);
                let text = RECT {
                    left: rect.left + inset,
                    top: rect.top + inset,
                    right: rect.right - inset,
                    bottom: rect.bottom - inset,
                };
                draw_text(
                    dc,
                    fonts.small,
                    theme.text,
                    &card.content.details,
                    text,
                    wrap,
                );
            }
        }
    }
    // SAFETY: removes the clip set above.
    unsafe { SelectClipRgn(dc, std::ptr::null_mut()) };

    let footer = RECT {
        top: card
            .button_rects
            .first()
            .map_or(client.bottom, |rect| rect.top - scale(14, dpi)),
        ..client
    };
    if card.body_height > clip.bottom - clip.top + card.scroll {
        let hint = RECT {
            top: clip.bottom,
            bottom: footer.top,
            ..clip
        };
        draw_text(dc, fonts.small, theme.muted, "Scroll for more", hint, line);
    }
    fill_rect(dc, footer, theme.footer);
    fill_rect(
        dc,
        RECT {
            bottom: footer.top + 1,
            ..footer
        },
        theme.line,
    );
    for (index, (rect, label)) in card
        .button_rects
        .iter()
        .zip(&card.content.buttons)
        .enumerate()
    {
        let this = Some(Press::Button(index));
        let hot = card.hover == this;
        let (fill, edge, text) = if card.pressed == this {
            (theme.pressed, theme.pressed, theme.pressed_text)
        } else if !armed {
            (theme.footer, theme.line, theme.disabled)
        } else if card.content.primary == Some(index) {
            let fill = if hot {
                theme.accent_hover
            } else {
                theme.accent
            };
            (fill, fill, theme.accent_text)
        } else if hot {
            (theme.button_hover, theme.edge, theme.text)
        } else {
            (theme.button, theme.edge, theme.text)
        };
        rounded(dc, rect, scale(4, dpi), fill, edge, theme.footer);
        let flags = line | DT_CENTER | DT_END_ELLIPSIS;
        let Some(left) = card.time_left(now).filter(|_| card.declines(index)) else {
            draw_text(dc, fonts.text, text, label, *rect, flags);
            continue;
        };
        // The label and the time are centered together, and only the time changes color.
        let time = countdown(left);
        let width =
            |text: &str| text_rect(dc, fonts.text, &wide(text), client.right, DT_SINGLELINE).right;
        let (label_width, time_width) = (width(label), width(&time));
        let start = rect.left + (rect.right - rect.left - label_width - time_width).max(0) / 2;
        let label_rect = RECT {
            left: start,
            right: start + label_width,
            ..*rect
        };
        let time_rect = RECT {
            left: label_rect.right,
            ..*rect
        };
        let color = if card.pressed == this || !armed {
            text
        } else if left <= LAST_CALL {
            theme.caution_text
        } else {
            theme.muted
        };
        draw_text(dc, fonts.text, text, label, label_rect, line);
        draw_text(dc, fonts.text, color, &time, time_rect, line);
    }
    if !ui.rounded {
        // SAFETY: a valid DC and a brush created and deleted here.
        unsafe {
            let brush = CreateSolidBrush(theme.edge);
            FrameRect(dc, &client, brush);
            DeleteObject(brush as HGDIOBJ);
        }
    }
}

/// The program's icon, or its first letter on a tile while there is none.
fn draw_program(dc: HDC, fonts: &CardFonts, theme: &Theme, card: &Card, program: &str) {
    let size = scale(ICON, fonts.dpi);
    let (left, top) = (scale(CARD_PADDING, fonts.dpi), card.heading_rect.top);
    if let Some(icon) = &card.icon {
        // SAFETY: a valid DC and an icon the card owns.
        unsafe {
            DrawIconEx(
                dc,
                left,
                top,
                icon.handle(),
                size,
                size,
                0,
                std::ptr::null_mut(),
                DI_NORMAL,
            )
        };
        return;
    }
    let tile = RECT {
        left,
        top,
        right: left + size,
        bottom: top + size,
    };
    rounded(
        dc,
        &tile,
        scale(6, fonts.dpi),
        theme.details,
        theme.line,
        theme.background,
    );
    let letter: String = program
        .chars()
        .find(|character| character.is_alphanumeric())
        .map(|character| character.to_uppercase().collect())
        .unwrap_or_default();
    draw_text(
        dc,
        fonts.title,
        theme.muted,
        &letter,
        tile,
        DT_SINGLELINE | DT_VCENTER | DT_CENTER,
    );
}

/// The small arrow after "Details", down when it opens and up when it closes.
fn chevron(dc: HDC, toggle: RECT, color: COLORREF, open: bool, dpi: u32) {
    let arm = scale(3, dpi);
    let right = toggle.right - scale(1, dpi);
    let middle = (toggle.top + toggle.bottom) / 2;
    let (side, tip) = if open {
        (middle + arm / 2, middle + arm / 2 - arm)
    } else {
        (middle - arm / 2, middle - arm / 2 + arm)
    };
    // SAFETY: a valid DC and a pen created and deleted here.
    unsafe {
        let pen = CreatePen(PS_SOLID, scale(1, dpi).max(1), color);
        let previous = SelectObject(dc, pen as HGDIOBJ);
        MoveToEx(dc, right - 2 * arm, side, std::ptr::null_mut());
        LineTo(dc, right - arm, tip);
        LineTo(dc, right + 1, side + if open { 1 } else { -1 });
        SelectObject(dc, previous);
        DeleteObject(pen as HGDIOBJ);
    }
}

fn contains(rect: &RECT, point: POINT) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

unsafe extern "system" fn card_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_PAINT => {
            paint(window);
            return 0;
        }
        // The position in these messages is ignored: anyone can post them. Only the click the
        // hook saw says which button the person is on.
        WM_LBUTTONDOWN => {
            let click = person_click(window, Over::Card, |ui| ui.last_down.take());
            let held = with_ui(|ui| {
                ui.card.as_mut().is_some_and(|card| {
                    card.press(click);
                    card.pressed.is_some() || card.grip.is_some()
                })
            })
            .unwrap_or(false);
            if held {
                // SAFETY: this window; the capture ends with the release. Painting now shows
                // the button pressed even for a quick click.
                unsafe {
                    SetCapture(window);
                    InvalidateRect(window, std::ptr::null(), 0);
                    UpdateWindow(window);
                }
            }
            return 0;
        }
        WM_MOUSEMOVE => {
            if wparam & MK_LBUTTON as usize == 0 {
                drop_card(window);
            } else {
                drag_card(window);
            }
            hover(window, true);
            return 0;
        }
        WM_MOUSELEAVE => {
            hover(window, false);
            return 0;
        }
        WM_CAPTURECHANGED => {
            drop_card(window);
            return 0;
        }
        WM_LBUTTONUP => {
            let click = person_click(window, Over::Card, |ui| ui.last_up.take());
            let pressed = with_ui(|ui| {
                let card = ui.card.as_mut()?;
                let press = card.release(click)?;
                if press == Press::Toggle {
                    card.content.details_open = !card.content.details_open;
                }
                Some((card.id, press))
            })
            .flatten();
            // SAFETY: this window, and this thread's own capture, if any; ending it drops the
            // card.
            unsafe {
                ReleaseCapture();
                InvalidateRect(window, std::ptr::null(), 0);
            }
            match pressed {
                Some((card, Press::Button(button))) => {
                    emit(DesktopEvent::Pressed { card, button });
                }
                // The buttons may move, so they wait again after this.
                Some((_, Press::Toggle)) => place_card(),
                None => {}
            }
            return 0;
        }
        WM_TIMER if wparam == COUNTDOWN_TIMER => {
            // SAFETY: this window.
            unsafe { InvalidateRect(window, std::ptr::null(), 0) };
            return 0;
        }
        WM_TIMER if wparam == ARMING_TIMER => {
            // SAFETY: this window and its timer; painting decides whether the card is armed.
            unsafe {
                KillTimer(window, ARMING_TIMER);
                InvalidateRect(window, std::ptr::null(), 1);
            }
            return 0;
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xffff) as i16 as i32;
            let changed = with_ui(|ui| {
                let dpi = ui.fonts.as_ref().map_or(96, |fonts| fonts.dpi);
                let card = ui.card.as_mut()?;
                let visible = card.body_rect.bottom - card.body_rect.top;
                let limit = (card.body_height - visible).max(0);
                let next = (card.scroll - delta.signum() * scale(WHEEL_STEP, dpi)).clamp(0, limit);
                (next != card.scroll).then(|| card.scroll = next)
            })
            .flatten();
            if changed.is_some() {
                // SAFETY: this window.
                unsafe { InvalidateRect(window, std::ptr::null(), 1) };
            }
            return 0;
        }
        // While the person drags the card to a monitor with another scale it keeps its size;
        // letting go places it again.
        WM_DPICHANGED if with_ui(|ui| ui.card.as_ref()?.grip).flatten().is_some() => return 0,
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            place_card();
            return 0;
        }
        _ => {}
    }
    // SAFETY: default handling for this window's messages.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// The stop item. It names the shortcut only when this process owns it, because otherwise the
/// keys do nothing here; choosing the item works either way.
fn stop_item(shortcut: bool) -> String {
    let label = "Stop all agent work";
    if shortcut {
        format!("{label}\t{STOP_SHORTCUT}")
    } else {
        label.into()
    }
}

fn show_menu(host: HWND) {
    let Some((paused, shortcut)) = with_ui(|ui| (ui.paused, ui.shortcut)) else {
        return;
    };
    let tooltip = with_ui(|ui| ui.tooltip.clone()).unwrap_or_default();
    // SAFETY: a menu created and destroyed here; TrackPopupMenu runs a modal loop, so no UI
    // state is borrowed across it. SetForegroundWindow is the documented requirement for the
    // menu to close when the person clicks elsewhere; it activates only Semwright's own
    // hidden host window, after the person clicked the tray icon.
    let choice = unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wide(&tooltip).as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(
            menu,
            MF_STRING,
            MENU_PERMISSIONS,
            wide("Permissions\u{2026}").as_ptr(),
        );
        let pause = if paused {
            "Resume agent"
        } else {
            "Pause agent"
        };
        AppendMenuW(menu, MF_STRING, MENU_PAUSE, wide(pause).as_ptr());
        AppendMenuW(
            menu,
            MF_STRING,
            MENU_STOP,
            wide(&stop_item(shortcut)).as_ptr(),
        );
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        SetForegroundWindow(host);
        let choice = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            point.x,
            point.y,
            0,
            host,
            std::ptr::null(),
        );
        DestroyMenu(menu);
        choice as usize
    };
    match choice {
        MENU_PAUSE => emit(DesktopEvent::TogglePause),
        MENU_STOP => emit(DesktopEvent::Stop),
        MENU_PERMISSIONS => emit(DesktopEvent::OpenPermissions),
        _ => {}
    }
}

unsafe extern "system" fn host_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_COMMANDS => {
            drain_commands();
            return 0;
        }
        WM_HOTKEY if wparam == HOTKEY_ID as WPARAM => {
            emit(DesktopEvent::Stop);
            return 0;
        }
        WM_TRAY => {
            let event = (lparam & 0xffff) as u32;
            if matches!(event, WM_LBUTTONUP | WM_RBUTTONUP | WM_CONTEXTMENU) {
                show_menu(window);
            }
            return 0;
        }
        WM_DESTROY => return 0,
        _ => {}
    }
    if with_ui(|ui| ui.taskbar_created).is_some_and(|created| created != 0 && created == message) {
        // Explorer restarted: the notification area forgot the icon.
        tray(NIM_ADD);
        return 0;
    }
    // SAFETY: default handling for this window's messages.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Whether `window` belongs to this process (the card, the menu, the host).
fn own_window(ui: &Ui, window: HWND) -> bool {
    if window.is_null() {
        return false;
    }
    let mut process = 0u32;
    // SAFETY: a plain query; an invalid handle yields 0.
    unsafe { GetWindowThreadProcessId(window, &mut process) };
    process == ui.own_process
}

fn report_activity(ui: &mut Ui) -> bool {
    let now = Instant::now();
    if ui
        .last_report
        .is_some_and(|at| now.duration_since(at) < ACTIVITY_REPORT_INTERVAL)
    {
        return false;
    }
    ui.last_report = Some(now);
    true
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        // SAFETY: for WH_MOUSE_LL with code >= 0, lparam points to an MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        let injected = info.flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0;
        let message = wparam as u32;
        let mut over = Over::Elsewhere;
        if matches!(message, WM_LBUTTONDOWN | WM_LBUTTONUP) {
            with_ui(|ui| {
                // The card is topmost, so it wins where the two overlap.
                over = if on_card(ui, info.pt) {
                    Over::Card
                } else if panel::on_panel(ui, info.pt) {
                    Over::Panel
                } else {
                    Over::Elsewhere
                };
                let click = HookClick {
                    at: Instant::now(),
                    injected,
                    point: info.pt,
                    over,
                };
                match message {
                    WM_LBUTTONDOWN => ui.last_down = Some(click),
                    _ => ui.last_up = Some(click),
                }
            });
        }
        let button = matches!(
            message,
            WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_RBUTTONDOWN
                | WM_MBUTTONDOWN
                | WM_XBUTTONDOWN
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
        );
        if !injected && button {
            // SAFETY: plain queries with a point from the hook data.
            let target = unsafe {
                GetAncestor(
                    windows_sys::Win32::UI::WindowsAndMessaging::WindowFromPoint(info.pt),
                    GA_ROOT,
                )
            };
            let report = with_ui(|ui| {
                // The card is topmost, so its rectangle is enough. The permissions panel can lie
                // behind another program, whose clicks are the person's: only a click that lands
                // on the panel's own window is left out.
                if on_card(ui, info.pt) || own_window(ui, target) {
                    false
                } else {
                    report_activity(ui)
                }
            })
            .unwrap_or(false);
            if report {
                emit(DesktopEvent::PersonInput);
            }
        }
    }
    // SAFETY: pass the event on unchanged; Semwright never swallows input.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 && matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
        // SAFETY: for WH_KEYBOARD_LL with code >= 0, lparam points to a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let injected = info.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) != 0;
        if !injected {
            // SAFETY: a plain query.
            let foreground = unsafe { GetForegroundWindow() };
            let report =
                with_ui(|ui| !own_window(ui, foreground) && report_activity(ui)).unwrap_or(false);
            if report {
                emit(DesktopEvent::PersonInput);
            }
        }
    }
    // SAFETY: pass the event on unchanged; Semwright never swallows input.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A card placed at (1000, 500) with two buttons side by side.
    fn card(visible_since: Option<Instant>) -> Card {
        let button = |left| RECT {
            left,
            top: 100,
            right: left + 80,
            bottom: 132,
        };
        let content = CardContent {
            buttons: vec!["Approve once".into(), "Decline".into()],
            details: "Command".into(),
            ..Default::default()
        };
        Card {
            button_rects: vec![button(100), button(200)],
            body_rect: RECT {
                left: 20,
                top: 40,
                right: 400,
                bottom: 90,
            },
            parts: vec![(
                Part::Toggle,
                RECT {
                    left: 0,
                    top: 0,
                    right: 80,
                    bottom: 20,
                },
            )],
            screen_rect: RECT {
                left: 1000,
                top: 500,
                right: 1460,
                bottom: 700,
            },
            visible_since,
            ..Card::new(1, content, 0)
        }
    }

    #[test]
    fn the_details_line_is_pressed_only_where_it_is_visible() {
        let ready = Instant::now() + ARMING_DELAY;
        let mut card = card(Some(ready - ARMING_DELAY));
        let toggle = POINT { x: 1030, y: 545 };
        card.press(click(ready, toggle));
        assert!(card.grip.is_none());
        assert_eq!(card.release(click(ready, toggle)), Some(Press::Toggle));
        // Scrolled out of view, the same spot only holds the card.
        card.scroll = 30;
        card.press(click(ready, toggle));
        assert!(card.pressed.is_none() && card.grip.is_some());
    }

    const APPROVE: POINT = POINT { x: 1140, y: 615 };
    const REFUSE: POINT = POINT { x: 1240, y: 615 };

    fn click(at: Instant, point: POINT) -> Option<HookClick> {
        Some(HookClick {
            at,
            injected: false,
            point,
            over: Over::Card,
        })
    }

    #[test]
    fn a_press_counts_only_after_the_card_has_been_visible() {
        let shown = Instant::now();
        let ready = shown + ARMING_DELAY;

        let mut waiting = card(Some(shown));
        waiting.press(click(ready - Duration::from_millis(1), APPROVE));
        // Releasing after the delay does not rescue a press made before it.
        assert_eq!(waiting.release(click(ready, APPROVE)), None);

        let mut armed = card(Some(shown));
        armed.press(click(ready, APPROVE));
        assert_eq!(armed.release(click(ready, APPROVE)), Some(Press::Button(0)));

        let mut unseen = card(None);
        unseen.press(click(ready, APPROVE));
        assert_eq!(unseen.release(click(ready, APPROVE)), None);

        // A press made before this card replaced the previous one.
        let mut replaced = card(Some(shown));
        replaced.press(click(shown - Duration::from_millis(50), APPROVE));
        assert_eq!(replaced.release(click(ready, APPROVE)), None);
    }

    #[test]
    fn the_button_is_the_one_under_the_persons_click() {
        let shown = Instant::now();
        let ready = shown + ARMING_DELAY;
        let mut card = card(Some(shown));
        card.press(click(ready, REFUSE));
        assert_eq!(card.release(click(ready, REFUSE)), Some(Press::Button(1)));

        // Pressed on one button, released on another, off the buttons or never seen.
        for up in [
            click(ready, APPROVE),
            click(ready, POINT { x: 1010, y: 510 }),
            None,
        ] {
            card.press(click(ready, REFUSE));
            assert_eq!(card.release(up), None);
        }
        // A real click on the card's text presses nothing, nor does one outside the card.
        for down in [POINT { x: 1010, y: 510 }, POINT { x: 140, y: 115 }] {
            card.press(click(ready, down));
            assert_eq!(card.release(click(ready, APPROVE)), None);
        }
    }

    #[test]
    fn a_press_off_the_buttons_drags_the_card() {
        let shown = Instant::now();
        let ready = shown + ARMING_DELAY;
        let mut card = card(Some(shown));
        card.press(click(ready, POINT { x: 1010, y: 510 }));
        assert!(card.drag_to(POINT { x: 1010, y: 510 }).is_none());
        let origin = card.drag_to(POINT { x: 710, y: 410 }).unwrap();
        assert_eq!((origin.x, origin.y), (700, 400));
        assert_eq!(
            (card.screen_rect.right, card.screen_rect.bottom),
            (1160, 600)
        );
        // Letting go answers nothing, even over a button.
        assert_eq!(card.release(click(ready, POINT { x: 840, y: 515 })), None);
        // The buttons moved with the card.
        card.press(click(ready, POINT { x: 840, y: 515 }));
        assert!(card.grip.is_none());
        assert_eq!(
            card.release(click(ready, POINT { x: 840, y: 515 })),
            Some(Press::Button(0))
        );

        // A button never drags, also while it is disabled, and neither does a click the hook
        // did not see or one outside the card.
        card.visible_since = None;
        for down in [
            click(ready, POINT { x: 840, y: 515 }),
            click(ready, POINT { x: 10, y: 10 }),
            None,
        ] {
            card.press(down);
            assert!(card.drag_to(POINT { x: 0, y: 0 }).is_none());
        }
    }

    #[test]
    fn cards_are_centered_and_stay_on_the_screen() {
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let size = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 200,
        };
        let at = |rect: RECT| (rect.left, rect.top, rect.right, rect.bottom);
        assert_eq!(at(centered(size, work)), (-1160, 420, -760, 620));
        let kept = moved(size, POINT { x: -1000, y: 10 });
        assert_eq!(at(inside(kept, work)), at(kept));
        for (x, y, fits) in [(-100, 1000, (-400, 840)), (-3000, -50, (-1920, 0))] {
            let rect = inside(moved(size, POINT { x, y }), work);
            assert_eq!((rect.left, rect.top), fits);
        }
        let tall = RECT {
            bottom: 2000,
            ..size
        };
        assert_eq!(centered(tall, work).top, 0);
    }

    #[test]
    fn only_a_recent_person_click_on_the_card_counts() {
        let now = Instant::now();
        let real_click = |seen, on| real_click(seen, on).is_some();
        let click = |at, injected, over| {
            Some(HookClick {
                at,
                injected,
                point: APPROVE,
                over,
            })
        };
        assert!(real_click(click(now, false, Over::Card), Over::Card));
        assert!(real_click(click(now, false, Over::Panel), Over::Panel));
        assert!(!real_click(click(now, false, Over::Card), Over::Panel));
        assert!(!real_click(click(now, true, Over::Card), Over::Card));
        assert!(!real_click(click(now, false, Over::Elsewhere), Over::Card));
        assert!(!real_click(None, Over::Card));
        let old = now.checked_sub(Duration::from_secs(2)).unwrap_or(now);
        if old != now {
            assert!(!real_click(click(old, false, Over::Card), Over::Card));
        }
    }

    #[test]
    fn tooltips_are_truncated_and_terminated() {
        let mut buffer = [7u16; 4];
        fill(&mut buffer, "Semwright");
        assert_eq!(buffer, [b'S' as u16, b'e' as u16, b'm' as u16, 0]);
        fill(&mut buffer, "");
        assert_eq!(buffer[0], 0);
    }

    #[test]
    fn rectangles_exclude_their_far_edges() {
        let point = POINT { x: 12, y: -5 };
        let rect = RECT {
            left: 0,
            top: -10,
            right: 20,
            bottom: 0,
        };
        assert!(contains(&rect, point));
        assert!(!contains(&rect, POINT { x: 20, y: -5 }));
    }

    #[test]
    fn the_menu_names_the_stop_shortcut_only_when_it_works() {
        assert_eq!(stop_item(true), "Stop all agent work\tCtrl+Alt+Shift+S");
        assert_eq!(stop_item(false), "Stop all agent work");
    }

    #[test]
    fn layout_scales_with_dpi() {
        assert_eq!(scale(CARD_WIDTH, 96), CARD_WIDTH);
        assert_eq!(scale(CARD_WIDTH, 144), CARD_WIDTH * 3 / 2);
    }

    #[test]
    fn the_time_left_counts_down_and_stops_at_zero() {
        let mut card = card(None);
        assert!(card.time_left(Instant::now()).is_none());
        card.content.expires_in = Some(Duration::from_secs(200));
        let shown = card.shown_at;
        let left = |seconds| card.time_left(shown + Duration::from_secs(seconds));
        assert_eq!(left(50), Some(Duration::from_secs(150)));
        assert_eq!(left(999), Some(Duration::ZERO));
        assert_eq!(countdown(Duration::from_millis(271_001)), " (4:32)");
        assert_eq!(countdown(Duration::from_millis(1)), " (0:01)");
    }

    #[test]
    fn the_time_is_on_the_button_that_declines() {
        let card = card(None);
        assert_eq!(card.content.buttons[1], "Decline");
        assert!(card.declines(1) && !card.declines(0));
    }
}
