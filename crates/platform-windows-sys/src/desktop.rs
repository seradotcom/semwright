//! The broker's own desktop surface: an approval card that never takes focus, a notification
//! area indicator with pause and stop, a global stop shortcut, and detection of the person's
//! real keyboard and mouse input.
//!
//! Everything runs on one dedicated UI thread. Answers and controls reach the broker only
//! through the `events` callback; nothing is exposed over IPC.
//!
//! Only real hardware input can press a card button. Low-level hooks see the injected flag on
//! every synthetic event (SendInput from any process, Semwright's own included), and a click
//! counts only when the hook saw a real button press and release over the card. Posted window
//! messages and accessibility Invoke calls therefore cannot answer: the card has no child
//! controls, so it exposes no invokable buttons. The hooks record that input happened and where,
//! never which key.
use semwright_types::{Error, Result};
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
    Graphics::Gdi::{
        BeginPaint, CreateFontIndirectW, CreatePen, CreateSolidBrush, DT_CALCRECT, DT_CENTER,
        DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
        DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, GetTextExtentPoint32W, HDC, HFONT,
        HGDIOBJ, InvalidateRect, PAINTSTRUCT, PS_SOLID, ReleaseDC, RoundRect, SelectObject,
        SetBkMode, SetTextColor, TRANSPARENT,
    },
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentProcessId},
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
            SetThreadDpiAwarenessContext, SystemParametersInfoForDpi,
        },
        Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
        },
        Shell::{
            NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND,
            NIIF_RESPECT_QUIET_TIME, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
            Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CS_HREDRAW, CS_VREDRAW, CallNextHookEx, CreatePopupMenu, CreateWindowExW,
            DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, GA_ROOT, GetAncestor,
            GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowRect,
            GetWindowThreadProcessId, HHOOK, HICON, HWND_TOPMOST, IDC_ARROW, IDI_APPLICATION,
            IDI_INFORMATION, IDI_WARNING, IsWindowVisible, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
            LLKHF_LOWER_IL_INJECTED, LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED, LoadCursorW,
            LoadIconW, MA_NOACTIVATE, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, MSLLHOOKSTRUCT,
            NONCLIENTMETRICSW, PostMessageW, PostQuitMessage, RegisterClassExW,
            RegisterWindowMessageW, SPI_GETNONCLIENTMETRICS, SPI_GETWORKAREA, SW_HIDE,
            SWP_NOACTIVATE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, SetWindowsHookExW,
            ShowWindow, SystemParametersInfoW, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
            TrackPopupMenu, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
            WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_DPICHANGED, WM_HOTKEY, WM_KEYDOWN,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL,
            WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
            WNDCLASSEXW, WS_BORDER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            WS_OVERLAPPED, WS_OVERLAPPEDWINDOW, WS_POPUP,
        },
    },
};

mod panel;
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
const ACTIVITY_REPORT_INTERVAL: Duration = Duration::from_millis(250);

// Layout in 96-DPI pixels.
const CARD_WIDTH: i32 = 460;
const PADDING: i32 = 16;
const GAP: i32 = 8;
const BUTTON_HEIGHT: i32 = 32;
const BUTTON_PADDING: i32 = 14;
const MARGIN: i32 = 16;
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

enum Command {
    Show {
        id: u64,
        heading: String,
        body: String,
        buttons: Vec<String>,
        waiting: usize,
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

    /// Show a card in the corner of the primary work area without activating it, replacing
    /// any card shown. `waiting` is how many more questions are queued behind it.
    pub fn show_card(&self, id: u64, heading: &str, body: &str, buttons: &[&str], waiting: usize) {
        self.send(Command::Show {
            id,
            heading: heading.to_owned(),
            body: body.to_owned(),
            buttons: buttons.iter().map(|label| (*label).to_owned()).collect(),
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

impl Fonts {
    fn new(dpi: u32) -> Self {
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
        let mut regular = metrics.lfMessageFont;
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
    heading: Vec<u16>,
    body: Vec<u16>,
    buttons: Vec<Vec<u16>>,
    waiting: usize,
    /// Client-area rectangles, computed by layout.
    button_rects: Vec<RECT>,
    body_rect: RECT,
    /// Where the card was placed on screen, in the coordinates this thread used to place it.
    screen_rect: RECT,
    body_height: i32,
    scroll: i32,
    /// The button under a real press, until release.
    pressed: Option<usize>,
}

struct Ui {
    handler: Handler,
    commands: Arc<Mutex<VecDeque<Command>>>,
    host: HWND,
    card_window: HWND,
    card: Option<Card>,
    panel_window: HWND,
    panel: Option<Panel>,
    fonts: Option<Fonts>,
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
    /// Which visible Semwright window the hook's point lies on.
    over: Over,
}

/// Whether a window may treat its own button message as a person's click: the hook must
/// have seen the matching event moments ago, not injected, on that window. A synthetic click
/// fails because the hook marks it injected; a posted message fails because the hook saw no
/// matching person's click on the window.
fn real_click(seen: Option<HookClick>, on: Over) -> bool {
    seen.is_some_and(|click| {
        !click.injected && click.over == on && click.at.elapsed() < REAL_CLICK_WINDOW
    })
}

/// Whether a low-level hook point lies on the visible card. Called from inside the hook,
/// `WindowFromPoint` and `GetWindowRect` answered in scaled coordinates on a 125% display while
/// the hook reported per-monitor-aware ones, so the rectangle the card was placed at is tested
/// first, then the window's own rectangle.
fn on_card(ui: &Ui, point: POINT) -> bool {
    let window = ui.card_window;
    let Some(card) = ui.card.as_ref() else {
        return false;
    };
    // SAFETY: a plain query on the card window this thread owns.
    if window.is_null() || unsafe { IsWindowVisible(window) } == 0 {
        return false;
    }
    // The placement rectangle is in the per-monitor-aware coordinates the hook reports; the
    // window query below can answer in scaled coordinates inside the hook.
    if contains(&card.screen_rect, point) {
        return true;
    }
    let mut rect = RECT::default();
    // SAFETY: `rect` is a RECT the call fills.
    let placed = unsafe { GetWindowRect(window, &mut rect) } != 0;
    placed && contains(&rect, point)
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
            WS_POPUP | WS_BORDER,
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
            fonts: None,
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
    tray(NIM_ADD, None);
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

/// Add, update or remove the tray icon, optionally with a quiet notification balloon.
fn tray(message: u32, balloon: Option<(&str, &str)>) {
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
    if let Some((title, text)) = balloon {
        data.uFlags |= NIF_INFO;
        data.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
        fill(&mut data.szInfoTitle, title);
        fill(&mut data.szInfo, text);
    }
    // SAFETY: `data` is a fully initialized NOTIFYICONDATAW for this thread's window.
    unsafe { Shell_NotifyIconW(message, &data) };
}

fn shutdown() {
    tray(NIM_DELETE, None);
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
                heading,
                body,
                buttons,
                waiting,
            } => {
                let balloon = heading.clone();
                with_ui(|ui| {
                    ui.card = Some(Card {
                        id,
                        heading: wide(&heading),
                        body: wide(&body),
                        buttons: buttons.iter().map(|label| wide(label)).collect(),
                        waiting,
                        button_rects: Vec::new(),
                        body_rect: RECT::default(),
                        screen_rect: RECT::default(),
                        body_height: 0,
                        scroll: 0,
                        pressed: None,
                    })
                });
                place_card();
                tray(NIM_MODIFY, Some(("Semwright approval waiting", &balloon)));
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
                    unsafe { ShowWindow(window, SW_HIDE) };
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
                tray(NIM_MODIFY, None);
            }
            Command::Panel(command) => panel::handle(command),
            Command::Quit => {
                shutdown();
                return;
            }
        }
    }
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

/// Lay the card out for its window's DPI, size it to its content (at most 70% of the work
/// area), and show it in the bottom-right corner without activating it.
fn place_card() {
    let Some(window) = with_ui(|ui| ui.card_window) else {
        return;
    };
    // SAFETY: the card window owned by this thread.
    let dpi = match unsafe { GetDpiForWindow(window) } {
        0 => 96,
        dpi => dpi,
    };
    let mut work = RECT::default();
    // SAFETY: `work` is a RECT the call fills.
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0) };
    let geometry = with_ui(|ui| {
        if ui.fonts.as_ref().is_none_or(|fonts| fonts.dpi != dpi) {
            ui.fonts = Some(Fonts::new(dpi));
        }
        let fonts = ui.fonts.as_ref()?;
        let card = ui.card.as_mut()?;
        let padding = scale(PADDING, dpi);
        let gap = scale(GAP, dpi);
        // SAFETY: a screen DC released below; GetDC does not send messages.
        let dc = unsafe { GetDC(window) };
        let mut widths = Vec::new();
        for label in &card.buttons {
            let mut size = SIZE::default();
            // SAFETY: NUL-terminated label; the length excludes the terminator.
            unsafe {
                let previous = SelectObject(dc, fonts.normal as HGDIOBJ);
                GetTextExtentPoint32W(dc, label.as_ptr(), label.len() as i32 - 1, &mut size);
                SelectObject(dc, previous);
            }
            widths.push(size.cx + 2 * scale(BUTTON_PADDING, dpi));
        }
        // Wide enough for every button in one row, within the work area.
        let buttons_width =
            widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1).max(0) + 2 * padding;
        let width = scale(CARD_WIDTH, dpi)
            .max(buttons_width)
            .min((work.right - work.left) - 2 * scale(MARGIN, dpi));
        let inner = width - 2 * padding;
        let caption = text_rect(
            dc,
            fonts.normal,
            &wide("Semwright approval"),
            inner,
            DT_SINGLELINE,
        );
        let heading = text_rect(
            dc,
            fonts.bold,
            &card.heading,
            inner,
            DT_WORDBREAK | DT_NOPREFIX,
        );
        let body = text_rect(
            dc,
            fonts.normal,
            &card.body,
            inner,
            DT_WORDBREAK | DT_NOPREFIX,
        );
        // SAFETY: the DC obtained above.
        unsafe { ReleaseDC(window, dc) };
        let button_height = scale(BUTTON_HEIGHT, dpi);
        let fixed = padding
            + caption.bottom
            + gap
            + heading.bottom
            + gap
            + 2 * gap
            + button_height
            + padding;
        let max_height = (work.bottom - work.top) * 7 / 10;
        let body_visible = body.bottom.min((max_height - fixed).max(scale(48, dpi)));
        let height = fixed + body_visible;
        let body_top = padding + caption.bottom + gap + heading.bottom + gap;
        card.body_rect = RECT {
            left: padding,
            top: body_top,
            right: width - padding,
            bottom: body_top + body_visible,
        };
        card.body_height = body.bottom;
        card.scroll = 0;
        // Buttons right-aligned, in order, wrapping is not needed for the fixed labels.
        let top = height - padding - button_height;
        let mut right = width - padding;
        let mut rects = vec![RECT::default(); widths.len()];
        for (index, button_width) in widths.iter().enumerate().rev() {
            rects[index] = RECT {
                left: right - button_width,
                top,
                right,
                bottom: top + button_height,
            };
            right -= button_width + gap;
        }
        card.button_rects = rects;
        let margin = scale(MARGIN, dpi);
        let (x, y) = (work.right - width - margin, work.bottom - height - margin);
        card.screen_rect = RECT {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        };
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
            InvalidateRect(window, std::ptr::null(), 1);
        }
    }
}

fn paint(window: HWND) {
    // SAFETY: PAINTSTRUCT is plain data; all-zero is a valid value.
    let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    // SAFETY: WM_PAINT for this window; EndPaint below.
    let dc = unsafe { BeginPaint(window, &mut paint) };
    with_ui(|ui| {
        let (Some(fonts), Some(card)) = (ui.fonts.as_ref(), ui.card.as_ref()) else {
            return;
        };
        let dpi = fonts.dpi;
        let padding = scale(PADDING, dpi);
        let gap = scale(GAP, dpi);
        let mut client = RECT::default();
        // SAFETY: drawing on the DC from BeginPaint with objects created and deleted here.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut client);
            let background = CreateSolidBrush(BACKGROUND);
            FillRect(dc, &client, background);
            DeleteObject(background as HGDIOBJ);
            SetBkMode(dc, TRANSPARENT as i32);
            let previous = SelectObject(dc, fonts.normal as HGDIOBJ);

            let width = client.right - 2 * padding;
            let mut caption = RECT {
                left: padding,
                top: padding,
                right: padding + width,
                bottom: padding,
            };
            let caption_text = wide("Semwright approval");
            DrawTextW(
                dc,
                caption_text.as_ptr(),
                -1,
                &mut caption,
                DT_SINGLELINE | DT_CALCRECT,
            );
            caption.right = padding + width;
            SetTextColor(dc, MUTED);
            DrawTextW(
                dc,
                caption_text.as_ptr(),
                -1,
                &mut caption,
                DT_SINGLELINE | DT_LEFT,
            );
            if card.waiting > 0 {
                let waiting = wide(&format!("{} more waiting", card.waiting));
                DrawTextW(
                    dc,
                    waiting.as_ptr(),
                    -1,
                    &mut caption,
                    DT_SINGLELINE | DT_RIGHT,
                );
            }

            SelectObject(dc, fonts.bold as HGDIOBJ);
            SetTextColor(dc, TEXT);
            let mut heading = RECT {
                left: padding,
                top: caption.bottom + gap,
                right: padding + width,
                bottom: card.body_rect.top - gap,
            };
            DrawTextW(
                dc,
                card.heading.as_ptr(),
                -1,
                &mut heading,
                DT_WORDBREAK | DT_NOPREFIX,
            );

            SelectObject(dc, fonts.normal as HGDIOBJ);
            let clip = card.body_rect;
            let mut body = RECT {
                left: clip.left,
                top: clip.top - card.scroll,
                right: clip.right,
                bottom: clip.top - card.scroll + card.body_height,
            };
            let region = windows_sys::Win32::Graphics::Gdi::CreateRectRgn(
                clip.left,
                clip.top,
                clip.right,
                clip.bottom,
            );
            windows_sys::Win32::Graphics::Gdi::SelectClipRgn(dc, region);
            DrawTextW(
                dc,
                card.body.as_ptr(),
                -1,
                &mut body,
                DT_WORDBREAK | DT_NOPREFIX,
            );
            windows_sys::Win32::Graphics::Gdi::SelectClipRgn(dc, std::ptr::null_mut());
            DeleteObject(region as HGDIOBJ);
            if card.body_height > clip.bottom - clip.top {
                SetTextColor(dc, MUTED);
                let mut hint = RECT {
                    left: padding,
                    top: clip.bottom,
                    right: padding + width,
                    bottom: clip.bottom + 2 * gap,
                };
                let more = wide("Scroll for more");
                DrawTextW(
                    dc,
                    more.as_ptr(),
                    -1,
                    &mut hint,
                    DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS,
                );
                SetTextColor(dc, TEXT);
            }

            let fill = CreateSolidBrush(BUTTON_FILL);
            let edge = CreatePen(PS_SOLID, 1, BUTTON_EDGE);
            let previous_brush = SelectObject(dc, fill as HGDIOBJ);
            let previous_pen = SelectObject(dc, edge as HGDIOBJ);
            let corner = scale(6, dpi);
            for (rect, label) in card.button_rects.iter().zip(&card.buttons) {
                RoundRect(
                    dc,
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom,
                    corner,
                    corner,
                );
                let mut text = *rect;
                DrawTextW(
                    dc,
                    label.as_ptr(),
                    -1,
                    &mut text,
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_CENTER,
                );
            }
            SelectObject(dc, previous_brush);
            SelectObject(dc, previous_pen);
            DeleteObject(fill as HGDIOBJ);
            DeleteObject(edge as HGDIOBJ);
            SelectObject(dc, previous);
        }
    });
    // SAFETY: pairs with BeginPaint above.
    unsafe { EndPaint(window, &paint) };
}

fn point_from(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam & 0xffff) as i16 as i32,
        y: ((lparam >> 16) & 0xffff) as i16 as i32,
    }
}

fn contains(rect: &RECT, point: POINT) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

fn button_at(card: &Card, point: POINT) -> Option<usize> {
    card.button_rects
        .iter()
        .position(|rect| contains(rect, point))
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
        WM_LBUTTONDOWN => {
            let point = point_from(lparam);
            with_ui(|ui| {
                let real = real_click(ui.last_down.take(), Over::Card);
                if let Some(card) = ui.card.as_mut() {
                    card.pressed = if real { button_at(card, point) } else { None };
                }
            });
            return 0;
        }
        WM_LBUTTONUP => {
            let point = point_from(lparam);
            let pressed = with_ui(|ui| {
                let real = real_click(ui.last_up.take(), Over::Card);
                let card = ui.card.as_mut()?;
                let pressed = card.pressed.take()?;
                (real && button_at(card, point) == Some(pressed)).then_some((card.id, pressed))
            })
            .flatten();
            if let Some((card, button)) = pressed {
                emit(DesktopEvent::Pressed { card, button });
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
        WM_DPICHANGED => {
            place_card();
            return 0;
        }
        _ => {}
    }
    // SAFETY: default handling for this window's messages.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn show_menu(host: HWND) {
    let Some(paused) = with_ui(|ui| ui.paused) else {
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
        let stop = format!("Stop all agent work\t{STOP_SHORTCUT}");
        AppendMenuW(menu, MF_STRING, MENU_STOP, wide(&stop).as_ptr());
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
        tray(NIM_ADD, None);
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
                if over != Over::Elsewhere
                    || on_card(ui, info.pt)
                    || panel::on_panel(ui, info.pt)
                    || own_window(ui, target)
                {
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

    #[test]
    fn only_a_recent_person_click_on_the_card_counts() {
        let now = Instant::now();
        let click = |at, injected, over| Some(HookClick { at, injected, over });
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
    fn client_points_keep_their_sign() {
        let lparam = ((-5i16 as u16 as isize) << 16) | 12_isize;
        let point = point_from(lparam);
        assert_eq!((point.x, point.y), (12, -5));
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
    fn layout_scales_with_dpi() {
        assert_eq!(scale(CARD_WIDTH, 96), CARD_WIDTH);
        assert_eq!(scale(CARD_WIDTH, 144), CARD_WIDTH * 3 / 2);
    }
}
