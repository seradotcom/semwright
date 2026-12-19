//! Desktop composition ONLY. The broker, policy and protocols are shared.
#[cfg(any(target_os = "macos", target_os = "windows"))]
use semwright_adapters::blender::Blender;
use semwright_adapters::chromium::BrowserConfig;
use semwright_platform_api::DesktopHost;
use semwright_platform_common::{Application, fake::FakeDesktop};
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
    filesystem_grants: Vec<FilesystemGrant>,
    s: Option<PathBuf>,
    e: Option<PathBuf>,
) -> Result<DesktopHost> {
    semwright_platform_linux::bootstrap(r, state, a, b, filesystem_grants, s, e).await
}

#[cfg(target_os = "macos")]
async fn native(
    r: &Path,
    _state: &Path,
    a: BTreeMap<String, Application>,
    b: BrowserConfig,
    _filesystem_grants: Vec<FilesystemGrant>,
    _s: Option<PathBuf>,
    e: Option<PathBuf>,
) -> Result<DesktopHost> {
    if !a.is_empty() || !b.executable.as_os_str().is_empty() || !b.sha256.is_empty() {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Configured application/Chromium launch is currently available only on Linux",
        ));
    }
    let mut host = DesktopHost {
        backends: vec![Arc::new(
            semwright_platform_macos::Macos::new(&r.join("artifacts")).await?,
        )],
        environment: serde_json::json!({"os":"macos","native_api":"public","minimum_os":"14.0","application_launch":"unavailable","linux_application_adapter_launch":"unavailable","third_party_driver_sandbox":"unavailable_fail_closed"}),
        keepalive: Box::new(()),
    };
    // macOS has no peer-credentialed Blender socket; the add-on uses authenticated loopback.
    host.backends.push(Arc::new(Blender::new(None, e)));
    Ok(host)
}

#[cfg(target_os = "windows")]
async fn native(
    r: &Path,
    _state: &Path,
    a: BTreeMap<String, Application>,
    b: BrowserConfig,
    filesystem_grants: Vec<FilesystemGrant>,
    _s: Option<PathBuf>,
    e: Option<PathBuf>,
) -> Result<DesktopHost> {
    if !a.is_empty() {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Configured application launch is currently available only on Linux",
        ));
    }
    let principal = semwright_platform_services::current_principal()?;
    let browser_configured = !b.executable.as_os_str().is_empty();
    // Same contract as Linux: disabled until the owner pins an executable and digest; the
    // backend owns a disposable profile and a loopback CDP endpoint, never the user's browser.
    let chromium = semwright_adapters::chromium::Chromium::new_with_grants(
        b,
        r.join("browser"),
        &filesystem_grants,
    )?;
    let mut host = DesktopHost {
        backends: vec![
            Arc::new(semwright_platform_windows::Windows::new(
                &r.join("artifacts"),
            )?),
            Arc::new(chromium),
        ],
        environment: serde_json::json!({
            "os":"windows","native_api":"public","minimum_os":"Windows 11",
            "identity":principal,"interactive_session":"required_for_desktop_actions",
            "uia":"actor_thread","send_input":"uipi_respected","capture":"wgc_system_picker_bounded_readback",
            "browser_cdp":if browser_configured {"owner_pinned_private_profile"} else {"disabled_until_configured"},
            "third_party_driver_sandbox":"unavailable_fail_closed"
        }),
        keepalive: Box::new(()),
    };
    // Windows has no Unix socket; the add-on uses authenticated loopback.
    host.backends.push(Arc::new(Blender::new(None, e)));
    Ok(host)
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
