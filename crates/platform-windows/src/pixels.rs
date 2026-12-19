//! Last-resort pixel route: capture an approved window for the agent and click or drag at a
//! point inside it.
//!
//! Semantic routes (drivers, UI Automation) stay preferred. These commands exist for surfaces
//! that expose nothing else, and every call is still bound to a revalidated window reference,
//! policy, approval and audit. Captures double as evidence: the PNG is hashed, and clicks can
//! cite the capture they were aimed from.
use semwright_backend_api::Context;
use semwright_platform_windows_sys::{
    capture,
    geometry::{self, CaptureMapping, Rect},
    input, window,
};
use semwright_types::{Error, ErrorCode, NativeTarget, Result};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::HWND;

/// How long a capture's PNG stays on disk.
pub const IMAGE_TTL: Duration = Duration::from_secs(120);
/// How long a capture id can still aim clicks.
const MAPPING_TTL: Duration = Duration::from_secs(600);
/// Captures remembered per broker at once; the oldest is forgotten first.
const MAX_CAPTURES: usize = 64;
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_DRAG_STEPS: u64 = 120;
const DEFAULT_DRAG_STEPS: u32 = 16;

#[derive(Clone, Debug)]
pub struct StoredCapture {
    pub session: String,
    pub window: String,
    pub mapping: CaptureMapping,
    pub path: PathBuf,
    pub sha256: String,
    created: Instant,
}

/// Session-scoped capture ids (`cap:<32 hex>`) and what they map to.
#[derive(Default)]
pub struct CaptureStore(Mutex<BTreeMap<String, StoredCapture>>);

impl CaptureStore {
    fn insert(&self, capture: StoredCapture) -> Result<String> {
        let id = format!("cap:{}", uuid::Uuid::new_v4().simple());
        let mut map = self
            .0
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Capture store lock poisoned"))?;
        map.retain(|_, c| c.created.elapsed() < MAPPING_TTL);
        while map.len() >= MAX_CAPTURES {
            let oldest = map
                .iter()
                .min_by_key(|(_, c)| c.created)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => map.remove(&k),
                None => break,
            };
        }
        map.insert(id.clone(), capture);
        Ok(id)
    }

    /// Look up a capture taken in this session. Other threads (for example OCR) use this to
    /// read the exact image the agent saw; the PNG may already have expired from disk.
    pub fn get(&self, session: &str, id: &str) -> Result<StoredCapture> {
        let map = self
            .0
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Capture store lock poisoned"))?;
        map.get(id)
            .filter(|c| c.session == session && c.created.elapsed() < MAPPING_TTL)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::StaleReference,
                    "Unknown or expired capture; take a fresh screen.capture_window",
                )
            })
    }
}

fn hwnd_of(raw: isize) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

/// `screen.capture_window`: one frame of the referenced window, no picker, returned as a
/// private PNG reduced to `max_edge`.
pub async fn capture_window(
    store: &CaptureStore,
    artifacts: &Path,
    ctx: &Context,
    target: &NativeTarget,
    raw: isize,
    args: &Value,
) -> Result<Value> {
    let max_edge = geometry::image_edge(args.get("max_edge").and_then(Value::as_u64))?;
    let include_image = args
        .get("include_image")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let cancellation = ctx.cancellation.clone();
    let root = artifacts.to_path_buf();
    let (saved, frame_bounds, dpi_scale) = tokio::task::spawn_blocking(move || {
        let _physical = window::PhysicalPixelScope::enter();
        if window::is_minimized(hwnd_of(raw)) {
            return Err(Error::new(
                ErrorCode::Unavailable,
                "The window is minimized and has no frame to capture; restore it first",
            ));
        }
        let frame_bounds = window::frame_bounds(hwnd_of(raw))?;
        let dpi_scale = window::dpi_scale(hwnd_of(raw));
        let frame = capture::capture_window_bgra(hwnd_of(raw), CAPTURE_TIMEOUT, move || {
            cancellation.is_cancelled()
        })?;
        let saved = capture::save_window_capture(&root, &frame, max_edge)?;
        Ok::<_, Error>((saved, frame_bounds, dpi_scale))
    })
    .await
    .map_err(|_| {
        Error::new(
            ErrorCode::BackendFailed,
            "Windows capture worker terminated unexpectedly",
        )
    })??;
    if let Err(error) = ctx.check_cancelled() {
        let _ = tokio::fs::remove_file(&saved.artifact.path).await;
        return Err(error);
    }
    let cleanup = saved.artifact.path.clone();
    tokio::spawn(async move {
        tokio::time::sleep(IMAGE_TTL).await;
        let _ = tokio::fs::remove_file(cleanup).await;
    });
    let mapping = CaptureMapping {
        window_width: saved.source_width,
        window_height: saved.source_height,
        image_width: saved.artifact.width,
        image_height: saved.artifact.height,
    };
    let id = store.insert(StoredCapture {
        session: ctx.session.clone(),
        window: target.identity.clone(),
        mapping,
        path: saved.artifact.path.clone(),
        sha256: saved.sha256.clone(),
        created: Instant::now(),
    })?;
    Ok(json!({
        "capture": id,
        "path": saved.artifact.path,
        "mime_type": "image/png",
        "bytes": saved.artifact.bytes,
        "sha256": saved.sha256,
        "width": saved.artifact.width,
        "height": saved.artifact.height,
        "window_width": saved.source_width,
        "window_height": saved.source_height,
        "image_scale": mapping.image_scale(),
        "origin": {"x": frame_bounds.x, "y": frame_bounds.y},
        "dpi_scale": dpi_scale,
        "coordinate_space": "window_frame_pixels",
        "include_image": include_image,
        "expires_in_seconds": IMAGE_TTL.as_secs(),
        "warning": "The window capture may contain sensitive content; image bytes are never audited, only their hash"
    }))
}

/// A point named by the agent, resolved to window frame pixels.
fn window_point(
    store: &CaptureStore,
    ctx: &Context,
    target: &NativeTarget,
    capture: Option<&str>,
    point: &Value,
    frame: Rect,
) -> Result<(i32, i32)> {
    let x = point
        .get("x")
        .and_then(Value::as_f64)
        .ok_or_else(|| Error::invalid("x required"))?;
    let y = point
        .get("y")
        .and_then(Value::as_f64)
        .ok_or_else(|| Error::invalid("y required"))?;
    match capture {
        Some(id) => {
            let stored = store.get(&ctx.session, id)?;
            if stored.window != target.identity {
                return Err(Error::invalid(
                    "The capture was taken from a different window than ref",
                ));
            }
            if frame.width as u32 != stored.mapping.window_width
                || frame.height as u32 != stored.mapping.window_height
            {
                return Err(Error::new(
                    ErrorCode::StaleReference,
                    "The window was resized since the capture; take a fresh capture",
                ));
            }
            stored.mapping.image_to_window(x, y)
        }
        None => {
            if !x.is_finite() || !y.is_finite() || x.fract() != 0.0 || y.fract() != 0.0 {
                return Err(Error::invalid(
                    "Without a capture, x and y are whole window frame pixels",
                ));
            }
            if x < 0.0 || y < 0.0 || x >= f64::from(frame.width) || y >= f64::from(frame.height) {
                return Err(Error::invalid("Point lies outside the target window"));
            }
            Ok((x as i32, y as i32))
        }
    }
}

/// `restore_cursor`: put the person's cursor back after the click or drag.
fn restore_requested(args: &Value) -> Result<bool> {
    match args.get("restore_cursor") {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(Error::invalid("restore_cursor must be a boolean")),
    }
}

fn button(args: &Value) -> Result<String> {
    let b = args.get("button").and_then(Value::as_str).unwrap_or("left");
    match b {
        "left" | "middle" | "right" => Ok(b.to_owned()),
        _ => Err(Error::invalid("Unsupported mouse button")),
    }
}

/// Resolve a window point to the screen, refusing points another window covers.
fn screen_point(hwnd: HWND, frame: Rect, desktop: Rect, point: (i32, i32)) -> Result<(i32, i32)> {
    let screen = geometry::window_point_to_screen(frame, desktop, point.0, point.1)?;
    if !window::owns_point(hwnd, screen.0, screen.1) {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Another window covers this point; bring the target to the front and capture again",
        ));
    }
    Ok(screen)
}

/// `pointer.click_at`: click or double click at a point inside the referenced window.
pub async fn click_at(
    store: &CaptureStore,
    ctx: &Context,
    target: &NativeTarget,
    raw: isize,
    args: &Value,
) -> Result<Value> {
    let button = button(args)?;
    let count = match args.get("count").and_then(Value::as_u64).unwrap_or(1) {
        c @ 1..=2 => c as u8,
        _ => return Err(Error::invalid("count must be 1 or 2")),
    };
    let capture = args
        .get("capture")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let restore = restore_requested(args)?;
    let point = json!({"x": args.get("x"), "y": args.get("y")});
    let resolved = {
        let _physical = window::PhysicalPixelScope::enter();
        let frame = window::frame_bounds(hwnd_of(raw))?;
        let desktop = window::virtual_desktop()?;
        let local = window_point(store, ctx, target, capture.as_deref(), &point, frame)?;
        let screen = screen_point(hwnd_of(raw), frame, desktop, local)?;
        (local, screen)
    };
    ctx.check_cancelled()?;
    let ((wx, wy), (sx, sy)) = resolved;
    let b = button.clone();
    let restored = tokio::task::spawn_blocking(move || {
        let _physical = window::PhysicalPixelScope::enter();
        // Re-check right before input: the window may have moved since we resolved the point.
        let frame = window::frame_bounds(hwnd_of(raw))?;
        if (frame.x + wx, frame.y + wy) != (sx, sy) || !window::owns_point(hwnd_of(raw), sx, sy) {
            return Err(Error::new(
                ErrorCode::Conflict,
                "The window moved or was covered before the click; capture again",
            ));
        }
        let saved = restore.then(input::cursor_position).transpose()?;
        input::place_cursor(sx, sy)?;
        input::click_count(&b, count)?;
        // The input was sent: a failed restore must not turn it into an error the agent
        // would retry.
        Ok(saved.is_some_and(|saved| input::restore_cursor(saved, (sx, sy)).unwrap_or(false)))
    })
    .await
    .map_err(|_| Error::new(ErrorCode::BackendFailed, "Pointer worker terminated"))??;
    Ok(json!({
        "sent": true,
        "button": button,
        "count": count,
        "point": {"x": wx, "y": wy},
        "screen": {"x": sx, "y": sy},
        "capture": capture,
        "coordinate_space": "window_frame_pixels",
        "cursor_restored": restored,
        "delivery_verified": false
    }))
}

/// `pointer.drag`: press at one point inside the referenced window, move to another point
/// inside the same window, release.
pub async fn drag(
    store: &CaptureStore,
    ctx: &Context,
    target: &NativeTarget,
    raw: isize,
    args: &Value,
) -> Result<Value> {
    let button = button(args)?;
    let steps = match args.get("steps").and_then(Value::as_u64) {
        None => DEFAULT_DRAG_STEPS,
        Some(s) if (1..=MAX_DRAG_STEPS).contains(&s) => s as u32,
        Some(_) => return Err(Error::invalid("steps must be between 1 and 120")),
    };
    let capture = args
        .get("capture")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let restore = restore_requested(args)?;
    let from = args
        .get("from")
        .ok_or_else(|| Error::invalid("from required"))?;
    let to = args
        .get("to")
        .ok_or_else(|| Error::invalid("to required"))?;
    let (local_from, local_to, screen_from, screen_to) = {
        let _physical = window::PhysicalPixelScope::enter();
        let frame = window::frame_bounds(hwnd_of(raw))?;
        let desktop = window::virtual_desktop()?;
        let lf = window_point(store, ctx, target, capture.as_deref(), from, frame)?;
        let lt = window_point(store, ctx, target, capture.as_deref(), to, frame)?;
        let sf = screen_point(hwnd_of(raw), frame, desktop, lf)?;
        let st = screen_point(hwnd_of(raw), frame, desktop, lt)?;
        (lf, lt, sf, st)
    };
    ctx.check_cancelled()?;
    let b = button.clone();
    let restored = tokio::task::spawn_blocking(move || {
        let _physical = window::PhysicalPixelScope::enter();
        let frame = window::frame_bounds(hwnd_of(raw))?;
        if (frame.x + local_from.0, frame.y + local_from.1) != screen_from
            || !window::owns_point(hwnd_of(raw), screen_from.0, screen_from.1)
        {
            return Err(Error::new(
                ErrorCode::Conflict,
                "The window moved or was covered before the drag; capture again",
            ));
        }
        let saved = restore.then(input::cursor_position).transpose()?;
        input::place_cursor(screen_from.0, screen_from.1)?;
        let origin = (frame.x, frame.y);
        input::drag_through(
            &b,
            &geometry::drag_path(screen_from, screen_to, steps),
            || {
                // The release must land where the agent aimed: same window position, and the
                // end point still belongs to the target window.
                let now = window::frame_bounds(hwnd_of(raw))?;
                if (now.x, now.y) != origin
                    || !window::owns_point(hwnd_of(raw), screen_to.0, screen_to.1)
                {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "The window moved or was covered during the drag; it was cancelled with Escape before release",
                    ));
                }
                Ok(())
            },
        )?;
        // The input was sent: a failed restore must not turn it into an error the agent
        // would retry.
        Ok(saved.is_some_and(|saved| input::restore_cursor(saved, screen_to).unwrap_or(false)))
    })
    .await
    .map_err(|_| Error::new(ErrorCode::BackendFailed, "Pointer worker terminated"))??;
    Ok(json!({
        "sent": true,
        "button": button,
        "from": {"x": local_from.0, "y": local_from.1},
        "to": {"x": local_to.0, "y": local_to.1},
        "screen_from": {"x": screen_from.0, "y": screen_from.1},
        "screen_to": {"x": screen_to.0, "y": screen_to.1},
        "steps": steps,
        "capture": capture,
        "coordinate_space": "window_frame_pixels",
        "cursor_restored": restored,
        "delivery_verified": false
    }))
}
