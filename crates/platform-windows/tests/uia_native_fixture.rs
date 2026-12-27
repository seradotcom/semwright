#![cfg(target_os = "windows")]

use semwright_backend_api::{Backend, Context};
use semwright_platform_windows::Windows;
use semwright_registry::Registry;
use semwright_types::{ErrorCode, NativeTarget, unique_id};
use serde_json::{Value, json};
use std::{sync::mpsc, thread, time::Duration};
use tokio_util::sync::CancellationToken;
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

const ID_BUTTON: isize = 101;
const ID_EDIT: isize = 102;
const ID_PASSWORD: isize = 103;
const WM_FOCUS_FIXTURE_CONTROL: u32 = WM_APP + 1;

unsafe extern "system" fn fixture_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND if (wparam.0 & 0xffff) as isize == ID_BUTTON => {
            // SAFETY: hwnd is the live fixture window owned by this UI thread.
            if let Ok(edit) = unsafe { GetDlgItem(Some(hwnd), ID_EDIT as i32) } {
                // SAFETY: edit is a child HWND returned synchronously from the live fixture.
                let _ = unsafe { SetWindowTextW(edit, w!("invoked")) };
            }
            LRESULT(0)
        }
        WM_FOCUS_FIXTURE_CONTROL => {
            let id = wparam.0 as i32;
            // SAFETY: hwnd is the live fixture window and id selects one fixture-owned child.
            if let Ok(control) = unsafe { GetDlgItem(Some(hwnd), id) } {
                if id == ID_EDIT as i32 {
                    // SAFETY: control is the live fixture edit child.
                    let _ = unsafe { SetWindowTextW(control, w!("")) };
                }
                // SAFETY: this message executes on the fixture UI thread that owns control.
                let _ = unsafe { SetFocus(Some(control)) };
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: called on the fixture UI thread while processing WM_DESTROY.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: forwards the live HWND and unmodified message tuple.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn child(
    parent: HWND,
    class: PCWSTR,
    text: PCWSTR,
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    id: isize,
) -> HWND {
    // SAFETY: parent/class/text remain valid for this synchronous child creation call.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            text,
            WS_CHILD | WS_VISIBLE | style,
            x,
            y,
            width,
            height,
            Some(parent),
            Some(HMENU(id as *mut core::ffi::c_void)),
            None,
            None,
        )
    }
    .expect("fixture child window")
}

fn start_fixture() -> (thread::JoinHandle<()>, isize, String) {
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let title = format!("Semwright native UIA fixture {}", std::process::id());
    let thread_title = title.clone();
    let handle = thread::spawn(move || {
        // SAFETY: querying the current process module does not transfer ownership.
        let module = unsafe { GetModuleHandleW(None) }.expect("fixture module");
        let instance = HINSTANCE(module.0);
        let class = w!("SemwrightNativeUiaFixture");
        let wc = WNDCLASSW {
            // SAFETY: IDC_ARROW is a predefined shared system cursor.
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.expect("fixture cursor"),
            hInstance: instance,
            lpszClassName: class,
            lpfnWndProc: Some(fixture_proc),
            ..Default::default()
        };
        // SAFETY: wc contains a live module handle, static class name and valid window proc.
        unsafe { RegisterClassW(&wc) };

        let title_wide: Vec<u16> = thread_title.encode_utf16().chain([0]).collect();
        // SAFETY: class is registered and title_wide remains live during window creation.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                class,
                PCWSTR(title_wide.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                120,
                120,
                520,
                240,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .expect("fixture top-level window");

        // SAFETY: hwnd is live and all child class/text pointers are static wide strings.
        unsafe {
            child(
                hwnd,
                w!("BUTTON"),
                w!("Invoke me"),
                WINDOW_STYLE(BS_PUSHBUTTON as u32),
                20,
                20,
                130,
                32,
                ID_BUTTON,
            );
            child(
                hwnd,
                w!("EDIT"),
                w!("fixture text"),
                WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                170,
                20,
                240,
                32,
                ID_EDIT,
            );
            child(
                hwnd,
                w!("EDIT"),
                w!("secret"),
                WS_BORDER | WINDOW_STYLE(ES_PASSWORD as u32),
                170,
                72,
                240,
                32,
                ID_PASSWORD,
            );
        }

        // Keep the native fixture visibly above runner bootstrap/setup windows. UIA
        // ElementFromPoint intentionally returns the topmost accessible element, so the
        // hit-test assertion is only meaningful if this fixture actually owns the pixels
        // described by its UIA bounds. This changes test z-order only; production targeting
        // semantics are unchanged.
        // SAFETY: hwnd is the live fixture-owned top-level window created on this thread;
        // the calls only adjust that window's z-order/focus and retain no borrowed handles.
        unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            )
            .expect("fixture topmost visibility");
            let _ = SetForegroundWindow(hwnd);
        }

        ready_tx
            .send(hwnd.0 as isize)
            .expect("fixture readiness channel");

        let mut msg = MSG::default();
        // SAFETY: msg is writable storage owned by this UI thread.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            // SAFETY: msg was initialized by GetMessageW for this thread.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
    let hwnd = ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("fixture started");
    (handle, hwnd, title)
}

fn context() -> Context {
    Context {
        session: "windows-native-fixture".into(),
        request_id: unique_id(),
        cancellation: CancellationToken::new(),
    }
}

fn fixture_owns_point(hwnd: isize, x: i32, y: i32) -> bool {
    let fixture = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: fixture is a live test-owned top-level HWND. Reasserting topmost immediately
    // before WindowFromPoint closes the race with hosted-runner bootstrap windows that may
    // independently adjust z-order between fixture placement and the ownership check.
    unsafe {
        let _ = SetWindowPos(
            fixture,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = BringWindowToTop(fixture);
        let hit = WindowFromPoint(POINT { x, y });
        !hit.is_invalid() && GetAncestor(hit, GA_ROOT) == fixture
    }
}

fn hosted_arm64_occlusion_allowed() -> bool {
    cfg!(target_arch = "aarch64")
        && std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
        && std::env::var("RUNNER_ARCH").is_ok_and(|arch| arch.eq_ignore_ascii_case("ARM64"))
}

fn record_hosted_arm64_occlusion(
    last_point: (i32, i32),
    screen: (i32, i32),
    observed: HWND,
    observed_root: HWND,
    fixture: HWND,
) {
    let workspace = std::env::var("GITHUB_WORKSPACE")
        .expect("hosted ARM64 occlusion evidence requires GITHUB_WORKSPACE");
    let dir = std::path::PathBuf::from(workspace).join("verification/platform-ci");
    std::fs::create_dir_all(&dir).expect("create Windows native CI evidence directory");
    let evidence = format!(
        "BLOCKED_NONINTERACTIVE_OCCLUSION\nRUNNER_ARCH=ARM64\nlast_point={},{}\nscreen={}x{}\nobserved={observed:?}\nobserved_root={observed_root:?}\nfixture={fixture:?}\nThis hosted runner exposed no fixture-owned physical pixel. ui.hit_test and PASS_WINDOWS_INTERACTIVE are not certified by this subcheck.\n",
        last_point.0, last_point.1, screen.0, screen.1
    );
    std::fs::write(dir.join("windows-arm64-uia-hit-test.txt"), evidence)
        .expect("write Windows ARM64 UIA occlusion evidence");
}

fn fixture_button_points(hwnd: isize) -> Vec<(i32, i32)> {
    let fixture = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: fixture is live for this test and ID_BUTTON names a child created by start_fixture.
    let button =
        unsafe { GetDlgItem(Some(fixture), ID_BUTTON as i32) }.expect("fixture button HWND");
    let mut rect = RECT::default();
    // SAFETY: button is a live child HWND and rect is writable local storage.
    unsafe { GetWindowRect(button, &mut rect) }.expect("fixture button physical bounds");
    let width = (rect.right - rect.left).max(1);
    let height = (rect.bottom - rect.top).max(1);
    let inset_x = (width / 4).clamp(1, 8);
    let inset_y = (height / 4).clamp(1, 8);
    vec![
        (rect.left + width / 2, rect.top + height / 2),
        (rect.left + inset_x, rect.top + inset_y),
        (rect.right - inset_x - 1, rect.top + inset_y),
        (rect.left + inset_x, rect.bottom - inset_y - 1),
        (rect.right - inset_x - 1, rect.bottom - inset_y - 1),
    ]
}

async fn snapshot_with_owned_hit_point(
    backend: &Windows,
    ctx: &Context,
    window_target: &NativeTarget,
    hwnd: isize,
) -> (Value, Option<(i32, i32)>) {
    let fixture = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: read-only query for the primary display width.
    let screen_width = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(640);
    // SAFETY: read-only query for the primary display height.
    let screen_height = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(480);
    let max_left = (screen_width - 540).max(0);
    let max_top = (screen_height - 280).max(0);
    let candidates = [
        (120.min(max_left), 120.min(max_top)),
        (8.min(max_left), 8.min(max_top)),
        (max_left, 8.min(max_top)),
        (8.min(max_left), max_top),
        (max_left, max_top),
        (max_left / 2, max_top / 2),
    ];
    let mut last_point = (0, 0);
    let mut last_snapshot = None;

    for (left, top) in candidates {
        // SAFETY: fixture remains live for the duration of this test; only its test z-order and
        // position change. Production UIA targeting is not affected.
        unsafe {
            SetWindowPos(
                fixture,
                Some(HWND_TOPMOST),
                left,
                top,
                0,
                0,
                SWP_NOSIZE | SWP_SHOWWINDOW,
            )
            .expect("position fixture for native hit-test");
            let _ = BringWindowToTop(fixture);
            let _ = SetForegroundWindow(fixture);
        }
        tokio::time::sleep(Duration::from_millis(120)).await;

        let snapshot = backend
            .execute(
                ctx,
                "ui.snapshot",
                &json!({"_target":window_target.clone()}),
            )
            .await
            .expect("scoped UIA snapshot after fixture placement");
        let Some(button) = snapshot["nodes"].as_array().and_then(|nodes| {
            nodes
                .iter()
                .find(|node| node["role"] == "button" && node["name"] == "Invoke me")
        }) else {
            continue;
        };
        let Some(bounds) = button["bounds"].as_object() else {
            continue;
        };
        assert!(
            bounds["width"].as_f64().is_some_and(|width| width > 0.0)
                && bounds["height"].as_f64().is_some_and(|height| height > 0.0),
            "UIA button bounds must remain non-empty: {button}"
        );
        last_snapshot = Some(snapshot.clone());

        for (x, y) in fixture_button_points(hwnd) {
            last_point = (x, y);
            for _ in 0..20 {
                if fixture_owns_point(hwnd, x, y) {
                    return (snapshot, Some((x, y)));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    // SAFETY: diagnostic-only lookup using the final bounded screen point.
    let observed = unsafe {
        WindowFromPoint(POINT {
            x: last_point.0,
            y: last_point.1,
        })
    };
    // SAFETY: WindowFromPoint returns either null or a live window; GetAncestor tolerates null.
    let observed_root = unsafe { GetAncestor(observed, GA_ROOT) };
    if hosted_arm64_occlusion_allowed() {
        record_hosted_arm64_occlusion(
            last_point,
            (screen_width, screen_height),
            observed,
            observed_root,
            fixture,
        );
        eprintln!(
            "BLOCKED_NONINTERACTIVE_OCCLUSION: hosted ARM64 runner exposed no fixture-owned physical pixel"
        );
        // The bounded physical-point search can outlive a UIA structure epoch.
        // Keep the semantic assertions, but observe again after the search;
        // production StaleReference rejection is unchanged.
        assert!(
            last_snapshot.is_some(),
            "occluded fixture must still expose a scoped semantic snapshot"
        );
        let fresh_snapshot = backend
            .execute(
                ctx,
                "ui.snapshot",
                &json!({"_target":window_target.clone()}),
            )
            .await
            .expect("fresh scoped UIA snapshot after physical-point search");
        return (fresh_snapshot, None);
    }
    panic!(
        "fixture could not own any bounded hit-test placement; last=({},{}) screen={}x{} observed={:?} root={:?} fixture={:?}",
        last_point.0, last_point.1, screen_width, screen_height, observed, observed_root, fixture
    );
}

async fn focus_fixture_control(backend: &Windows, hwnd: isize, id: isize, target: &NativeTarget) {
    // SAFETY: hwnd is the live fixture top-level window and the private WM_APP message
    // is handled only by the fixture UI thread.
    unsafe {
        PostMessageW(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            WM_FOCUS_FIXTURE_CONTROL,
            WPARAM(id as usize),
            LPARAM(0),
        )
    }
    .expect("request fixture control focus");

    for _ in 0..100 {
        if backend.is_focused(target).await.unwrap_or(false) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("fixture control {id} did not receive focus");
}

fn require_interactive_certification_session() {
    assert_eq!(
        std::env::var("SEMWRIGHT_WINDOWS_INTERACTIVE").as_deref(),
        Ok("1"),
        "interactive certification requires SEMWRIGHT_WINDOWS_INTERACTIVE=1"
    );
    if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
        assert_eq!(
            std::env::var("RUNNER_ENVIRONMENT").as_deref(),
            Ok("self-hosted"),
            "hosted GitHub runners must never claim PASS_WINDOWS_INTERACTIVE"
        );
    }
    // SAFETY: read-only query for the current interactive foreground window.
    let foreground = unsafe { GetForegroundWindow() };
    assert!(
        !foreground.is_invalid(),
        "interactive certification requires an unlocked input desktop"
    );
}

fn native_ref(value: &Value) -> NativeTarget {
    serde_json::from_value(value["ref"]["$ref"].clone()).expect("native target marker")
}

/// `value` as a client gets it: the broker replaces each native reference with a public one.
fn with_public_refs(value: &Value) -> Value {
    match value {
        Value::Object(map) if map.contains_key("$ref") => {
            json!(format!("ui:{}", "0".repeat(32)))
        }
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| (key.clone(), with_public_refs(value)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        Value::Array(items) => items.iter().map(with_public_refs).collect(),
        other => other.clone(),
    }
}

fn find_node(snapshot: &Value, predicate: impl Fn(&Value) -> bool) -> &Value {
    snapshot["nodes"]
        .as_array()
        .expect("snapshot nodes")
        .iter()
        .find(|node| predicate(node))
        .expect("semantic node")
}

/// Run `command` on the fixture's "Invoke me" button, and return the reference it accepted.
///
/// Windows may report a structure change in the fixture at any moment, and a later snapshot
/// then replaces the references of an earlier one. A stale reference is refused before
/// anything happens, so the button is observed again, as a client has to. Every other error
/// fails the test, and so does a reference that is stale every time.
async fn on_invoke_button(
    backend: &Windows,
    ctx: &Context,
    window_target: &NativeTarget,
    command: &str,
    mut arguments: Value,
) -> (NativeTarget, Value) {
    const ATTEMPTS: usize = 5;
    for attempt in 1..=ATTEMPTS {
        let snapshot = backend
            .execute(ctx, "ui.snapshot", &json!({"_target":window_target}))
            .await
            .expect("snapshot of the fixture window");
        let target = native_ref(find_node(&snapshot, |node| {
            node["role"] == "button" && node["name"] == "Invoke me"
        }));
        arguments["_target"] = json!(target);
        match backend.execute(ctx, command, &arguments).await {
            Ok(output) => return (target, output),
            Err(error) if error.code == ErrorCode::StaleReference && attempt < ATTEMPTS => {
                eprintln!("{command}: attempt {attempt} had a stale reference: {error:?}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => panic!("{command} on the fixture button: {error:?}"),
        }
    }
    unreachable!("the last attempt returns or fails")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_win32_fixture_exercises_uia_without_pixel_fallback() {
    // Keep UIA bounding rectangles and Win32 point ownership in the same physical-pixel
    // coordinate space. This must happen before the fixture creates any HWND.
    // SAFETY: process DPI awareness is configured once at test startup before GUI creation.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
        .expect("native UIA fixture requires per-monitor-v2 DPI awareness");
    let (fixture, hwnd, title) = start_fixture();
    let artifacts = std::env::temp_dir().join(format!("semwright-uia-native-{}", unique_id()));
    let backend = Windows::new(&artifacts).expect("Windows backend");
    let ctx = context();

    let windows = backend
        .execute(&ctx, "window.list", &json!({}))
        .await
        .expect("window enumeration");
    let row = windows["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .find(|row| row["title"] == title)
        .expect("fixture window");
    let window_target = native_ref(row);

    let (snapshot, hit_point) =
        snapshot_with_owned_hit_point(&backend, &ctx, &window_target, hwnd).await;
    assert_eq!(snapshot["partial"], false);

    let registry = Registry::builtin().expect("registry");
    registry
        .validate_output("ui.snapshot", &with_public_refs(&snapshot))
        .expect("a window snapshot keeps the published contract");
    let of_application = backend
        .execute(
            &ctx,
            "ui.snapshot",
            &json!({"app":format!("pid:{}", std::process::id())}),
        )
        .await
        .expect("snapshot of one application");
    find_node(&of_application, |node| {
        node["role"] == "button" && node["name"] == "Invoke me"
    });
    registry
        .validate_output("ui.snapshot", &with_public_refs(&of_application))
        .expect("an application snapshot keeps the published contract");

    let button = find_node(&snapshot, |node| {
        node["role"] == "button" && node["name"] == "Invoke me"
    });
    assert!(
        button["actions"]
            .as_array()
            .is_some_and(|actions| actions.iter().any(|action| action == "click"))
    );

    let (_, inspected) =
        on_invoke_button(&backend, &ctx, &window_target, "ui.inspect", json!({})).await;
    assert_eq!(inspected["node"]["name"], "Invoke me");
    assert_eq!(inspected["semantic_coverage"], "exact_ref");

    if let Some((hit_x, hit_y)) = hit_point {
        let hit = backend
            .execute(
                &ctx,
                "ui.hit_test",
                &json!({"x":i64::from(hit_x),"y":i64::from(hit_y)}),
            )
            .await
            .expect("native UIA hit-test");
        assert_eq!(hit["node"]["name"], "Invoke me");
        assert_eq!(hit["semantic_coverage"], "native_hit_test");
    } else {
        assert!(
            hosted_arm64_occlusion_allowed(),
            "only the GitHub-hosted ARM64 noninteractive runner may report physical occlusion"
        );
    }

    let (button_target, _) = on_invoke_button(
        &backend,
        &ctx,
        &window_target,
        "ui.invoke",
        json!({"action":"click"}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    let refreshed = backend
        .execute(&ctx, "ui.snapshot", &json!({"_target":window_target}))
        .await
        .expect("snapshot after invoke");
    let edit = find_node(&refreshed, |node| {
        node["role"] == "text"
            && node["facets"]["text"]["password"] != true
            && node["actions"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|action| action == "set_text"))
    });
    let edit_target = native_ref(edit);
    let text = backend
        .execute(&ctx, "ui.read_text", &json!({"_target":edit_target}))
        .await
        .expect("ValuePattern read");
    assert_eq!(text["text"], "invoked");

    let password = find_node(&refreshed, |node| {
        node["facets"]["text"]["password"] == true
    });
    assert_eq!(password["name"], "");
    let password_target = native_ref(password);
    let denied = backend
        .execute(&ctx, "ui.read_text", &json!({"_target":password_target}))
        .await
        .expect_err("password text must stay protected");
    assert_eq!(denied.code, ErrorCode::PolicyDenied);

    references_outlive_a_window_of_another_program(&backend, &ctx, &window_target).await;

    // A control approved under one name is not acted on once it has another.
    let named = native_ref(find_node(&refreshed, |node| {
        node["role"] == "button" && node["name"] == "Invoke me"
    }));
    // SAFETY: the button is a child of the live fixture window, and the text is static.
    unsafe {
        let button = FindWindowExW(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            None,
            w!("BUTTON"),
            w!("Invoke me"),
        )
        .expect("fixture button");
        SetWindowTextW(button, w!("Something else")).expect("rename the button");
    }
    let renamed = backend
        .execute(
            &ctx,
            "ui.invoke",
            &json!({"_target":named,"action":"click"}),
        )
        .await
        .expect_err("a renamed control must be observed again");
    assert_eq!(renamed.code, ErrorCode::StaleReference);

    // SAFETY: hwnd came from the live fixture and WM_CLOSE is a standard async message.
    unsafe {
        PostMessageW(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        )
    }
    .expect("close fixture");
    fixture.join().expect("fixture thread");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stale = backend
        .validate(&button_target)
        .await
        .expect_err("destroyed UIA ref must be stale");
    assert_eq!(stale.code, ErrorCode::StaleReference);

    backend.shutdown().await.expect("shutdown backend");
    std::fs::remove_dir_all(&artifacts).expect("remove private artifact directory");
}

/// Runs in a process of its own, started by `references_outlive_a_window_of_another_program`.
#[test]
#[ignore = "opens and closes a window for another test"]
fn a_window_that_opens_and_closes() {
    let (fixture, hwnd, _) = start_fixture();
    thread::sleep(Duration::from_millis(500));
    // SAFETY: hwnd came from the live fixture and WM_CLOSE is a standard async message.
    unsafe {
        PostMessageW(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        )
    }
    .expect("close fixture");
    fixture.join().expect("fixture thread");
}

/// A window of another program opens and closes, and a reference to the fixture still works.
///
/// Windows may report a change in the fixture itself at any moment, which rightly ends its
/// references, so one quiet attempt is enough. A closing window used to end them every time.
async fn references_outlive_a_window_of_another_program(
    backend: &Windows,
    ctx: &Context,
    window_target: &NativeTarget,
) {
    const ATTEMPTS: usize = 5;
    for _ in 0..ATTEMPTS {
        let snapshot = backend
            .execute(ctx, "ui.snapshot", &json!({"_target":window_target}))
            .await
            .expect("snapshot of the fixture window");
        let button = native_ref(find_node(&snapshot, |node| {
            node["role"] == "button" && node["name"] == "Invoke me"
        }));
        let closed = std::process::Command::new(std::env::current_exe().expect("test program"))
            .args(["--ignored", "--exact", "a_window_that_opens_and_closes"])
            .status()
            .expect("start the other program");
        assert!(closed.success(), "the other program failed: {closed}");
        tokio::time::sleep(Duration::from_millis(500)).await;
        match backend.validate(&button).await {
            Ok(_) => return,
            Err(error) => assert_eq!(error.code, ErrorCode::StaleReference),
        }
    }
    panic!("a window of another program that closed ended the references every time");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an unlocked disposable Windows desktop"]
async fn interactive_windows_input_pointer_clipboard_and_focus_drift() {
    require_interactive_certification_session();
    // SAFETY: configure DPI awareness before this test creates any HWND.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
        .expect("interactive fixture requires per-monitor-v2 DPI awareness");

    let (fixture, hwnd, title) = start_fixture();
    let artifacts =
        std::env::temp_dir().join(format!("semwright-windows-interactive-{}", unique_id()));
    let backend = Windows::new(&artifacts).expect("Windows backend");
    let ctx = context();

    let windows = backend
        .execute(&ctx, "window.list", &json!({}))
        .await
        .expect("interactive window enumeration");
    let row = windows["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .find(|row| row["title"] == title)
        .expect("interactive fixture window");
    let window_target = native_ref(row);

    let snapshot = backend
        .execute(
            &ctx,
            "ui.snapshot",
            &json!({"_target":window_target.clone()}),
        )
        .await
        .expect("interactive UIA snapshot");
    let edit = find_node(&snapshot, |node| {
        node["role"] == "text"
            && node["facets"]["text"]["password"] != true
            && node["actions"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|action| action == "set_text"))
    });
    let password = find_node(&snapshot, |node| node["facets"]["text"]["password"] == true);
    let edit_target = native_ref(edit);
    let password_target = native_ref(password);

    focus_fixture_control(&backend, hwnd, ID_EDIT, &edit_target).await;
    let unicode = "Semwright ✓ ñ 漢";
    backend
        .execute(
            &ctx,
            "input.type",
            &json!({"_target":edit_target.clone(),"text":unicode}),
        )
        .await
        .expect("Unicode SendInput into focused edit");
    tokio::time::sleep(Duration::from_millis(120)).await;
    let typed = backend
        .execute(
            &ctx,
            "ui.read_text",
            &json!({"_target":edit_target.clone()}),
        )
        .await
        .expect("read Unicode typed text");
    assert_eq!(typed["text"], unicode);

    focus_fixture_control(&backend, hwnd, ID_PASSWORD, &password_target).await;
    let drift = backend
        .execute(
            &ctx,
            "input.type",
            &json!({"_target":edit_target.clone(),"text":"must-not-type"}),
        )
        .await
        .expect_err("focus drift must refuse synthetic typing");
    assert_eq!(drift.code, ErrorCode::Conflict);

    backend
        .execute(
            &ctx,
            "window.focus",
            &json!({"_target":window_target.clone()}),
        )
        .await
        .expect("focus fixture top-level window");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut original_cursor = POINT::default();
    // SAFETY: original_cursor is writable local storage.
    unsafe { GetCursorPos(&mut original_cursor) }.expect("read original cursor position");
    let (button_x, button_y) = fixture_button_points(hwnd)[0];
    // SAFETY: coordinates are inside the live fixture button.
    unsafe { SetCursorPos(button_x, button_y) }.expect("position cursor over fixture button");
    let click = json!({"_target":window_target.clone(),"button":"left"});
    let moved_by_someone_else = backend
        .execute(&ctx, "pointer.click", &click)
        .await
        .expect_err("a pointer this session did not place must not click");
    assert_eq!(moved_by_someone_else.code, ErrorCode::StaleReference);
    backend
        .execute(
            &ctx,
            "pointer.move",
            &json!({"_target":window_target.clone(),"dx":1,"dy":1}),
        )
        .await
        .expect("place the pointer inside the fixture button");
    backend
        .execute(&ctx, "pointer.click", &click)
        .await
        .expect("synthetic pointer click");
    tokio::time::sleep(Duration::from_millis(120)).await;
    let invoked = backend
        .execute(
            &ctx,
            "ui.read_text",
            &json!({"_target":edit_target.clone()}),
        )
        .await
        .expect("read text after pointer click");
    assert_eq!(invoked["text"], "invoked");

    let mut before_move = POINT::default();
    // SAFETY: before_move is writable local storage.
    unsafe { GetCursorPos(&mut before_move) }.expect("read pointer before relative move");
    backend
        .execute(
            &ctx,
            "pointer.move",
            &json!({"_target":window_target.clone(),"dx":17,"dy":9}),
        )
        .await
        .expect("relative pointer movement");
    tokio::time::sleep(Duration::from_millis(80)).await;
    let mut after_move = POINT::default();
    // SAFETY: after_move is writable local storage.
    unsafe { GetCursorPos(&mut after_move) }.expect("read pointer after relative move");
    assert_ne!(
        (after_move.x, after_move.y),
        (before_move.x, before_move.y),
        "pointer.move must change the physical cursor position"
    );
    // SAFETY: restore the user's cursor inside the disposable certification session.
    let _ = unsafe { SetCursorPos(original_cursor.x, original_cursor.y) };

    let clipboard_text = "Semwright clipboard ✓ ñ 漢";
    backend
        .execute(&ctx, "clipboard.write", &json!({"text":clipboard_text}))
        .await
        .expect("clipboard write");
    let clipboard = backend
        .execute(&ctx, "clipboard.read", &json!({"max_bytes":1024}))
        .await
        .expect("clipboard read");
    assert_eq!(clipboard["text"], clipboard_text);
    let bounded = backend
        .execute(&ctx, "clipboard.read", &json!({"max_bytes":4}))
        .await
        .expect_err("clipboard read must honor caller byte budget");
    assert_eq!(bounded.code, ErrorCode::ResourceExhausted);

    // SAFETY: hwnd belongs to the live fixture and WM_CLOSE is a standard async message.
    unsafe {
        PostMessageW(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        )
    }
    .expect("close interactive fixture");
    fixture.join().expect("interactive fixture thread");
    backend
        .shutdown()
        .await
        .expect("shutdown interactive backend");
    std::fs::remove_dir_all(&artifacts).expect("remove interactive artifact directory");
}
