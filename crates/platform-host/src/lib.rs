//! Desktop composition ONLY. The broker, policy and protocols are shared.
#[cfg(any(target_os = "macos", target_os = "windows"))]
use semwright_adapters::blender::Blender;
use semwright_adapters::chromium::BrowserConfig;
use semwright_platform_api::DesktopHost;
use semwright_platform_common::{Application, TextRecognition, fake::FakeDesktop};
use semwright_policy::FilesystemGrant;
use semwright_types::Result;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use semwright_types::{Error, ErrorCode};
use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
};

pub async fn bootstrap(
    fake: bool,
    runtime: &Path,
    state: &Path,
    applications: BTreeMap<String, Application>,
    browser: BrowserConfig,
    text_recognition: TextRecognition,
    filesystem_grants: Vec<FilesystemGrant>,
    blender_socket: Option<PathBuf>,
    blender_endpoint: Option<PathBuf>,
) -> Result<DesktopHost> {
    if fake {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let root_fixture_only = semwright_platform_services::current_uid() == 0;
        #[cfg(target_os = "windows")]
        let root_fixture_only = false;
        return Ok(DesktopHost {
            backends: vec![Arc::new(FakeDesktop::new())],
            environment: serde_json::json!({"os":std::env::consts::OS,"fake":true,"broker_session_bus_owned":false,"root_fixture_only":root_fixture_only}),
            keepalive: Box::new(()),
        });
    }
    let mut host = native(
        runtime,
        state,
        applications,
        browser,
        text_recognition,
        filesystem_grants,
        blender_socket,
        blender_endpoint,
    )
    .await?;
    host.environment["root_fixture_only"] = serde_json::json!(false);
    Ok(host)
}

#[cfg(target_os = "linux")]
async fn native(
    r: &Path,
    state: &Path,
    a: BTreeMap<String, Application>,
    b: BrowserConfig,
    t: TextRecognition,
    filesystem_grants: Vec<FilesystemGrant>,
    s: Option<PathBuf>,
    e: Option<PathBuf>,
) -> Result<DesktopHost> {
    semwright_platform_linux::bootstrap(r, state, a, b, t, filesystem_grants, s, e).await
}

/// Windows and macOS read text with the system OCR; a pinned Tesseract there would be ignored,
/// so it is refused instead.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn reject_external_recognizer(t: &TextRecognition) -> Result<()> {
    if t.tesseract.is_some() {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "text_recognition.tesseract is used only on Linux; this system reads text with its own OCR",
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn native(
    r: &Path,
    _state: &Path,
    a: BTreeMap<String, Application>,
    b: BrowserConfig,
    t: TextRecognition,
    _filesystem_grants: Vec<FilesystemGrant>,
    _s: Option<PathBuf>,
    e: Option<PathBuf>,
) -> Result<DesktopHost> {
    reject_external_recognizer(&t)?;
    reject_browser_adapter(&b)?;
    let launch = application_launch(&a);
    let mut backends: Vec<Arc<dyn semwright_backend_api::Backend>> = vec![Arc::new(
        semwright_platform_macos::Macos::new(&r.join("artifacts")).await?,
    )];
    if !a.is_empty() {
        backends.push(Arc::new(semwright_platform_common::launch::Launcher::new(
            a,
        )?));
    }
    // macOS has no peer-credentialed Blender socket; the add-on uses authenticated loopback.
    backends.push(Arc::new(Blender::new(None, e)));
    Ok(DesktopHost {
        backends,
        environment: serde_json::json!({"os":"macos","native_api":"public","minimum_os":"14.0","application_launch":launch,"linux_application_adapter_launch":"unavailable","third_party_driver_sandbox":"unavailable_fail_closed"}),
        keepalive: Box::new(()),
    })
}

#[cfg(target_os = "windows")]
async fn native(
    r: &Path,
    _state: &Path,
    a: BTreeMap<String, Application>,
    b: BrowserConfig,
    t: TextRecognition,
    filesystem_grants: Vec<FilesystemGrant>,
    _s: Option<PathBuf>,
    e: Option<PathBuf>,
) -> Result<DesktopHost> {
    reject_external_recognizer(&t)?;
    let launch = application_launch(&a);
    let principal = semwright_platform_services::current_principal()?;
    let browser_configured = !b.executable.as_os_str().is_empty();
    // Same contract as Linux: disabled until the owner pins an executable and digest; the
    // backend owns a disposable profile and a loopback CDP endpoint, never the user's browser.
    let chromium = semwright_adapters::chromium::Chromium::new_with_grants(
        b,
        r.join("browser"),
        &filesystem_grants,
    )?;
    let mut backends: Vec<Arc<dyn semwright_backend_api::Backend>> = vec![
        Arc::new(semwright_platform_windows::Windows::new(
            &r.join("artifacts"),
        )?),
        Arc::new(chromium),
    ];
    if !a.is_empty() {
        backends.push(Arc::new(semwright_platform_common::launch::Launcher::new(
            a,
        )?));
    }
    // Windows has no Unix socket; the add-on uses authenticated loopback.
    backends.push(Arc::new(Blender::new(None, e)));
    Ok(DesktopHost {
        backends,
        environment: serde_json::json!({
            "os":"windows","native_api":"public","minimum_os":"Windows 11","application_launch":launch,
            "identity":principal,"interactive_session":"required_for_desktop_actions",
            "uia":"actor_thread","send_input":"uipi_respected","capture":"wgc_system_picker_bounded_readback",
            "browser_cdp":if browser_configured {"owner_pinned_private_profile"} else {"disabled_until_configured"},
            "third_party_driver_sandbox":semwright_platform_services::sandbox_mechanism()
        }),
        keepalive: Box::new(()),
    })
}

/// The private Chromium CDP adapter (`[browser]`) runs on Linux and Windows only.
#[cfg(target_os = "macos")]
fn reject_browser_adapter(b: &BrowserConfig) -> Result<()> {
    if !b.executable.as_os_str().is_empty() || !b.sha256.is_empty() {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "The configured private Chromium browser adapter is currently available only on Linux and Windows",
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn application_launch(a: &BTreeMap<String, Application>) -> &'static str {
    if a.is_empty() {
        "not_configured"
    } else {
        "owner_allowlist"
    }
}

#[cfg(target_os = "linux")]
pub fn run<F: Future<Output = Result<()>> + Send + 'static>(
    runtime: tokio::runtime::Runtime,
    f: F,
) -> Result<()> {
    runtime.block_on(f)
}
#[cfg(target_os = "macos")]
pub fn run<F: Future<Output = Result<()>> + Send + 'static>(
    runtime: tokio::runtime::Runtime,
    f: F,
) -> Result<()> {
    semwright_platform_macos::transport::run(runtime, f)
}
#[cfg(target_os = "windows")]
pub fn run<F: Future<Output = Result<()>> + Send + 'static>(
    runtime: tokio::runtime::Runtime,
    f: F,
) -> Result<()> {
    runtime.block_on(f)
}
