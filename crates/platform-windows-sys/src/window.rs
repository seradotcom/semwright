use semwright_types::{AppIdentity, Error, ErrorCode, Result};
use serde_json::{Value, json};
use std::path::PathBuf;
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FILETIME, HWND, LPARAM, RECT, WPARAM},
        System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextW,
            GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos, WM_CLOSE,
        },
    },
    core::{BOOL, PWSTR},
};

#[derive(Clone, Debug)]
pub struct NativeWindow {
    pub hwnd: HWND,
    pub pid: u32,
    pub title: String,
    pub image: Option<PathBuf>,
    pub rect: RECT,
}

unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
    let windows = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
    windows.push(hwnd);
    BOOL(1)
}

fn title(hwnd: HWND) -> String {
    let mut buf = vec![0u16; 8192];
    // SAFETY: HWND came from EnumWindows; the writable buffer is bounded and ephemeral.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

/// Full path of a process's executable image, if the process can be queried.
pub fn process_image(pid: u32) -> Option<PathBuf> {
    image(pid)
}

fn image(pid: u32) -> Option<PathBuf> {
    // SAFETY: requested access is query-only and no handle inheritance is enabled.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
    let value = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()
    .map(|_| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])));
    // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
    unsafe {
        let _ = CloseHandle(handle);
    }
    value
}

pub fn process_creation_time(pid: u32) -> Result<u64> {
    // SAFETY: query-only process handle, explicitly closed below.
    let handle =
        // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map_err(|error| {
            // Protected system processes (csrss.exe owns the UIA desktop root) refuse even a
            // limited query handle to a normal user. That is not a vanished process.
            if error.code() == ERROR_ACCESS_DENIED.to_hresult() {
                Error::new(
                    ErrorCode::PermissionDenied,
                    "Windows process is protected and cannot be queried",
                )
            } else {
                Error::new(
                    ErrorCode::StaleReference,
                    "Windows process no longer exists",
                )
            }
        })?;
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let result =
        // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
        unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
    unsafe {
        let _ = CloseHandle(handle);
    }
    result.map_err(|_| {
        Error::new(
            ErrorCode::StaleReference,
            "Windows process generation could not be read",
        )
    })?;
    Ok(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
}

/// The running app behind a process id: executable, package (for packaged apps), process id
/// and start time. `StaleReference` if the process is gone, `PermissionDenied` if it refuses a
/// query handle (protected system processes).
pub fn app_identity(pid: u32) -> Result<AppIdentity> {
    let started = process_creation_time(pid)?;
    let executable = image(pid)
        .ok_or_else(|| {
            Error::new(
                ErrorCode::StaleReference,
                "Windows process image unavailable",
            )
        })?
        .to_string_lossy()
        .into_owned();
    let package = package_family_name(pid);
    // The image and package were read after the start time: if the process exited and its id
    // was reused in between, the start time no longer matches and the identity is refused.
    if process_creation_time(pid)? != started {
        return Err(Error::new(
            ErrorCode::StaleReference,
            "Windows process changed while it was identified",
        ));
    }
    Ok(AppIdentity {
        executable,
        package,
        pid,
        started,
    })
}

/// The package family name of a packaged (UWP/MSIX) process; `None` for unpackaged processes.
fn package_family_name(pid: u32) -> Option<String> {
    use windows::Win32::{
        Foundation::ERROR_SUCCESS, Storage::Packaging::Appx::GetPackageFamilyName,
    };
    // SAFETY: requested access is query-only and no handle inheritance is enabled.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // PACKAGE_FAMILY_NAME_MAX_LENGTH is 64 characters plus the terminator; leave headroom.
    let mut buf = vec![0u16; 256];
    let mut len = buf.len() as u32;
    // SAFETY: the process handle is live and the output buffer holds `len` UTF-16 units.
    let status = unsafe { GetPackageFamilyName(handle, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    // SAFETY: the handle was opened above and is closed exactly once.
    unsafe {
        let _ = CloseHandle(handle);
    }
    if status != ERROR_SUCCESS || len == 0 {
        // APPMODEL_ERROR_NO_PACKAGE: an ordinary, unpackaged process.
        return None;
    }
    // `len` includes the terminating null.
    let end = (len as usize).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..end])).filter(|name| !name.is_empty())
}

pub fn enumerate() -> Result<Vec<NativeWindow>> {
    let mut handles = Vec::new();
    // SAFETY: callback only appends HWND values to the live vector referenced by LPARAM.
    unsafe {
        EnumWindows(
            Some(collect),
            LPARAM((&mut handles as *mut Vec<HWND>) as isize),
        )
    }
    .map_err(|_| Error::new(ErrorCode::BackendFailed, "EnumWindows failed"))?;
    let mut out = Vec::with_capacity(handles.len());
    for hwnd in handles {
        let mut pid = 0u32;
        // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == 0 {
            continue;
        }
        let mut rect = RECT::default();
        // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            continue;
        }
        out.push(NativeWindow {
            hwnd,
            pid,
            title: title(hwnd),
            image: image(pid),
            rect,
        });
    }
    Ok(out)
}

pub fn foreground() -> Option<HWND> {
    // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() { None } else { Some(hwnd) }
}

pub fn focus(hwnd: HWND) -> Result<()> {
    // Windows intentionally restricts foreground activation. Do not use AttachThreadInput hacks.
    // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
    if !unsafe { SetForegroundWindow(hwnd) }.as_bool() {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Windows denied foreground activation",
        ));
    }
    Ok(())
}

pub fn move_window(hwnd: HWND, x: i32, y: i32) -> Result<()> {
    // SAFETY: the HWND has been revalidated by the platform backend for this synchronous call.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
        )
    }
    .map_err(|_| Error::new(ErrorCode::BackendFailed, "Window move failed"))
}

pub fn resize_window(hwnd: HWND, width: i32, height: i32) -> Result<()> {
    if width <= 0 || height <= 0 {
        return Err(Error::invalid("Window size must be positive"));
    }
    // SAFETY: the HWND has been revalidated by the platform backend for this synchronous call.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE,
        )
    }
    .map_err(|_| Error::new(ErrorCode::BackendFailed, "Window resize failed"))
}

pub fn close(hwnd: HWND) -> Result<()> {
    // SAFETY: the HWND/process handle and output storage come from the synchronous Win32 enumeration/query path and remain valid for this call.
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }
        .map_err(|_| Error::new(ErrorCode::BackendFailed, "WM_CLOSE could not be posted"))
}

pub fn to_json(w: &NativeWindow) -> Value {
    json!({
        "pid": w.pid,
        "title": w.title,
        "image": w.image,
        "bounds": { "x": w.rect.left, "y": w.rect.top,
                    "width": w.rect.right - w.rect.left, "height": w.rect.bottom - w.rect.top }
    })
}

/// Runs the current thread per-monitor DPI aware (v2) until dropped, so window bounds, cursor
/// positions and hit tests use physical pixels on every monitor. The previous context is
/// restored on drop; the broker process itself keeps its own awareness.
pub struct PhysicalPixelScope(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT);

impl PhysicalPixelScope {
    pub fn enter() -> Self {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        // SAFETY: changes only this thread's awareness; the previous value is restored on drop.
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PhysicalPixelScope {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: restores the context returned by SetThreadDpiAwarenessContext on this thread.
            unsafe {
                windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

/// Visible window frame in physical virtual-desktop pixels (DWM extended frame bounds, which
/// excludes the invisible resize border and matches what Windows.Graphics.Capture returns).
/// Call inside a [`PhysicalPixelScope`].
pub fn frame_bounds(hwnd: HWND) -> Result<crate::geometry::Rect> {
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    let mut rect = RECT::default();
    // SAFETY: rect is a properly sized RECT owned by this frame; hwnd was revalidated by caller.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if dwm.is_err() {
        // SAFETY: as above; GetWindowRect is the documented fallback without DWM composition.
        unsafe { GetWindowRect(hwnd, &mut rect) }
            .map_err(|_| Error::new(ErrorCode::StaleReference, "Window bounds unavailable"))?;
    }
    crate::geometry::Rect::from_edges(rect.left, rect.top, rect.right, rect.bottom)
}

/// Whole virtual desktop (every monitor) in physical pixels. Call inside a
/// [`PhysicalPixelScope`].
pub fn virtual_desktop() -> Result<crate::geometry::Rect> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    // SAFETY: GetSystemMetrics has no preconditions.
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    crate::geometry::Rect::from_edges(x, y, x.saturating_add(w), y.saturating_add(h))
}

/// DPI scale of the monitor the window is on (1.0 = 96 DPI).
/// True when the window is minimized. Windows.Graphics.Capture delivers no frame for a
/// minimized window, so callers refuse it instead of waiting for one.
pub fn is_minimized(hwnd: HWND) -> bool {
    // SAFETY: IsIconic only reads window state; an invalid handle returns false.
    unsafe { IsIconic(hwnd) }.as_bool()
}

pub fn dpi_scale(hwnd: HWND) -> f64 {
    // SAFETY: GetDpiForWindow returns 0 for an invalid window and has no other effects.
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
    if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }
}

/// True when the top-level window under a physical point is `hwnd` itself, so a click there
/// cannot land on another application that overlaps it. Call inside a [`PhysicalPixelScope`].
pub fn owns_point(hwnd: HWND, x: i32, y: i32) -> bool {
    use windows::Win32::{
        Foundation::POINT,
        UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint},
    };
    // SAFETY: WindowFromPoint and GetAncestor only read window manager state.
    let hit = unsafe { WindowFromPoint(POINT { x, y }) };
    if hit.0.is_null() {
        return false;
    }
    // SAFETY: as above.
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    root == hwnd || hit == hwnd
}

#[cfg(test)]
mod app_identity_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn the_current_process_is_identified_by_its_executable_and_start_time() {
        let pid = std::process::id();
        let identity = app_identity(pid).unwrap();
        let exe = std::env::current_exe().unwrap();
        let name = |path: &std::path::Path| {
            path.file_name()
                .map(|name| name.to_string_lossy().to_lowercase())
        };
        assert_eq!(name(Path::new(&identity.executable)), name(&exe));
        assert_eq!(identity.pid, pid);
        assert!(identity.package.is_none());
        assert!(identity.same_process(&app_identity(pid).unwrap()));
    }

    #[test]
    fn a_process_that_does_not_exist_has_no_identity() {
        // Process ids are multiples of four; this one is never handed out.
        assert!(app_identity(u32::MAX - 2).is_err());
    }
}
