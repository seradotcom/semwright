//! Connection ownership is part of the platform host lifetime.
use crate::{
    atspi::Atspi,
    bridge::{Gnome, Kwin},
    clipboard::Clipboard,
    hyprland::Hyprland,
    portal::Portal,
    sway::Sway,
    system::System,
    x11::X11,
};
use semwright_adapters::{
    blender::Blender,
    chromium::{BrowserConfig, Chromium},
};
use semwright_backend_api::Backend;
use semwright_platform_api::DesktopHost;
use semwright_platform_common::{Application, TextRecognition};
use semwright_policy::FilesystemGrant;
use semwright_types::{Error, ErrorCode, Result};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

pub async fn bootstrap(
    runtime: &Path,
    state: &Path,
    applications: BTreeMap<String, Application>,
    browser: BrowserConfig,
    text_recognition: TextRecognition,
    filesystem_grants: Vec<FilesystemGrant>,
    blender_socket: Option<PathBuf>,
    blender_endpoint: Option<PathBuf>,
) -> Result<DesktopHost> {
    let dbus = zbus::Connection::session().await.ok();
    let mut environment = crate::environment();
    let mut kwin = None;
    if let Some(connection) = &dbus {
        // Register our D-Bus object before acquiring the well-known name. zbus deliberately
        // warns about the opposite order because calls can arrive as soon as the name is owned.
        kwin = Some(Kwin::attach(connection).await?);
        connection.request_name("org.semwright.Broker").await.map_err(|_|Error::new(ErrorCode::Conflict,"Another real broker owns org.semwright.Broker, or the session bus denied the name"))?;
    }
    environment["broker_session_bus_owned"] = serde_json::json!(dbus.is_some());
    let mut backends: Vec<Arc<dyn Backend>> = vec![
        Arc::new(Atspi::default()),
        Arc::new(Sway::default()),
        Arc::new(Hyprland::default()),
        Arc::new(X11::default()),
        Arc::new(Gnome::new(dbus.clone())),
        Arc::new(Clipboard::default()),
        Arc::new(System::new(applications)?),
    ];
    if let Some(kwin) = kwin {
        backends.push(Arc::new(kwin));
    }
    backends.push(Arc::new(
        Portal::new(runtime.join("artifacts"), state.join("portal"))?
            .with_tesseract(text_recognition.tesseract)?,
    ));
    let blender_socket = blender_socket.unwrap_or_else(|| {
        runtime
            .parent()
            .unwrap_or(runtime)
            .join("semwright-blender/bridge.sock")
    });
    // The Unix socket (protocol 1) wins when present; otherwise the loopback endpoint file.
    backends.push(Arc::new(Blender::new(
        Some(blender_socket),
        blender_endpoint,
    )));
    backends.push(Arc::new(Chromium::new_with_grants(
        browser,
        runtime.join("browser"),
        &filesystem_grants,
    )?));
    Ok(DesktopHost {
        backends,
        environment,
        keepalive: Box::new(dbus),
    })
}
