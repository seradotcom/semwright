//! The card on GNOME's own compositor, without a screen, and the desktop services it uses. Run
//! with mutter, dbus-daemon and foot installed:
//! `cargo test -p semwright-approval-surface --test gnome_display -- --ignored`
//!
//! Only mutter is real. The portal, which shows the person windows, is played by the test.
#![cfg(target_os = "linux")]
use semwright_approval_surface::{CardContent, ClickProof, Desktop, DesktopEvent, Indicator};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, channel},
    },
    thread::sleep,
    time::{Duration, Instant},
};
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat, MapState};
use zbus::{
    Connection, ObjectPath, OwnedObjectPath, OwnedVariant, Proxy, Variant, block_on,
    connection::Builder,
    message::Header,
    object_server::SignalEmitter,
    proxy::{Builder as ProxyBuilder, CacheProperties},
};

const SCREEN: (i32, i32) = (1280, 800);
const PORTAL: &str = "/org/freedesktop/portal/desktop";
const SESSION: &str = "/org/freedesktop/portal/desktop/session/test/semwright";

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if let Some(found) = ready() {
            return found;
        }
        sleep(Duration::from_millis(50));
    }
    panic!("{what} did not come");
}

/// A portal that answers every request with yes.
struct Settings;

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl Settings {
    fn read(&self, place: &str, key: &str) -> Variant<'static> {
        assert_eq!((place, key), ("org.freedesktop.appearance", "color-scheme"));
        Variant::Variant(Box::new(Variant::U32(1)))
    }
}

struct Shortcuts;

/// Where a portal is told who asks.
struct Registry;

#[zbus::interface(name = "org.freedesktop.host.portal.Registry")]
impl Registry {
    fn register(&self, application: &str, _options: HashMap<String, Variant<'_>>) {
        assert_eq!(application, "io.github.seradotcom.Semwright");
    }
}

/// What a request answers with, sent as a portal does.
async fn answer(
    connection: &Connection,
    header: &Header<'_>,
    options: &HashMap<String, Variant<'_>>,
    results: HashMap<&str, Variant<'_>>,
) -> OwnedObjectPath {
    let caller = header.sender().unwrap().trim_start_matches(':');
    let token: &str = options["handle_token"].downcast_ref().unwrap();
    let place = format!("{PORTAL}/request/{}/{token}", caller.replace('.', "_"));
    let place = OwnedObjectPath::try_from(place).unwrap();
    connection
        .emit_signal(
            header.sender().map(|name| name.to_owned()),
            &place,
            "org.freedesktop.portal.Request",
            "Response",
            &(0u32, results),
        )
        .await
        .unwrap();
    place
}

type Wanted<'a> = Vec<(String, HashMap<String, Variant<'a>>)>;

#[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
impl Shortcuts {
    async fn create_session(
        &self,
        options: HashMap<String, Variant<'_>>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> OwnedObjectPath {
        let results = HashMap::from([("session_handle", SESSION.into())]);
        answer(connection, &header, &options, results).await
    }
    async fn bind_shortcuts(
        &self,
        session: ObjectPath<'_>,
        shortcuts: Wanted<'_>,
        _window: &str,
        options: HashMap<String, Variant<'_>>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> OwnedObjectPath {
        assert_eq!(session.as_str(), SESSION);
        let (id, details) = &shortcuts[0];
        let keys: &str = details["preferred_trigger"].downcast_ref().unwrap();
        assert_eq!((id.as_str(), keys), ("stop", "CTRL+ALT+SHIFT+s"));
        let shown = HashMap::from([("trigger_description", Variant::from("Super+F9"))]);
        let results = HashMap::from([("shortcuts", vec![("stop", shown)].into())]);
        answer(connection, &header, &options, results).await
    }
    #[zbus(signal)]
    async fn activated(
        emitter: &SignalEmitter<'_>,
        session: ObjectPath<'_>,
        id: &str,
        time: u64,
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<()>;
}

/// The part of a panel that status icons are offered to.
struct Watcher(std::sync::mpsc::SyncSender<String>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, item: String) {
        let _ = self.0.try_send(item);
    }
}

/// The status icon as a panel uses it.
struct Icon<'a> {
    item: Proxy<'a>,
    menu: Proxy<'a>,
}

type Properties = HashMap<String, OwnedVariant>;

impl<'a> Icon<'a> {
    fn new(bus: &Connection, name: String) -> Self {
        let item = ProxyBuilder::new(bus)
            .destination(name.clone())
            .path("/StatusNotifierItem")
            .interface("org.kde.StatusNotifierItem")
            .cache_properties(CacheProperties::No);
        let item: Proxy<'_> = block_on(item.build()).unwrap();
        let menu: OwnedObjectPath = block_on(item.get_property("Menu")).unwrap();
        let menu = block_on(Proxy::new(bus, name, menu, "com.canonical.dbusmenu")).unwrap();
        Self { item, menu }
    }
    /// The number and label of each item. The line between them has no label.
    fn labels(&self) -> Vec<(i32, String)> {
        let names: &[&str] = &[];
        let (_, (root, _, items)): (u32, (i32, Properties, Vec<OwnedVariant>)) =
            block_on(self.menu.call("GetLayout", &(0, -1, names))).unwrap();
        assert_eq!(root, 0);
        items
            .into_iter()
            .map(|item| {
                let (number, about, _): (i32, Properties, Vec<OwnedVariant>) =
                    item.try_into().unwrap();
                let label = about
                    .get("label")
                    .map_or("", |label| label.downcast_ref().unwrap());
                (number, label.to_owned())
            })
            .collect()
    }
    fn click(&self, item: i32) {
        let event = (item, "clicked", Variant::from(0), 0u32);
        block_on(self.menu.call::<_, _, ()>("Event", &event)).unwrap();
    }
}

/// The color near the card's left edge, half way down.
fn card_color() -> [u8; 3] {
    let (x, screen) = x11rb::connect(None).unwrap();
    let root = x11rb::connection::Connection::setup(&x).roots[screen].root;
    let windows = x.query_tree(root).unwrap().reply().unwrap().children;
    let (card, size) = windows
        .into_iter()
        .filter_map(|window| {
            let about = x.get_window_attributes(window).ok()?.reply().ok()?;
            let size = x.get_geometry(window).ok()?.reply().ok()?;
            let card = about.map_state == MapState::VIEWABLE && size.width == 440;
            card.then_some((window, size))
        })
        .next()
        .expect("the card's window");
    let middle = (size.height / 2) as i16;
    let image = x.get_image(ImageFormat::Z_PIXMAP, card, 5, middle, 1, 1, !0);
    let image = image.unwrap().reply().unwrap().data;
    [image[0], image[1], image[2]]
}

/// The mouse and keyboard, through GNOME's remote control.
struct Hands(Proxy<'static>);

impl Hands {
    fn new(bus: &Connection) -> Self {
        let name = "org.gnome.Mutter.RemoteDesktop";
        let desktop = Proxy::new(bus, name, "/org/gnome/Mutter/RemoteDesktop", name);
        let desktop = block_on(desktop).unwrap();
        let session: OwnedObjectPath = block_on(desktop.call("CreateSession", &())).unwrap();
        let hands = Proxy::new(bus, name, session, "org.gnome.Mutter.RemoteDesktop.Session");
        let hands = block_on(hands).unwrap();
        block_on(hands.call::<_, _, ()>("Start", &())).unwrap();
        Self(hands)
    }
    fn go(&self, x: i32, y: i32) {
        for step in [(-5000.0, -5000.0), (f64::from(x), f64::from(y))] {
            let moved = self
                .0
                .call::<_, _, ()>("NotifyPointerMotionRelative", &step);
            block_on(moved).unwrap();
            sleep(Duration::from_millis(60));
        }
    }
    fn button(&self, down: bool) {
        let button = (0x110i32, down);
        block_on(self.0.call::<_, _, ()>("NotifyPointerButton", &button)).unwrap();
        sleep(Duration::from_millis(60));
    }
    fn click(&self, (x, y): (i32, i32)) {
        self.go(x, y);
        self.button(true);
        self.button(false);
    }
    fn key(&self, code: u32) {
        for down in [true, false] {
            let key = (code, down);
            block_on(self.0.call::<_, _, ()>("NotifyKeyboardKeycode", &key)).unwrap();
            sleep(Duration::from_millis(30));
        }
    }
}

fn presses(events: &Receiver<DesktopEvent>) -> Vec<DesktopEvent> {
    sleep(Duration::from_millis(200));
    events
        .try_iter()
        .filter(|event| *event != DesktopEvent::PersonInput)
        .collect()
}

fn run(program: &str, arguments: &[&str]) -> Running {
    let child = Command::new(program)
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    Running(child.unwrap())
}

#[test]
#[ignore = "needs mutter, dbus-daemon and foot"]
fn the_card_works_on_gnome_and_uses_its_services() {
    // Also those of the surface's own threads, which end no test by themselves.
    static PANICKED: AtomicBool = AtomicBool::new(false);
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        PANICKED.store(true, Ordering::Relaxed);
        usual(panic);
    }));
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path();
    let mut bus = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut address = String::new();
    BufReader::new(bus.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let _bus = Running(bus);
    // SAFETY: this is the only test in this program, and no other thread is running yet.
    unsafe {
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", address.trim());
        std::env::set_var("XDG_RUNTIME_DIR", folder);
        std::env::remove_var("DISPLAY");
        std::env::remove_var("WAYLAND_DISPLAY");
    }
    let monitor = format!("{}x{}", SCREEN.0, SCREEN.1);
    let log = folder.join("log");
    let output = std::fs::File::create(&log).unwrap();
    let desktop = Command::new("mutter")
        .args(["--headless", "--wayland", "--virtual-monitor", &monitor])
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .spawn();
    let _desktop = Running(desktop.unwrap());
    let named = |start: &str| {
        let files = std::fs::read_dir(folder).unwrap().flatten();
        files
            .filter_map(|file| file.file_name().into_string().ok())
            .find(|name| name.starts_with(start) && !name.ends_with(".lock"))
    };
    let wayland = wait_for("the desktop", || named("wayland-"));
    let access = wait_for("its X server", || named(".mutter-Xwaylandauth"));
    let display = wait_for("the X display", || {
        let log = std::fs::read_to_string(&log).ok()?;
        let (_, after) = log.split_once("public X11 display ")?;
        Some(after.split_once(',')?.0.to_owned())
    });
    // SAFETY: as above; the programs started so far are other processes.
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", wayland);
        std::env::set_var("XAUTHORITY", folder.join(access));
        std::env::set_var("DISPLAY", display);
    }
    let portal = block_on(
        Builder::session()
            .serve_at(PORTAL, Settings)
            .serve_at(PORTAL, Shortcuts)
            .serve_at(PORTAL, Registry)
            .name("org.freedesktop.portal.Desktop")
            .build(),
    )
    .unwrap();
    let client = block_on(Connection::session()).unwrap();
    let hands = wait_for("remote control", || {
        let owner = client.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &"org.gnome.Mutter.RemoteDesktop",
        );
        block_on(owner).ok().map(|_| Hands::new(&client))
    });

    // Another program, which writes down each line typed into it.
    let typed = folder.join("typed");
    let line = format!("cat > {}", typed.display());
    let _editor = run("foot", &["sh", "-c", &line]);
    wait_for("the other program", || typed.exists().then_some(()));
    let (letter, enter) = (30, 28);
    // GNOME gives programs a keyboard only once one was used, so the first key, Shift, is lost.
    hands.key(42);
    sleep(Duration::from_millis(200));
    let type_line = || {
        hands.key(letter);
        hands.key(enter);
    };
    let written = |text: &str| {
        wait_for("the typed text", || {
            (std::fs::read_to_string(&typed).ok()? == text).then_some(())
        });
    };
    sleep(Duration::from_millis(1000));
    hands.click((SCREEN.0 / 2, SCREEN.1 / 2));
    type_line();
    written("a\n");

    let (sender, events) = channel();
    let desktop = Desktop::start(move |event| {
        let _ = sender.send(event);
    })
    .unwrap();
    assert_eq!(desktop.click_proof(), ClickProof::None);
    assert!(desktop.reports_person_input());

    // Someone is noticed, after a pause too, and Semwright's own input is not taken for them.
    sleep(Duration::from_millis(2600));
    let _ = events.try_iter().count();
    assert_eq!(events.try_iter().count(), 0);
    hands.go(20, 20);
    sleep(Duration::from_millis(300));
    assert!(events.try_iter().any(|e| e == DesktopEvent::PersonInput));
    sleep(Duration::from_millis(2600));
    let _ = events.try_iter().count();
    desktop.own_input(true);
    desktop.own_input(false);
    hands.go(30, 30);
    sleep(Duration::from_millis(900));
    assert_eq!(events.try_iter().collect::<Vec<_>>(), []);

    // The stop shortcut, under the keys the person gave it.
    assert_eq!(desktop.shortcut(), None);
    desktop.request_shortcut();
    let keys = wait_for("the shortcut", || desktop.shortcut());
    assert_eq!(keys, "Super+F9");
    let press = |session: &str, id: &str| {
        let body = (
            ObjectPath::try_from(session).unwrap(),
            id,
            0u64,
            HashMap::<&str, Variant<'_>>::new(),
        );
        let interface = "org.freedesktop.portal.GlobalShortcuts";
        let sent = portal.emit_signal(None::<&str>, PORTAL, interface, "Activated", &body);
        block_on(sent).unwrap();
    };
    press("/another/session", "stop");
    press(SESSION, "another");
    assert_eq!(presses(&events), []);
    press(SESSION, "stop");
    assert_eq!(presses(&events), [DesktopEvent::Stop]);
    // They change the keys later, then take them away.
    for keys in ["Super+F10", ""] {
        let details = HashMap::from([("trigger_description", Variant::from(keys))]);
        let body = (
            ObjectPath::try_from(SESSION).unwrap(),
            vec![("stop", details)],
        );
        let interface = "org.freedesktop.portal.GlobalShortcuts";
        let sent = portal.emit_signal(None::<&str>, PORTAL, interface, "ShortcutsChanged", &body);
        block_on(sent).unwrap();
        let expected = (!keys.is_empty()).then(|| keys.to_owned());
        wait_for("the new keys", || {
            (desktop.shortcut() == expected).then_some(())
        });
    }

    // The status icon, once there is a panel for it.
    assert!(!desktop.status_icon_placed());
    let (offered, offers) = std::sync::mpsc::sync_channel(4);
    let panel = block_on(
        Builder::session()
            .serve_at("/StatusNotifierWatcher", Watcher(offered))
            .name("org.kde.StatusNotifierWatcher")
            .build(),
    )
    .unwrap();
    let icon = Icon::new(
        &client,
        offers.recv_timeout(Duration::from_secs(5)).unwrap(),
    );
    wait_for("the icon", || desktop.status_icon_placed().then_some(()));
    let pictures =
        || -> Vec<(i32, i32, Vec<u8>)> { block_on(icon.item.get_property("IconPixmap")).unwrap() };
    let idle = pictures();
    assert!(
        idle.iter()
            .all(|(w, h, data)| data.len() as i32 == w * h * 4)
    );
    desktop.set_status("Semwright: Agent_working", Indicator::Working, false);
    let title: String = block_on(icon.item.get_property("Title")).unwrap();
    assert_eq!(title, "Semwright: Agent_working");
    assert_ne!(pictures(), idle);
    let labels = icon.labels();
    let named: Vec<&str> = labels.iter().map(|(_, label)| label.as_str()).collect();
    assert_eq!(
        named,
        [
            "Semwright: Agent__working",
            "",
            "Pause agent",
            "Stop all agent work"
        ]
    );
    let (pause, stop) = (labels[2].0, labels[3].0);
    icon.click(labels[0].0);
    assert_eq!(presses(&events), []);
    icon.click(pause);
    icon.click(stop);
    assert_eq!(presses(&events), [DesktopEvent::Pause, DesktopEvent::Stop]);
    // Paused: the same place now resumes, and a late click on the old item does nothing.
    desktop.set_status("Semwright: Paused", Indicator::Paused, true);
    let labels = icon.labels();
    assert_eq!(labels[2].1, "Resume agent");
    icon.click(pause);
    assert_eq!(presses(&events), []);
    icon.click(labels[2].0);
    assert_eq!(presses(&events), [DesktopEvent::Resume]);

    // The panel ends, and another takes its place.
    block_on(panel.close()).unwrap();
    wait_for("the end of the panel", || {
        (!desktop.status_icon_placed()).then_some(())
    });
    let (offered, offers) = std::sync::mpsc::sync_channel(4);
    let _panel = block_on(
        Builder::session()
            .serve_at("/StatusNotifierWatcher", Watcher(offered))
            .name("org.kde.StatusNotifierWatcher")
            .build(),
    )
    .unwrap();
    offers.recv_timeout(Duration::from_secs(5)).unwrap();

    desktop.show_card(
        7,
        CardContent {
            heading: "Look at Files?".into(),
            lead: "The agent wants to read the buttons and text in this program.".into(),
            program: Some("Files".into()),
            buttons: vec!["Approve once".into(), "Decline".into()],
            primary: Some(0),
            decline: Some(1),
            expires_in: Some(Duration::from_secs(300)),
            ..Default::default()
        },
        0,
    );
    sleep(Duration::from_millis(300));
    // Dark, as the portal said.
    assert!(card_color().iter().all(|part| *part < 0x60));
    // Typing still goes to the other program.
    type_line();
    written("a\na\n");
    sleep(Duration::from_millis(800));
    let row = (0..14)
        .map(|step| SCREEN.1 / 2 + 30 + step * 12)
        .find(|row| {
            hands.click((SCREEN.0 / 2 + 110, *row));
            !presses(&events).is_empty()
        })
        .expect("no button answered");
    hands.click((SCREEN.0 / 2 - 110, row));
    assert_eq!(
        presses(&events),
        [DesktopEvent::Pressed { card: 7, button: 0 }]
    );
    type_line();
    written("a\na\na\n");

    // Ends at once, although its services were waiting for news.
    let ending = Instant::now();
    drop(desktop);
    assert!(ending.elapsed() < Duration::from_secs(1));

    // The same from inside an async runtime, as in the broker.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let desktop = Desktop::start(|_| {}).unwrap();
        assert!(desktop.reports_person_input());
        desktop.set_status("Semwright: Idle", Indicator::Idle, false);
        desktop.request_shortcut();
        let until = Instant::now() + Duration::from_secs(10);
        while desktop.shortcut().is_none() || !desktop.status_icon_placed() {
            assert!(Instant::now() < until);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    sleep(Duration::from_millis(500));
    assert!(!PANICKED.load(Ordering::Relaxed));
}
