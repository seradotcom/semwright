//! A modal, broker-owned question on the interactive desktop. The answer never crosses IPC.
use semwright_types::{Error, ErrorCode, Result};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    UI::{
        Controls::{
            TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TD_WARNING_ICON, TDF_ALLOW_DIALOG_CANCELLATION,
            TDF_CALLBACK_TIMER, TDM_CLICK_BUTTON, TDN_CREATED, TDN_TIMER,
        },
        WindowsAndMessaging::{
            FLASHW_ALL, FLASHW_TIMERNOFG, FLASHWINFO, FlashWindowEx, HWND_TOPMOST, IDCANCEL,
            SW_SHOWNORMAL, SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetForegroundWindow, SetWindowPos,
            ShowWindow,
        },
    },
};
use windows_sys::core::{BOOL, HRESULT};

/// `TaskDialogIndirect` exists only in Common Controls 6. It is resolved at run time so a
/// binary without that activation context reports Unavailable instead of failing to load.
type TaskDialogIndirect =
    unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut BOOL) -> HRESULT;

/// How a question on the desktop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopAnswer {
    /// The index of the button the person pressed.
    Pressed(usize),
    /// The person closed the window or pressed Escape.
    Closed,
    /// Nobody answered before the timeout.
    Expired,
}

/// How a question ended when no button reported a choice.
const ENDED_BY_USER: u8 = 0;
const ENDED_BY_TIMEOUT: u8 = 1;
const ENDED_BY_CANCELLATION: u8 = 2;

struct Watch<'a> {
    cancelled: &'a AtomicBool,
    timeout_ms: usize,
    ended: AtomicU8,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn callback(
    hwnd: HWND,
    notification: u32,
    elapsed_ms: WPARAM,
    _: LPARAM,
    data: isize,
) -> HRESULT {
    // SAFETY: `data` is the address of the `Watch` that outlives the modal TaskDialogIndirect call.
    let watch = unsafe { &*(data as *const Watch<'_>) };
    if notification == TDN_CREATED as u32 {
        // A broker started by an MCP client has no window of its own; keep the question visible.
        // A launcher that started the broker hidden (SW_HIDE in its startup info) would otherwise
        // hide this first window too, leaving a question nobody can see until it times out.
        // SAFETY: `hwnd` is the live dialog window passed to this notification.
        unsafe {
            ShowWindow(hwnd, SW_SHOWNORMAL);
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            SetForegroundWindow(hwnd);
            // Windows often refuses foreground activation to a background process, so the
            // question can sit behind the window the person is using. The taskbar button
            // flashes until the window comes to the front, pointing them to it anyway.
            let flash = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd,
                dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
                uCount: 0,
                dwTimeout: 0,
            };
            FlashWindowEx(&flash);
        }
    } else if notification == TDN_TIMER as u32 {
        let ended = if watch.cancelled.load(Ordering::Acquire) {
            Some(ENDED_BY_CANCELLATION)
        } else if elapsed_ms >= watch.timeout_ms {
            Some(ENDED_BY_TIMEOUT)
        } else {
            None
        };
        if let Some(ended) = ended {
            watch.ended.store(ended, Ordering::Release);
            // SAFETY: `hwnd` is the live dialog window; clicking Cancel closes it on this thread.
            unsafe { SendMessageW(hwnd, TDM_CLICK_BUTTON as u32, IDCANCEL as WPARAM, 0) };
        }
    }
    0
}

/// Ask one question with custom buttons. Blocks the calling thread; run it on a blocking
/// worker. A timeout closes the window and reports `Expired`; cancellation closes it and
/// returns an error.
pub fn ask(
    title: &str,
    heading: &str,
    body: &str,
    buttons: &[&str],
    default_button: usize,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<DesktopAnswer> {
    // SAFETY: the name is a NUL-terminated literal; only System32 is searched, so a planted
    // comctl32.dll beside the executable is never loaded. Side-by-side redirection still applies.
    let module = unsafe {
        LoadLibraryExW(
            wide("comctl32.dll").as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(unavailable());
    }
    // SAFETY: `module` is a loaded library and the symbol name is NUL-terminated.
    let Some(address) = (unsafe { GetProcAddress(module, c"TaskDialogIndirect".as_ptr().cast()) })
    else {
        return Err(unavailable());
    };
    // SAFETY: the documented signature of TaskDialogIndirect in Common Controls 6.
    let task_dialog = unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, TaskDialogIndirect>(address)
    };

    let title = wide(title);
    let heading = wide(heading);
    let body = wide(body);
    let labels: Vec<Vec<u16>> = buttons.iter().map(|label| wide(label)).collect();
    // Button IDs start above the common-button range so they cannot alias IDCANCEL.
    const FIRST_ID: i32 = 100;
    let specs: Vec<TASKDIALOG_BUTTON> = labels
        .iter()
        .zip(FIRST_ID..)
        .map(|(label, id)| TASKDIALOG_BUTTON {
            nButtonID: id,
            pszButtonText: label.as_ptr(),
        })
        .collect();
    let watch = Watch {
        cancelled,
        timeout_ms: usize::try_from(timeout.as_millis()).unwrap_or(usize::MAX),
        ended: AtomicU8::new(ENDED_BY_USER),
    };
    let mut config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER,
        pszWindowTitle: title.as_ptr(),
        pszMainInstruction: heading.as_ptr(),
        pszContent: body.as_ptr(),
        cButtons: specs.len() as u32,
        pButtons: specs.as_ptr(),
        nDefaultButton: FIRST_ID + default_button as i32,
        pfCallback: Some(callback),
        lpCallbackData: &watch as *const Watch<'_> as isize,
        ..Default::default()
    };
    config.Anonymous1.pszMainIcon = TD_WARNING_ICON;
    let mut pressed = 0i32;
    // SAFETY: every pointer in `config` refers to buffers and `watch` that live until return.
    let status = unsafe {
        task_dialog(
            &config,
            &mut pressed,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if status < 0 {
        return Err(Error::new(
            ErrorCode::ConsentRequired,
            "The approval window could not be shown on this desktop",
        ));
    }
    match watch.ended.load(Ordering::Acquire) {
        ENDED_BY_TIMEOUT => return Ok(DesktopAnswer::Expired),
        ENDED_BY_CANCELLATION => {
            return Err(Error::new(
                ErrorCode::Cancelled,
                "Approval request cancelled before dispatch",
            ));
        }
        _ => {}
    }
    let index = pressed - FIRST_ID;
    Ok(usize::try_from(index)
        .ok()
        .filter(|index| *index < buttons.len())
        .map_or(DesktopAnswer::Closed, DesktopAnswer::Pressed))
}

fn unavailable() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "The approval window needs Windows Common Controls 6, which this binary could not load",
    )
}
