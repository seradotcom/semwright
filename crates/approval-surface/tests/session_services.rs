//! What happens to the surface when the desktop services it relies on fail or leave. Run with
//! Xvfb and dbus-daemon installed:
//! `cargo test -p semwright-approval-surface --test session_services -- --ignored`
//!
//! The services are the test's own, so that it can make them fail.
#![cfg(target_os = "linux")]
use semwright_approval_surface::{Desktop, DesktopEvent};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::channel,
    },
    thread::sleep,
    time::{Duration, Instant},
};
use zbus::{
    blocking::{Connection, connection::Builder},
    fdo,
    message::Header,
    zvariant::{OwnedObjectPath, Value},
};

const PORTAL: &str = "/org/freedesktop/portal/desktop";

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start a program that prints a line once it is ready, and return that line.
fn start(program: &str, arguments: &[&str]) -> (Running, String) {
    let mut child = Command::new(program)
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(!line.is_empty(), "{program} did not start");
    (Running(child), line.trim().to_owned())
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < until, "{what} did not happen");
        sleep(Duration::from_millis(20));
    }
}

/// GNOME's idle monitor, with someone always at the computer.
struct Monitor {
    broken: Arc<AtomicBool>,
}

#[zbus::interface(name = "org.gnome.Mutter.IdleMonitor")]
impl Monitor {
    fn get_idletime(&self) -> fdo::Result<u64> {
        if self.broken.load(Ordering::Relaxed) {
            return Err(fdo::Error::Failed("broken".into()));
        }
        Ok(0)
    }
}

/// The same with nobody there, so that the surface waits for its signal.
struct QuietMonitor;

#[zbus::interface(name = "org.gnome.Mutter.IdleMonitor")]
impl QuietMonitor {
    fn get_idletime(&self) -> u64 {
        60_000
    }
    fn add_user_active_watch(&self) -> u32 {
        1
    }
}

fn monitor(monitor: impl zbus::object_server::Interface) -> Connection {
    let bus = Builder::session().unwrap();
    bus.serve_at("/org/gnome/Mutter/IdleMonitor/Core", monitor)
        .unwrap()
        .name("org.gnome.Mutter.IdleMonitor")
        .unwrap()
        .build()
        .unwrap()
}

/// A portal that refuses the first shortcut and any session name it has seen before.
#[derive(Default)]
struct Shortcuts {
    seen: HashSet<String>,
    refuses: Arc<AtomicBool>,
}

async fn answer(
    bus: &zbus::Connection,
    header: &Header<'_>,
    options: &HashMap<String, Value<'_>>,
    refused: bool,
    results: HashMap<&str, Value<'_>>,
) -> OwnedObjectPath {
    let caller = header.sender().unwrap().trim_start_matches(':');
    let token: &str = options["handle_token"].downcast_ref().unwrap();
    let place = format!("{PORTAL}/request/{}/{token}", caller.replace('.', "_"));
    let place = OwnedObjectPath::try_from(place).unwrap();
    let body = (u32::from(refused), results);
    let request = "org.freedesktop.portal.Request";
    bus.emit_signal(None::<&str>, &place, request, "Response", &body)
        .await
        .unwrap();
    place
}

#[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
impl Shortcuts {
    async fn create_session(
        &mut self,
        options: HashMap<String, Value<'_>>,
        #[zbus(connection)] bus: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<OwnedObjectPath> {
        let token: &str = options["session_handle_token"].downcast_ref().unwrap();
        if !self.seen.insert(token.to_owned()) {
            return Err(fdo::Error::Failed("the session exists".into()));
        }
        let session = format!("{PORTAL}/session/test/{token}");
        let results = HashMap::from([("session_handle", session.into())]);
        Ok(answer(bus, &header, &options, false, results).await)
    }
    async fn bind_shortcuts(
        &self,
        _session: OwnedObjectPath,
        _shortcuts: Vec<(String, HashMap<String, Value<'_>>)>,
        _window: &str,
        options: HashMap<String, Value<'_>>,
        #[zbus(connection)] bus: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> OwnedObjectPath {
        let keys = HashMap::from([("trigger_description", Value::from("Super+F9"))]);
        let results = HashMap::from([("shortcuts", vec![("stop", keys)].into())]);
        let refused = self.refuses.swap(false, Ordering::Relaxed);
        answer(bus, &header, &options, refused, results).await
    }
}

/// Where a portal is told who asks.
struct Registry;

#[zbus::interface(name = "org.freedesktop.host.portal.Registry")]
impl Registry {
    fn register(&self, application: &str, _options: HashMap<String, Value<'_>>) {
        assert_eq!(application, "io.github.seradotcom.Semwright");
    }
}

fn portal(refuses: &Arc<AtomicBool>) -> Connection {
    let portal = older_portal(refuses);
    portal.object_server().at(PORTAL, Registry).unwrap();
    portal
}

/// A portal without a register, as before version 1.20.
fn older_portal(refuses: &Arc<AtomicBool>) -> Connection {
    let shortcuts = Shortcuts {
        refuses: refuses.clone(),
        ..Default::default()
    };
    Builder::session()
        .unwrap()
        .serve_at(PORTAL, shortcuts)
        .unwrap()
        .name("org.freedesktop.portal.Desktop")
        .unwrap()
        .build()
        .unwrap()
}

/// Ask until the shortcut is there, as a refusal leaves no trace.
fn get_shortcut(desktop: &Desktop) {
    wait_until("the shortcut", || {
        desktop.request_shortcut();
        sleep(Duration::from_millis(100));
        desktop.shortcut().as_deref() == Some("Super+F9")
    });
}

#[test]
#[ignore = "needs Xvfb and dbus-daemon"]
fn services_that_fail_are_reported_and_tried_again() {
    let (_bus, address) = start("dbus-daemon", &["--session", "--nofork", "--print-address"]);
    let (_screen, display) = start("Xvfb", &["-displayfd", "1"]);
    // SAFETY: this is the only test in this program, and no other thread is running yet.
    unsafe {
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", address);
        std::env::set_var("DISPLAY", format!(":{display}"));
        // A Wayland session whose desktop has no layer shell, like GNOME's: there the surface
        // leaves the shortcut and the person's input to these services.
        std::env::set_var("WAYLAND_DISPLAY", "not-there");
    }
    let broken = Arc::new(AtomicBool::new(false));
    let working = || Monitor {
        broken: broken.clone(),
    };
    let watched = monitor(working());
    let refuses = Arc::new(AtomicBool::new(true));
    let shortcuts = portal(&refuses);
    let (sender, events) = channel();
    let desktop = Desktop::start(move |event| {
        let _ = sender.send(event);
    })
    .unwrap();
    let noticed = || {
        let _ = events.try_iter().count();
        let event = events.recv_timeout(Duration::from_secs(5));
        assert_eq!(event, Ok(DesktopEvent::PersonInput));
        assert!(desktop.reports_person_input());
    };
    noticed();

    // One error is reported, and does not end it.
    broken.store(true, Ordering::Relaxed);
    wait_until("the report", || !desktop.reports_person_input());
    broken.store(false, Ordering::Relaxed);
    wait_until("the recovery", || desktop.reports_person_input());
    noticed();

    // Nor does losing the monitor while waiting for a signal that will never come.
    watched.close().unwrap();
    let quiet = monitor(QuietMonitor);
    wait_until("the quiet", || desktop.reports_person_input());
    sleep(Duration::from_millis(500));
    assert!(desktop.reports_person_input());
    quiet.close().unwrap();
    wait_until("the report", || !desktop.reports_person_input());
    let _watched = monitor(working());
    noticed();

    // Refused at first; asking again works.
    desktop.request_shortcut();
    wait_until("the refusal", || !refuses.load(Ordering::Relaxed));
    sleep(Duration::from_millis(200));
    assert_eq!(desktop.shortcut(), None);
    get_shortcut(&desktop);
    // Asking while it stands changes nothing.
    desktop.request_shortcut();
    sleep(Duration::from_millis(200));
    assert!(desktop.shortcut_registered());

    // The desktop closes the session.
    let session = |number: u32| format!("{PORTAL}/session/test/semwright_{number}");
    let details = HashMap::<&str, Value<'_>>::new();
    let close = |number| {
        let interface = "org.freedesktop.portal.Session";
        let closed = shortcuts.emit_signal(
            None::<&str>,
            session(number).as_str(),
            interface,
            "Closed",
            &(&details,),
        );
        closed.unwrap();
    };
    // Another one's end is not this one's.
    close(0);
    sleep(Duration::from_millis(200));
    assert!(desktop.shortcut_registered());
    close(1);
    wait_until("the end of the shortcut", || desktop.shortcut().is_none());
    get_shortcut(&desktop);

    // The portal leaves, and another takes its place.
    shortcuts.close().unwrap();
    wait_until("the end of the shortcut", || desktop.shortcut().is_none());
    let older = older_portal(&refuses);
    refuses.store(true, Ordering::Relaxed);
    desktop.request_shortcut();
    sleep(Duration::from_millis(300));
    // It was not even asked, so nobody sees a window about a shortcut that cannot work.
    assert!(refuses.swap(false, Ordering::Relaxed));
    older.close().unwrap();
    let _shortcuts = portal(&refuses);
    get_shortcut(&desktop);

    let ending = Instant::now();
    drop(desktop);
    assert!(ending.elapsed() < Duration::from_secs(1));
}
