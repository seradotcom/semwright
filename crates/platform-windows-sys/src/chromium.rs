//! Chromium and Electron windows (Chrome, Edge, Figma desktop, VS Code, Slack, ...) build
//! their web accessibility tree only once they believe an assistive technology is
//! reading them. Until then UI Automation sees a frame with an empty document.
//!
//! This module sends the same requests a screen reader sends to the renderer host
//! window (`Chrome_RenderWidgetHostHWND`): the MSAA client-object request and a name
//! query on it. The UIA side of the handshake lives in the UIA actor. Nothing here
//! changes system-wide settings such as SPI_SETSCREENREADER.
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::Variant::VARIANT,
        UI::{
            Accessibility::{AccessibleObjectFromWindow, IAccessible},
            WindowsAndMessaging::{
                EnumChildWindows, GetClassNameW, OBJID_CLIENT, SMTO_ABORTIFHUNG,
                SendMessageTimeoutW, WM_GETOBJECT,
            },
        },
    },
    core::{BOOL, Interface},
};

/// Class of the window that hosts a Chromium renderer's accessibility root.
const RENDER_HOST_CLASS: &str = "Chrome_RenderWidgetHostHWND";
/// Prefix of Chromium top-level and frame window classes (`Chrome_WidgetWin_0/1`).
const WIDGET_CLASS_PREFIX: &str = "Chrome_WidgetWin_";
const MAX_RENDER_HOSTS: usize = 32;

fn class_name(hwnd: HWND) -> String {
    let mut buffer = [0u16; 256];
    // SAFETY: HWND is only used for a read-only query; the buffer is bounded and local.
    let length = unsafe { GetClassNameW(hwnd, &mut buffer) };
    if length <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buffer[..length as usize])
    }
}

/// Whether a top-level window belongs to a Chromium-based application.
pub fn is_chromium_window(hwnd: HWND) -> bool {
    class_name(hwnd).starts_with(WIDGET_CLASS_PREFIX)
}

/// Whether a top-level window is drawn by a web engine (Chromium or Gecko), so what it shows can
/// come from any origin.
pub fn is_web_window(hwnd: HWND) -> bool {
    is_chromium_window(hwnd) || class_name(hwnd).starts_with("Mozilla")
}

unsafe extern "system" fn collect_render_host(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the &mut Vec passed by render_hosts for this synchronous enumeration.
    let hosts = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    if class_name(hwnd) == RENDER_HOST_CLASS {
        hosts.push(hwnd);
    }
    BOOL::from(hosts.len() < MAX_RENDER_HOSTS)
}

/// The renderer host windows under a top-level Chromium window (one per visible page or
/// webview; Electron apps usually have one).
pub fn render_hosts(top: HWND) -> Vec<HWND> {
    let mut hosts: Vec<HWND> = Vec::new();
    // SAFETY: EnumChildWindows calls back synchronously; the Vec outlives the call.
    unsafe {
        let _ = EnumChildWindows(
            Some(top),
            Some(collect_render_host),
            LPARAM(&mut hosts as *mut Vec<HWND> as isize),
        );
    }
    hosts
}

/// Ask a renderer host for its MSAA client object and read its name, as screen readers
/// do. Best effort: a hung or non-Chromium window simply yields no tree.
pub fn request_msaa_tree(host: HWND) {
    let mut result = 0usize;
    // SAFETY: WM_GETOBJECT with an object id carries no pointers; the timeout and
    // SMTO_ABORTIFHUNG keep a hung renderer from blocking the UIA actor thread.
    unsafe {
        let _ = SendMessageTimeoutW(
            host,
            WM_GETOBJECT,
            WPARAM(0),
            LPARAM(OBJID_CLIENT.0 as isize),
            SMTO_ABORTIFHUNG,
            250,
            Some(&mut result),
        );
    }
    let mut raw = std::ptr::null_mut();
    // SAFETY: requests IAccessible for the client object; on success `raw` owns one
    // reference that IAccessible::from_raw takes over and releases on drop.
    let accessible = unsafe {
        AccessibleObjectFromWindow(host, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut raw)
            .ok()
            .filter(|_| !raw.is_null())
            .map(|_| IAccessible::from_raw(raw))
    };
    if let Some(accessible) = accessible {
        // CHILDID_SELF is VT_I4 0: no owned memory crosses the call.
        let child_self = VARIANT::from(0i32);
        // SAFETY: valid interface and a by-value VT_I4 argument; the BSTR is dropped here.
        let _ = unsafe { accessible.get_accName(&child_self) };
    }
}
