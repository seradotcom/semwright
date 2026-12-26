//! Native Windows desktop backend for the existing Semwright broker.
//! UI Automation lives on one dedicated COM thread; no UIA interface crosses into Tokio.
#![cfg(target_os = "windows")]
pub mod events;
pub mod pixels;
mod pointer;
mod protection;
pub mod roles;
pub mod uia;

use async_trait::async_trait;
use semwright_backend_api::{Backend, Context, ProviderSignal, UiActionTarget, feature};
use semwright_platform_common::keys::{self, Key, Modifier};
use semwright_platform_windows_sys::{capture, clipboard, geometry, input, ocr, window};
use semwright_types::{
    CapabilityStatus, Error, ErrorCode, Feature, NativeTarget, Result, Selector,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::broadcast;
use uia::UiaActor;
use windows::Win32::Foundation::HWND;

pub const COMMANDS: &[&str] = &[
    "app.list",
    "window.list",
    "window.focus",
    "window.move",
    "window.resize",
    "window.close",
    "ui.snapshot",
    "ui.hit_test",
    "ui.inspect",
    "ui.invoke",
    "ui.set_text",
    "ui.read_text",
    "ui.set_value",
    "ui.get_value",
    "ui.toggle",
    "ui.select",
    "ui.expand",
    "input.key",
    "input.type",
    "pointer.move",
    "pointer.click",
    "pointer.scroll",
    "pointer.click_at",
    "pointer.drag",
    "screen.capture",
    "screen.capture_window",
    "screen.read_elements",
    "clipboard.read",
    "clipboard.write",
];

#[derive(Clone, Debug)]
struct WindowStamp {
    hwnd: isize,
    pid: u32,
    process_start: u64,
    title: String,
    revision: u64,
}

pub struct Windows {
    uia: UiaActor,
    artifacts: PathBuf,
    windows: Arc<Mutex<BTreeMap<String, WindowStamp>>>,
    next_revision: Arc<Mutex<u64>>,
    signals: broadcast::Sender<ProviderSignal>,
    captures: pixels::CaptureStore,
    pointer: pointer::PointerPlace,
    recognitions: semwright_screen_text::cache::RecognitionCache,
}

/// Identity of one window of one process instance. The title is deliberately left out: it
/// changes while the same window stays open (an unsaved-changes marker, another document),
/// and a reference or approval must keep pointing at that window.
fn hash_window(pid: u32, start: u64, hwnd: isize) -> String {
    let mut h = Sha256::new();
    h.update(pid.to_le_bytes());
    h.update(start.to_le_bytes());
    h.update(hwnd.to_le_bytes());
    let mut s = String::with_capacity(64);
    for b in h.finalize() {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}
use protection::{protected_error, protected_window};

fn target(args: &Value) -> Result<NativeTarget> {
    let value = args
        .get("_target")
        .or_else(|| args.get("target"))
        .ok_or_else(|| {
            Error::invalid("Windows semantic operation requires a revalidatable target reference")
        })?;
    serde_json::from_value(value.clone())
        .map_err(|_| Error::invalid("Malformed Windows target reference"))
}

fn integer_arg(args: &Value, key: &str, minimum: i64, maximum: i64) -> Result<i32> {
    let value = args
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| Error::invalid(format!("{key} required")))?;
    if !(minimum..=maximum).contains(&value) {
        return Err(Error::invalid(format!("{key} outside contract bounds")));
    }
    i32::try_from(value).map_err(|_| Error::invalid(format!("{key} out of range")))
}

fn delta_arg(args: &Value, key: &str, limit: f64) -> Result<i32> {
    let value = args
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| Error::invalid(format!("{key} required")))?;
    if !value.is_finite() || value.abs() > limit {
        return Err(Error::invalid(format!("{key} outside contract bounds")));
    }
    Ok(value.round() as i32)
}

enum Chord {
    Keys {
        modifiers: Vec<input::VirtualKey>,
        key: input::VirtualKey,
    },
    /// A character with no key on the active layout and no modifiers: typed as Unicode.
    Text(String),
}

const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;

fn plain(code: u16) -> input::VirtualKey {
    input::VirtualKey {
        code,
        extended: false,
    }
}

fn extended(code: u16) -> input::VirtualKey {
    input::VirtualKey {
        code,
        extended: true,
    }
}

/// Translate the portable `input.key` arguments to virtual keys. Shell shortcuts that
/// would act outside the focused window are refused before anything is sent.
fn key_chord(args: &Value) -> Result<Chord> {
    let keysym = args
        .get("keysym")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::invalid("keysym required"))?;
    let key = keys::key_from_keysym(keysym)?;
    let mut modifiers = keys::parse_modifiers(args)?;
    let named = |code| Ok((code, None::<input::LayoutShift>));
    let (virtual_key, layout) = match key {
        Key::Enter => named(plain(0x0d)),
        Key::Tab => named(plain(0x09)),
        Key::Escape => named(plain(0x1b)),
        Key::Backspace => named(plain(0x08)),
        Key::Delete => named(extended(0x2e)),
        Key::Insert => named(extended(0x2d)),
        Key::Home => named(extended(0x24)),
        Key::End => named(extended(0x23)),
        Key::PageUp => named(extended(0x21)),
        Key::PageDown => named(extended(0x22)),
        Key::Left => named(extended(0x25)),
        Key::Up => named(extended(0x26)),
        Key::Right => named(extended(0x27)),
        Key::Down => named(extended(0x28)),
        Key::Function(n) if (1..=24).contains(&n) => named(plain(0x70 + u16::from(n) - 1)),
        Key::Function(_) => Err(Error::invalid("Function key outside F1-F24")),
        Key::Char(' ') => named(plain(0x20)),
        Key::Char(c) if c.is_ascii_alphabetic() => {
            // An uppercase keysym is the shifted key, as on X11.
            if c.is_ascii_uppercase() && !modifiers.contains(&Modifier::Shift) {
                modifiers.push(Modifier::Shift);
            }
            named(plain(c.to_ascii_uppercase() as u16))
        }
        Key::Char(c) if c.is_ascii_digit() => named(plain(c as u16)),
        Key::Char(c) => {
            let mut units = [0u16; 2];
            let encoded = c.encode_utf16(&mut units);
            match (encoded.len(), input::layout_key(units[0])) {
                (1, Some((virtual_key, shift))) => Ok((virtual_key, Some(shift))),
                _ if modifiers.is_empty() => return Ok(Chord::Text(c.to_string())),
                _ => Err(Error::new(
                    ErrorCode::Unsupported,
                    "This character has no key on the active keyboard layout, so it cannot carry modifiers",
                )),
            }
        }
    }?;
    if let Some(shift) = layout {
        for (needed, modifier) in [
            (shift.shift, Modifier::Shift),
            (shift.ctrl, Modifier::Ctrl),
            (shift.alt, Modifier::Alt),
        ] {
            if needed && !modifiers.contains(&modifier) {
                modifiers.push(modifier);
            }
        }
    }
    modifiers.sort();
    if keys::windows_shell_shortcut(&modifiers, key) {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "This shortcut acts on the Windows shell, not the focused window; use window.focus or window.close instead",
        ));
    }
    let modifiers = modifiers
        .into_iter()
        .map(|modifier| match modifier {
            Modifier::Ctrl => Ok(plain(VK_CONTROL)),
            Modifier::Shift => Ok(plain(VK_SHIFT)),
            Modifier::Alt => Ok(plain(VK_MENU)),
            Modifier::Meta => Err(Error::new(
                ErrorCode::PolicyDenied,
                "Windows-key shortcuts act on the shell and are not sent",
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Chord::Keys {
        modifiers,
        key: virtual_key,
    })
}

impl Windows {
    pub fn new(artifacts: &Path) -> Result<Self> {
        semwright_platform_windows_sys::dll::harden_default_dll_search()?;
        semwright_platform_windows_sys::paths::ensure_owner_only_directory(artifacts)?;
        // Remove capture files a previous broker left when it exited before their timer fired.
        semwright_platform_windows_sys::artifacts::sweep_expired_captures(
            artifacts,
            pixels::IMAGE_TTL,
            std::time::SystemTime::now(),
        );
        let (signals, _) = broadcast::channel(512);
        Ok(Self {
            uia: UiaActor::start(signals.clone())?,
            artifacts: artifacts.to_path_buf(),
            windows: Arc::new(Mutex::new(BTreeMap::new())),
            next_revision: Arc::new(Mutex::new(0)),
            signals,
            captures: pixels::CaptureStore::default(),
            pointer: Default::default(),
            recognitions: Default::default(),
        })
    }

    /// The image of a capture taken in this session, while it is still kept.
    fn capture_image(&self, session: &str, id: &str) -> Result<pixels::CaptureImage> {
        self.stored_capture(session, id)?.image().ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                "Capture image is not available any more; take a fresh screen.capture_window",
            )
        })
    }

    /// A window capture taken earlier in `session`, by its `cap:` id. Lets other Windows
    /// commands (for example text recognition) work on the exact image the agent saw.
    pub fn stored_capture(&self, session: &str, id: &str) -> Result<pixels::StoredCapture> {
        self.captures.get(session, id)
    }

    /// Give a listed window its reference. A window that is still the same window (same
    /// handle, process and process start) keeps its revision across listings, so listing
    /// windows never invalidates a reference or an approval pinned to it. A new revision is
    /// issued only the first time a window is seen, or after it disappeared from a listing
    /// (see [`Self::forget_missing`]), which covers a handle reused by the same process.
    fn remember_window(&self, w: &window::NativeWindow) -> Result<NativeTarget> {
        let start = window::process_creation_time(w.pid)?;
        let hwnd = w.hwnd.0 as isize;
        let id = format!("win:{}", hash_window(w.pid, start, hwnd));
        let mut windows = self
            .windows
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Windows ref lock poisoned"))?;
        let revision = match windows.get_mut(&id) {
            Some(stamp) if stamp.hwnd == hwnd && stamp.pid == w.pid => {
                stamp.title.clone_from(&w.title);
                stamp.revision
            }
            _ => {
                let mut r = self
                    .next_revision
                    .lock()
                    .map_err(|_| Error::new(ErrorCode::Internal, "Windows ref lock poisoned"))?;
                *r = r.saturating_add(1);
                let revision = *r;
                windows.insert(
                    id.clone(),
                    WindowStamp {
                        hwnd,
                        pid: w.pid,
                        process_start: start,
                        title: w.title.clone(),
                        revision,
                    },
                );
                revision
            }
        };
        drop(windows);
        Ok(NativeTarget {
            kind: "win".into(),
            identity: id.clone(),
            revision,
            fingerprint: id.trim_start_matches("win:").into(),
            app: format!("pid:{}", w.pid),
        })
    }

    fn resolve_window(&self, t: &NativeTarget) -> Result<HWND> {
        let stamp = self
            .windows
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Windows ref lock poisoned"))?
            .get(&t.identity)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::StaleReference,
                    "Unknown Windows window reference",
                )
            })?;
        if stamp.revision != t.revision
            || window::process_creation_time(stamp.pid)? != stamp.process_start
        {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Windows process/window generation changed",
            ));
        }
        let hwnd = HWND(stamp.hwnd as *mut core::ffi::c_void);
        let live = window::enumerate()?
            .into_iter()
            .find(|w| w.hwnd == hwnd && w.pid == stamp.pid)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::StaleReference,
                    "Windows HWND was destroyed or reused",
                )
            })?;
        if protected_window(&live) {
            return Err(protected_error());
        }
        Ok(hwnd)
    }

    /// Drop references to windows that are no longer listed. If the process later reuses the
    /// same handle for another window, that window gets a new revision and old references to
    /// the closed window stay stale.
    fn forget_missing(&self, listed: &[window::NativeWindow]) -> Result<()> {
        let live: std::collections::BTreeSet<(isize, u32)> =
            listed.iter().map(|w| (w.hwnd.0 as isize, w.pid)).collect();
        self.windows
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Windows ref lock poisoned"))?
            .retain(|_, stamp| live.contains(&(stamp.hwnd, stamp.pid)));
        Ok(())
    }

    fn list_windows(&self) -> Result<Value> {
        let mut out = Vec::new();
        let listed = window::enumerate()?;
        self.forget_missing(&listed)?;
        for w in listed {
            // Password managers, credential prompts and Semwright's own windows are never
            // listed, so their titles do not reach the agent either.
            if protected_window(&w) {
                continue;
            }
            // A window whose process exited during the listing, or whose process is
            // protected, cannot be given a stable reference; leave it out instead of
            // failing the whole list.
            let reference = match self.remember_window(&w) {
                Ok(reference) => reference,
                Err(error)
                    if matches!(
                        error.code,
                        ErrorCode::StaleReference | ErrorCode::PermissionDenied
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mut value = window::to_json(&w);
            value["ref"] = json!({"$ref": reference});
            out.push(value);
        }
        Ok(json!({"windows":out}))
    }

    fn list_apps(&self) -> Result<Value> {
        let windows = window::enumerate()?;
        let mut apps: BTreeMap<(u32, String), Value> = BTreeMap::new();
        for w in windows {
            let image = w
                .image
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            apps.entry((w.pid, image.clone()))
                .or_insert_with(|| json!({"pid":w.pid,"image":image}));
        }
        Ok(json!({"apps":apps.into_values().collect::<Vec<_>>() }))
    }

    fn ensure_synthetic_target_focused(&self, t: &NativeTarget) -> Result<()> {
        self.validate_sync(t)?;
        if t.identity.starts_with("uia:") {
            if !self.uia.focused(t.clone())? {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Focus drift detected before Windows synthetic input",
                ));
            }
        } else {
            let hwnd = self.resolve_window(t)?;
            if window::foreground() != Some(hwnd) {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Focus drift detected before Windows synthetic input",
                ));
            }
        }
        Ok(())
    }

    fn validate_sync(&self, t: &NativeTarget) -> Result<()> {
        if t.identity.starts_with("uia:") {
            self.uia.validate(t.clone())
        } else if t.identity.starts_with("win:") {
            self.resolve_window(t).map(|_| ())
        } else {
            Err(Error::new(
                ErrorCode::StaleReference,
                "Reference does not belong to Windows backend",
            ))
        }
    }
}

#[async_trait]
impl Backend for Windows {
    fn name(&self) -> &'static str {
        "windows"
    }
    fn supports(&self, command: &str) -> bool {
        COMMANDS.contains(&command)
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| command.to_owned())
    }

    fn events(&self) -> Option<broadcast::Receiver<ProviderSignal>> {
        self.uia.events_active().then(|| self.signals.subscribe())
    }

    async fn probe(&self) -> Vec<Feature> {
        COMMANDS.iter().map(|c| {
            if *c == "screen.capture_window" {
                let supported = capture::capture_supported();
                let mut f = feature(
                    "windows",
                    c,
                    supported,
                    if supported {
                        "Windows.Graphics.Capture window capture is available"
                    } else {
                        "Windows.Graphics.Capture is unavailable on this session"
                    },
                    "Captures only a window reference already resolved by window.list; Windows draws a border while capturing",
                );
                if !supported {
                    f.status = CapabilityStatus::Unavailable;
                }
                f
            } else if *c == "screen.capture" {
                let supported = capture::capture_supported();
                let mut f = feature(
                    "windows",
                    c,
                    supported,
                    if supported {
                        "Windows.Graphics.Capture system picker and bounded D3D11 readback are available"
                    } else {
                        "Windows.Graphics.Capture is unavailable on this session"
                    },
                    "Capture requires explicit end-user selection in an interactive Windows session",
                );
                if !supported {
                    f.status = CapabilityStatus::Unavailable;
                }
                f
            } else if *c == "screen.read_elements" {
                let capture = capture::capture_supported();
                let recognizer = ocr_available();
                let mut f = feature(
                    "windows",
                    c,
                    capture && recognizer,
                    if !recognizer {
                        "No Windows OCR language pack is installed for this user"
                    } else if !capture {
                        "Windows.Graphics.Capture is unavailable on this session"
                    } else {
                        "Windows.Media.Ocr recognizes text in a window given by ref (no picker, same approval as screen.capture_window) or in a capture the user selects; results are inferred from pixels"
                    },
                    "Add an OCR-capable language in Settings > Time & language > Language; capture requires an interactive Windows session",
                );
                if !(capture && recognizer) {
                    f.status = CapabilityStatus::Unavailable;
                }
                f
            } else {
                feature("windows", c, true, "Public Windows API implementation present; probe is not an acceptance certificate", "Run native Windows CI and interactive acceptance")
            }
        }).collect()
    }

    async fn find_ui_candidates(
        &self,
        ctx: &Context,
        selector: &Selector,
        max_nodes: usize,
        max_depth: usize,
    ) -> Result<Option<Value>> {
        ctx.check_cancelled()?;
        if !uia::selector_has_pushdown(selector) {
            return Ok(None);
        }
        self.uia
            .find_candidates(selector.clone(), max_nodes, max_depth)
            .map(Some)
    }

    async fn execute(&self, ctx: &Context, command: &str, args: &Value) -> Result<Value> {
        ctx.check_cancelled()?;
        if !self.supports(command) {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Windows operation is not implemented",
            ));
        }
        match command {
            "app.list" => self.list_apps(),
            "window.list" => self.list_windows(),
            "window.focus" => {
                let h = self.resolve_window(&target(args)?)?;
                window::focus(h)?;
                Ok(json!({"focused":true}))
            }
            "window.move" => {
                let h = self.resolve_window(&target(args)?)?;
                let x = integer_arg(args, "x", -32_768, 32_767)?;
                let y = integer_arg(args, "y", -32_768, 32_767)?;
                window::move_window(h, x, y)?;
                Ok(json!({"applied":true}))
            }
            "window.resize" => {
                let h = self.resolve_window(&target(args)?)?;
                let width = integer_arg(args, "width", 1, 16_384)?;
                let height = integer_arg(args, "height", 1, 16_384)?;
                window::resize_window(h, width, height)?;
                Ok(json!({"applied":true}))
            }
            "window.close" => {
                let h = self.resolve_window(&target(args)?)?;
                window::close(h)?;
                Ok(json!({"requested":true,"delivery_verified":false}))
            }
            "ui.snapshot" => {
                let max_nodes = args
                    .get("max_nodes")
                    .and_then(Value::as_u64)
                    .unwrap_or(200)
                    .min(2_000) as usize;
                let max_depth = args
                    .get("max_depth")
                    .and_then(Value::as_u64)
                    .unwrap_or(5)
                    .min(32) as usize;
                let scoped = args
                    .get("_target")
                    .and_then(|v| serde_json::from_value::<NativeTarget>(v.clone()).ok());
                // A snapshot scoped to one application walks only that application's windows.
                let app = args.get("app").and_then(Value::as_str);
                if let (None, Some(app)) = (&scoped, app) {
                    if uia::app_pid(app).is_none() {
                        return Err(Error::invalid(
                            "Name the application as window.list reports it (pid:N)",
                        ));
                    }
                    let selector = Selector {
                        app: Some(app.to_string()),
                        ..Selector::default()
                    };
                    let found = self.uia.find_candidates(selector, max_nodes, max_depth)?;
                    // The search also reports how it was done, which the published snapshot
                    // output does not have.
                    return Ok(json!({
                        "nodes": found["nodes"],
                        "revision": found["revision"],
                        "partial": found["partial"],
                    }));
                }
                match scoped {
                    Some(reference) if reference.identity.starts_with("win:") => {
                        let hwnd = self.resolve_window(&reference)?;
                        self.uia
                            .snapshot_hwnd(hwnd.0 as isize, max_nodes, max_depth)
                    }
                    other => self.uia.snapshot(other, max_nodes, max_depth),
                }
            }
            "ui.inspect" => self.uia.inspect(target(args)?),
            "ui.hit_test" => {
                let x = args
                    .get("x")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| Error::invalid("x required"))?;
                let y = args
                    .get("y")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| Error::invalid("y required"))?;
                if !(-1_000_000..=1_000_000).contains(&x) || !(-1_000_000..=1_000_000).contains(&y)
                {
                    return Err(Error::invalid("UI hit-test coordinates exceed budget"));
                }
                self.uia.hit_test(x as i32, y as i32)
            }
            "ui.invoke" => self.uia.invoke(target(args)?),
            "ui.set_text" => self.uia.set_text(
                target(args)?,
                args.get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::invalid("text required"))?
                    .into(),
            ),
            "ui.read_text" => self.uia.read_text(target(args)?),
            "ui.set_value" => self.uia.set_value(
                target(args)?,
                args.get("value")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| Error::invalid("numeric value required"))?,
            ),
            "ui.get_value" => self.uia.get_value(target(args)?),
            "ui.toggle" => self.uia.toggle(target(args)?),
            "ui.select" => self.uia.select(
                target(args)?,
                args.get("index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| Error::invalid("selection index required"))?
                    .try_into()
                    .map_err(|_| Error::invalid("selection index out of range"))?,
            ),
            "ui.expand" => self.uia.expand(
                target(args)?,
                args.get("expand").and_then(Value::as_bool).unwrap_or(true),
            ),
            "input.type" => {
                let t = target(args)?;
                self.ensure_synthetic_target_focused(&t)?;
                input::type_unicode(
                    args.get("text")
                        .and_then(Value::as_str)
                        .ok_or_else(|| Error::invalid("text required"))?,
                )?;
                Ok(json!({"sent":true}))
            }
            "input.key" => {
                let t = target(args)?;
                let chord = key_chord(args)?;
                self.ensure_synthetic_target_focused(&t)?;
                match chord {
                    Chord::Keys { modifiers, key } => input::key_chord(&modifiers, key)?,
                    Chord::Text(text) => input::type_unicode(&text)?,
                }
                Ok(json!({"sent":true}))
            }
            "pointer.move" => {
                let t = target(args)?;
                self.ensure_synthetic_target_focused(&t)?;
                let dx = delta_arg(args, "dx", 10_000.0)?;
                let dy = delta_arg(args, "dy", 10_000.0)?;
                self.pointer.move_by(&ctx.session, dx, dy).await?;
                Ok(json!({"sent":true}))
            }
            "pointer.click" => {
                let t = target(args)?;
                let button = args
                    .get("button")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::invalid("button required"))?;
                self.ensure_synthetic_target_focused(&t)?;
                self.pointer.check(&ctx.session, pointer::position()?)?;
                input::click(button)?;
                Ok(json!({"sent":true}))
            }
            "pointer.scroll" => {
                let t = target(args)?;
                self.ensure_synthetic_target_focused(&t)?;
                let dx = delta_arg(args, "dx", 1_000.0)?;
                let dy = delta_arg(args, "dy", 1_000.0)?;
                input::scroll(dx, dy)?;
                Ok(json!({"sent":true}))
            }
            "pointer.click_at" | "pointer.drag" => {
                let t = target(args)?;
                if !t.identity.starts_with("win:") {
                    return Err(Error::invalid(
                        "Pointer coordinates are relative to a window; pass a win: reference",
                    ));
                }
                self.ensure_synthetic_target_focused(&t)?;
                let raw = self.resolve_window(&t)?.0 as isize;
                self.pointer.set(&ctx.session, None)?;
                let (done, end) = if command == "pointer.click_at" {
                    let done = pixels::click_at(&self.captures, ctx, &t, raw, args).await?;
                    (done, "screen")
                } else {
                    let done = pixels::drag(&self.captures, ctx, &t, raw, args).await?;
                    (done, "screen_to")
                };
                // Unless the person got their pointer back, it is where this action ended.
                if done["cursor_restored"] != json!(true) {
                    let at = |axis: &str| {
                        done[end][axis]
                            .as_i64()
                            .and_then(|value| i32::try_from(value).ok())
                    };
                    self.pointer.set(&ctx.session, at("x").zip(at("y")))?;
                }
                Ok(done)
            }
            "screen.capture_window" => {
                let t = target(args)?;
                if !t.identity.starts_with("win:") {
                    return Err(Error::invalid(
                        "screen.capture_window needs a win: reference from window.list",
                    ));
                }
                let raw = self.resolve_window(&t)?.0 as isize;
                // A capture the agent did not ask to see stays inside Semwright: the agent gets
                // its id (for text recognition and clicks), and no file is written.
                pixels::capture_window(&self.captures, &self.artifacts, ctx, &t, raw, args).await
            }
            "clipboard.read" => {
                let max_bytes = args
                    .get("max_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(1_048_576)
                    .min(1_048_576) as usize;
                let text = clipboard::read_text()?;
                if text.len() > max_bytes {
                    return Err(Error::new(
                        ErrorCode::ResourceExhausted,
                        "Clipboard text exceeds requested max_bytes",
                    ));
                }
                Ok(json!({"text":text,"bytes":text.len()}))
            }
            "clipboard.write" => {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::invalid("text required"))?;
                clipboard::write_text(text)?;
                Ok(json!({"written":true,"bytes":text.len()}))
            }
            "screen.capture" => {
                let artifacts = self.artifacts.clone();
                let cancellation = ctx.cancellation.clone();
                let artifact = tokio::task::spawn_blocking(move || {
                    capture::pick_and_capture_artifact(&artifacts, Duration::from_secs(110), || {
                        cancellation.is_cancelled()
                    })
                })
                .await
                .map_err(|_| {
                    Error::new(
                        ErrorCode::BackendFailed,
                        "Windows capture worker terminated unexpectedly",
                    )
                })??;
                if let Err(error) = ctx.check_cancelled() {
                    let _ = tokio::fs::remove_file(&artifact.path).await;
                    return Err(error);
                }
                let cleanup = artifact.path.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    let _ = tokio::fs::remove_file(cleanup).await;
                });
                Ok(json!({
                    "path": artifact.path,
                    "mime_type": "image/png",
                    "bytes": artifact.bytes,
                    "width": artifact.width,
                    "height": artifact.height,
                    "expires_in_seconds": 60,
                    "selection": "system_content_picker",
                    "coordinate_space": "windows_graphics_capture_item_pixels",
                    "warning": "The user-selected capture may contain sensitive content; image bytes are never audited"
                }))
            }
            "screen.read_elements" => self.read_elements(ctx, args).await,
            _ => Err(Error::new(
                ErrorCode::Unsupported,
                "Windows operation is not implemented",
            )),
        }
    }

    async fn validate(&self, target: &NativeTarget) -> Result<()> {
        self.validate_sync(target)
    }
    async fn app_identity(
        &self,
        target: &NativeTarget,
    ) -> Result<Option<semwright_types::AppIdentity>> {
        // A reference that is still valid belongs to the process it was issued for: its
        // stamp holds that process's start time, so a reused process id fails here.
        self.validate_sync(target)?;
        self.app_named(&target.app).await
    }
    async fn app_named(&self, app: &str) -> Result<Option<semwright_types::AppIdentity>> {
        let Some(pid) = uia::app_pid(app) else {
            return Ok(None);
        };
        match window::app_identity(pid) {
            Ok(identity) => Ok(Some(identity)),
            // A process that refuses to be identified (protected system processes) has no
            // name to give; the caller treats the app as not listed.
            Err(error) if error.code == ErrorCode::PermissionDenied => Ok(None),
            Err(error) => Err(error),
        }
    }
    async fn app_run(&self, app: &str) -> Result<Option<semwright_backend_api::AppRun>> {
        let Some(identity) = self.app_named(app).await? else {
            return Ok(None);
        };
        let image = std::path::Path::new(&identity.executable);
        // An application that is or embeds a web engine has any name, so its windows tell. A process
        // without a window of its own cannot be judged and counts as shared.
        let windows = window::enumerate()?;
        let mut own = windows
            .iter()
            .filter(|window| window.pid == identity.pid)
            .peekable();
        let web = own.peek().is_none()
            || own.any(|window| {
                semwright_platform_windows_sys::chromium::shows_web_content(window.hwnd)
            });
        Ok(Some(semwright_backend_api::AppRun {
            process: uia::process_run(identity.pid, identity.started),
            shared: web || protection::shared_process(image),
            runs_input: protection::runs_input(image),
        }))
    }
    async fn ui_action_target(&self, target: &NativeTarget) -> Result<Option<UiActionTarget>> {
        if target.kind == "ui" && target.identity.starts_with("uia:") {
            self.uia.action_target(target.clone())
        } else {
            Ok(None)
        }
    }
    async fn is_focused(&self, target: &NativeTarget) -> Result<bool> {
        if target.identity.starts_with("uia:") {
            self.uia.focused(target.clone())
        } else {
            Ok(window::foreground() == Some(self.resolve_window(target)?))
        }
    }
    async fn shutdown(&self) -> Result<()> {
        self.uia.shutdown()
    }
}

/// OCR language availability is a per-user setting; probe it once per process.
fn ocr_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(ocr::ocr_supported)
}

impl Windows {
    /// Recognizes text in a window (`ref`, no picker), an earlier capture (`cap:` id from
    /// `screen.capture_window`, or a `screen.capture` artifact) or a new user-selected capture,
    /// and returns it as named elements in that capture's image pixels.
    async fn read_elements(&self, ctx: &Context, args: &Value) -> Result<Value> {
        use semwright_screen_text::{
            ReadOptions, build_elements, owned_capture_path, raster::Raster,
        };
        let options = ReadOptions::from_args(args)?;
        let keep_image = args
            .get("keep_image")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Where the image comes from, and the capture id clicks can be aimed with.
        let mut capture_id: Option<String> = None;
        // Window and image digest of a broker-owned capture, so an unchanged window is not
        // recognized again.
        let mut cache_source: Option<(String, String)> = None;
        let (source, caller_owned) = if let Some(reference) = args.get("ref") {
            if args.get("capture").is_some() {
                return Err(Error::invalid("Pass either ref or capture, not both"));
            }
            let t: NativeTarget = serde_json::from_value(
                args.get("_target")
                    .cloned()
                    .unwrap_or_else(|| reference.clone()),
            )
            .map_err(|_| Error::invalid("ref must be a win: reference from window.list"))?;
            if !t.identity.starts_with("win:") {
                return Err(Error::invalid(
                    "ref must be a win: reference from window.list",
                ));
            }
            let raw = self.resolve_window(&t)?.0 as isize;
            // Full resolution: downscaling would cost recognition accuracy.
            let captured = pixels::capture_window(
                &self.captures,
                &self.artifacts,
                ctx,
                &t,
                raw,
                &json!({"max_edge": geometry::MAX_IMAGE_EDGE, "include_image": false}),
            )
            .await?;
            capture_id = captured["capture"].as_str().map(str::to_owned);
            if let Some(digest) = captured["sha256"].as_str() {
                cache_source = Some((t.identity.clone(), digest.to_owned()));
            }
            let id = capture_id
                .as_deref()
                .ok_or_else(|| Error::new(ErrorCode::Internal, "Capture id missing"))?;
            // The capture store owns this image, in memory only, and forgets it on its own
            // schedule.
            (self.capture_image(&ctx.session, id)?, true)
        } else {
            match args.get("capture").and_then(Value::as_str) {
                Some(id) if id.starts_with("cap:") => {
                    let stored = self.stored_capture(&ctx.session, id)?;
                    capture_id = Some(id.to_owned());
                    cache_source = Some((stored.window.clone(), stored.sha256.clone()));
                    (self.capture_image(&ctx.session, id)?, true)
                }
                Some(given) => (
                    pixels::CaptureImage::File(owned_capture_path(
                        &self.artifacts,
                        given,
                        &["capture-"],
                    )?),
                    true,
                ),
                None => {
                    let artifacts = self.artifacts.clone();
                    let cancellation = ctx.cancellation.clone();
                    let artifact = tokio::task::spawn_blocking(move || {
                        capture::pick_and_capture_artifact(
                            &artifacts,
                            Duration::from_secs(110),
                            || cancellation.is_cancelled(),
                        )
                    })
                    .await
                    .map_err(|_| {
                        Error::new(
                            ErrorCode::BackendFailed,
                            "Windows capture worker terminated unexpectedly",
                        )
                    })??;
                    (pixels::CaptureImage::File(artifact.path), false)
                }
            }
        };
        let discard = !caller_owned && !keep_image;
        let work_source = source.clone();
        let languages = options.languages.clone();
        let cache_key =
            cache_source.map(
                |(window, image_sha256)| semwright_screen_text::cache::CacheKey {
                    session: ctx.session.clone(),
                    window,
                    image_sha256,
                    languages: languages.clone(),
                },
            );
        let cached = cache_key
            .as_ref()
            .and_then(|key| self.recognitions.get(key, std::time::Instant::now()));
        let reused = cached.is_some();
        let outcome = tokio::task::spawn_blocking(move || {
            let raster = match &work_source {
                pixels::CaptureImage::File(path) => Raster::from_png_file(path)?,
                pixels::CaptureImage::Memory(png) => Raster::from_png(png)?,
            };
            let recognition = match cached {
                Some(recognition) => recognition,
                None => ocr::recognize(&raster, &languages)?,
            };
            Ok::<_, Error>((raster, recognition))
        })
        .await
        .map_err(|_| {
            Error::new(
                ErrorCode::Internal,
                "Text recognition worker stopped unexpectedly",
            )
        });
        if let pixels::CaptureImage::File(path) = &source
            && discard
        {
            let _ = tokio::fs::remove_file(path).await;
        } else if let pixels::CaptureImage::File(path) = &source
            && !caller_owned
        {
            let cleanup = path.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let _ = tokio::fs::remove_file(cleanup).await;
            });
        }
        let (raster, recognition) = outcome??;
        ctx.check_cancelled()?;
        if let Some(key) = cache_key
            && !reused
        {
            self.recognitions
                .put(key, recognition.clone(), std::time::Instant::now());
        }
        let mut result = build_elements(&recognition, Some(&raster), &options);
        result["recognition_reused"] = json!(reused);
        if let Some(id) = capture_id {
            // Pass this id with an element's center to pointer.click_at.
            result["capture"] = json!({"id": id});
            result["coordinate_space"] = json!("capture_image_pixels");
            // The same point in window frame pixels, which pointer.click_at also takes without
            // a capture id. A capture reduced by screen.capture_window (image_scale < 1) and a
            // full-size read then agree on where an element is.
            let mapping = self.stored_capture(&ctx.session, &id)?.mapping;
            result["image_scale"] = json!(mapping.image_scale());
            if let Some(elements) = result["elements"].as_array_mut() {
                for element in elements {
                    let (Some(x), Some(y)) = (
                        element["center"]["x"].as_f64(),
                        element["center"]["y"].as_f64(),
                    ) else {
                        continue;
                    };
                    if let Ok((wx, wy)) = mapping.image_to_window(x, y) {
                        element["window_center"] = json!({"x": wx, "y": wy});
                    }
                }
            }
        } else if let pixels::CaptureImage::File(path) = &source
            && !discard
        {
            result["capture"] = json!({"artifact": path});
        }
        result["scope"] = json!(if args.get("ref").is_some() {
            "window_reference"
        } else if caller_owned {
            "caller_supplied_capture"
        } else {
            "system_content_picker"
        });
        Ok(result)
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_helpers_enforce_portable_contract_bounds() {
        assert_eq!(
            integer_arg(&json!({"x": -32768}), "x", -32768, 32767).unwrap(),
            -32768
        );
        assert!(integer_arg(&json!({"x": 32768}), "x", -32768, 32767).is_err());
        assert_eq!(delta_arg(&json!({"dx": 2.6}), "dx", 10_000.0).unwrap(), 3);
        assert!(delta_arg(&json!({"dx": 10_001.0}), "dx", 10_000.0).is_err());
        assert!(delta_arg(&json!({"dx": f64::NAN}), "dx", 10_000.0).is_err());
    }

    fn chord(args: Value) -> Result<(Vec<u16>, u16)> {
        match key_chord(&args)? {
            Chord::Keys { modifiers, key } => {
                Ok((modifiers.iter().map(|m| m.code).collect(), key.code))
            }
            Chord::Text(_) => Err(Error::invalid("text")),
        }
    }

    #[test]
    fn shortcuts_map_to_virtual_keys_in_canonical_order() {
        assert_eq!(
            chord(json!({"keysym": 0x73, "modifiers": ["ctrl"]})).unwrap(),
            (vec![VK_CONTROL], 0x53)
        );
        assert_eq!(
            chord(json!({"keysym": 0x50, "modifiers": ["ctrl"]})).unwrap(),
            (vec![VK_CONTROL, VK_SHIFT], 0x50)
        );
        assert_eq!(chord(json!({"keysym": 0xff0d})).unwrap(), (vec![], 0x0d));
        assert_eq!(
            chord(json!({"keysym": 0xffc9, "modifiers": ["alt"]})).unwrap(),
            (vec![VK_MENU], 0x7b)
        );
        assert!(matches!(
            key_chord(&json!({"keysym": 0xff53})).unwrap(),
            Chord::Keys {
                key: input::VirtualKey {
                    code: 0x27,
                    extended: true
                },
                ..
            }
        ));
    }

    #[test]
    fn shell_shortcuts_are_refused_before_sending() {
        for args in [
            json!({"keysym": 0xff09, "modifiers": ["alt"]}),
            json!({"keysym": 0xffc1, "modifiers": ["alt"]}),
            json!({"keysym": 0x72, "modifiers": ["meta"]}),
            json!({"keysym": 0xff1b, "modifiers": ["ctrl", "shift"]}),
        ] {
            assert_eq!(
                key_chord(&args).err().unwrap().code,
                ErrorCode::PolicyDenied
            );
        }
        assert_eq!(
            key_chord(&json!({"keysym": 0xffe3})).err().unwrap().code,
            ErrorCode::Unsupported
        );
    }

    #[test]
    fn keyboard_and_pointer_commands_are_advertised() {
        assert!(COMMANDS.contains(&"input.key"));
        assert!(COMMANDS.contains(&"input.type"));
        assert!(COMMANDS.contains(&"pointer.move"));
        assert!(COMMANDS.contains(&"pointer.click"));
        assert!(COMMANDS.contains(&"pointer.scroll"));
    }
}
