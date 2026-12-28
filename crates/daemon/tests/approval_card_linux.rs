//! The approval card with the real broker on a real X server and on Plasma's compositor. Run with
//! Xvfb, Xephyr, kwin_wayland and dbus-daemon installed:
//! `cargo test -p semwright-daemon --test approval_card_linux -- --ignored`
//!
//! Xephyr is an X server shown in a window of another one. Input sent to the outer server is the
//! inner one's hardware; input sent to the inner server through XTEST is what a program would
//! forge there. Only the applications are pretend: the broker runs its fixture desktop.
#![cfg(target_os = "linux")]
use semwright_protocol::Client;
use semwright_types::{Envelope, ErrorCode, ExecuteRequest, unique_id};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{SyncSender, sync_channel},
    thread::{JoinHandle, sleep},
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection as _,
    protocol::{
        xproto::{
            BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, ImageFormat,
            KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT, MapState,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};
use zbus::{Connection, OwnedVariant, Proxy, Variant, block_on, connection::Builder};

const SCREEN: &str = "1280x800";
/// The card's buttons do nothing at first, so that nobody answers what they have not read.
const ARMED_AFTER: Duration = Duration::from_millis(900);
/// Long enough to notice something that must not happen.
const NOTHING_HAPPENS: Duration = Duration::from_millis(700);

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        if let Some(found) = ready() {
            return found;
        }
        sleep(Duration::from_millis(30));
    }
    panic!("{what} did not come");
}

/// Start a program that prints a line once it is ready, and return that line.
fn start(program: &str, arguments: &[&str], display: Option<&str>) -> (Running, String) {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(display) = display {
        command.env("DISPLAY", display);
    }
    let mut child = command.spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(!line.is_empty(), "{program} did not start");
    (Running(child), line.trim().to_owned())
}

/// An X server on a free display, which it prints.
fn server(program: &str, arguments: &[&str], display: Option<&str>) -> (Running, String) {
    let arguments = [&["-displayfd", "1"], arguments].concat();
    let (server, number) = start(program, &arguments, display);
    (server, format!(":{number}"))
}

fn input(client: &RustConnection, kind: u8, detail: u8, (x, y): (i16, i16)) {
    client
        .xtest_fake_input(kind, detail, 0, x11rb::NONE, x, y, 0)
        .unwrap()
        .check()
        .unwrap();
    client.get_input_focus().unwrap().reply().unwrap();
    sleep(Duration::from_millis(60));
}

fn click(client: &RustConnection, at: (i16, i16)) {
    input(client, MOTION_NOTIFY_EVENT, 0, at);
    input(client, BUTTON_PRESS_EVENT, 1, at);
    input(client, BUTTON_RELEASE_EVENT, 1, at);
}

/// The part of a panel that status icons are offered to.
struct Watcher(SyncSender<String>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, item: String) {
        let _ = self.0.try_send(item);
    }
}

type Properties = HashMap<String, OwnedVariant>;

struct Desk {
    program: RustConnection,
    hardware: RustConnection,
    menu: Proxy<'static>,
    socket: PathBuf,
}

impl Desk {
    /// The place of the first and the last button of the card on the screen.
    fn card(&self) -> Option<[(i16, i16); 2]> {
        let root = self.program.setup().roots[0].root;
        let windows = self.program.query_tree(root).ok()?.reply().ok()?.children;
        let place = windows.into_iter().find_map(|window| {
            let looks = self.program.get_window_attributes(window).ok()?;
            let looks = looks.reply().ok()?;
            let place = self.program.get_geometry(window).ok()?.reply().ok()?;
            let card = looks.override_redirect
                && looks.map_state == MapState::VIEWABLE
                && place.width > 200;
            card.then_some(place)
        })?;
        let row = place.y + place.height as i16 - 30;
        let quarter = place.width as i16 / 4;
        Some([(place.x + quarter, row), (place.x + quarter * 3, row)])
    }

    /// Wait for a card whose buttons work, and return the place of its first and last ones.
    fn open_card(&self) -> [(i16, i16); 2] {
        wait_for("the card", || self.card());
        sleep(ARMED_AFTER);
        self.card().expect("the card stays")
    }

    fn no_card(&self) {
        wait_for("the end of the card", || {
            self.card().is_none().then_some(())
        });
    }

    /// The number and label of each item in the status icon's menu.
    fn labels(&self) -> Vec<(i32, String)> {
        let names: &[&str] = &[];
        let everything = (0, -1, names);
        let layout = self.menu.call("GetLayout", &everything);
        let (_, (_, _, items)): (u32, (i32, Properties, Vec<OwnedVariant>)) =
            block_on(layout).unwrap();
        let read = |item: OwnedVariant| {
            let (number, about, _): (i32, Properties, Vec<OwnedVariant>) = item.try_into().ok()?;
            let label: &str = about.get("label")?.downcast_ref().ok()?;
            Some((number, label.to_owned()))
        };
        items.into_iter().filter_map(read).collect()
    }

    /// Choose an item of the status icon's menu, as any program of the session can.
    fn choose(&self, wanted: &str) {
        let item = wait_for(wanted, || {
            let items = self.labels();
            let found = items.iter().find(|(_, label)| label.starts_with(wanted));
            found.map(|(number, _)| *number)
        });
        let event = (item, "clicked", Variant::from(0), 0u32);
        block_on(self.menu.call::<_, _, ()>("Event", &event)).unwrap();
    }

    fn move_window(&self) -> JoinHandle<Envelope> {
        move_window(&self.socket)
    }
}

/// Run a command in a session of its own.
fn request(socket: &Path, command: &'static str, mut args: Value) -> JoinHandle<Envelope> {
    let socket = socket.to_owned();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut client = Client::connect(&socket, None).await.unwrap();
            let windows = run(&mut client, "window.list", json!({})).await;
            args["ref"] = windows.data.unwrap()["windows"][0]["ref"].clone();
            run(&mut client, command, args).await
        })
    })
}

fn move_window(socket: &Path) -> JoinHandle<Envelope> {
    request(socket, "window.move", json!({"x": 10, "y": 10}))
}

struct Broker {
    process: Running,
    socket: PathBuf,
    menu: Proxy<'static>,
    /// The panel that shows the status icon.
    _panel: Connection,
}

impl Broker {
    /// Start the broker on the display named by one environment variable.
    fn start(folder: &Path, bus: &str, display: (&str, &str)) -> Self {
        let (offered, offers) = sync_channel(4);
        let panel: Connection = block_on(
            Builder::address(bus)
                .serve_at("/StatusNotifierWatcher", Watcher(offered))
                .name("org.kde.StatusNotifierWatcher")
                .build(),
        )
        .unwrap();
        let (home, runtime) = (private(&folder.join("home")), private(&folder.join("run")));
        let config = folder.join("daemon.toml");
        std::fs::write(
            &config,
            "[policy]\nprofile = \"desktop\"\nallow = [\"input.keyboard\", \"input.pointer\"]\nconfirm_mutations = true\n",
        )
        .unwrap();
        std::fs::set_permissions(&config, PermissionsExt::from_mode(0o600)).unwrap();
        let socket = runtime.join("broker.sock");
        let log = folder.join("log");
        let mut process = Running(
            Command::new(env!("CARGO_BIN_EXE_semwrightd"))
                .args(["--fake", "--approval-dialog", "--config"])
                .arg(&config)
                .arg("--socket")
                .arg(&socket)
                .env_clear()
                .env("HOME", &home)
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("DBUS_SESSION_BUS_ADDRESS", bus)
                .env(display.0, display.1)
                .env("PATH", "/usr/bin:/bin")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&log).unwrap())
                .spawn()
                .unwrap(),
        );
        wait_for("the broker", || {
            if let Some(status) = process.0.try_wait().unwrap() {
                panic!("{status}: {}", std::fs::read_to_string(&log).unwrap());
            }
            std::os::unix::net::UnixStream::connect(&socket).ok()
        });
        let icon = offers.recv_timeout(Duration::from_secs(10)).unwrap();
        let menu = "/StatusNotifierItem/Menu";
        let menu = Proxy::new(&panel, icon, menu, "com.canonical.dbusmenu");
        let menu = block_on(menu).unwrap();
        Self {
            process,
            socket,
            menu,
            _panel: panel,
        }
    }
}

async fn run(client: &mut Client, command: &str, args: Value) -> Envelope {
    let request = ExecuteRequest {
        command: command.into(),
        args,
        dry_run: false,
        backend: None,
    };
    client.execute(unique_id(), request).await.unwrap()
}

fn waits(request: &JoinHandle<Envelope>) {
    sleep(NOTHING_HAPPENS);
    assert!(!request.is_finished());
}

fn done(request: JoinHandle<Envelope>) -> Envelope {
    wait_for("the answer", || request.is_finished().then_some(()));
    request.join().unwrap()
}

fn code(answer: Envelope) -> ErrorCode {
    answer.error.expect("a refusal").code
}

fn private(folder: &Path) -> PathBuf {
    std::fs::create_dir_all(folder).unwrap();
    std::fs::set_permissions(folder, PermissionsExt::from_mode(0o700)).unwrap();
    folder.into()
}

#[test]
#[ignore = "needs Xvfb, Xephyr and dbus-daemon"]
fn a_person_answers_pauses_and_stops_from_the_card_and_its_icon() {
    let (_outer, outer) = server("Xvfb", &["-screen", "0", "1280x800x24"], None);
    let (inner_server, inner) = server(
        "Xephyr",
        &["-screen", SCREEN, "-no-host-grab"],
        Some(&outer),
    );
    let (_bus, address) = start(
        "dbus-daemon",
        &["--session", "--nofork", "--print-address"],
        None,
    );
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let mut broker = Broker::start(&folder, &address, ("DISPLAY", &inner));
    let desk = Desk {
        program: x11rb::connect(Some(&inner)).unwrap().0,
        hardware: x11rb::connect(Some(&outer)).unwrap().0,
        menu: broker.menu.clone(),
        socket: broker.socket.clone(),
    };

    // A forged click does not answer, a person's does.
    let asked = desk.move_window();
    let [approve, _] = desk.open_card();
    click(&desk.program, approve);
    waits(&asked);
    click(&desk.hardware, approve);
    let answer = done(asked);
    assert!(answer.ok, "{answer:?}");
    desk.no_card();
    let asked = desk.move_window();
    let [_, decline] = desk.open_card();
    click(&desk.hardware, decline);
    assert_eq!(code(done(asked)), ErrorCode::PolicyDenied);
    desk.no_card();

    // A click at the pointer cannot be asked about: the answer would move it.
    let refused = done(request(
        &desk.socket,
        "pointer.click",
        json!({"button": "left"}),
    ));
    assert_eq!(code(refused), ErrorCode::StaleReference);
    assert!(desk.card().is_none());

    // The second question waits behind the first, and stopping ends both.
    let asked = [desk.move_window(), desk.move_window()];
    desk.open_card();
    desk.choose("Stop all agent work");
    for asked in asked {
        assert!(!done(asked).ok);
    }
    desk.no_card();

    // Paused: nothing is even asked. The menu's "Resume" only asks, because any program can
    // choose it, and only a person's click ends the pause.
    desk.choose("Pause agent");
    let held = desk.move_window();
    waits(&held);
    assert!(desk.card().is_none());
    for answer in [1, 0] {
        desk.choose("Resume agent");
        // A second request while the card is open does not queue another one.
        desk.choose("Resume agent");
        let buttons = desk.open_card();
        click(&desk.program, buttons[0]);
        waits(&held);
        click(&desk.hardware, buttons[answer]);
        if answer == 1 {
            desk.no_card();
            waits(&held);
        }
    }
    let [approve, _] = desk.open_card();
    click(&desk.hardware, approve);
    assert!(done(held).ok);
    desk.no_card();

    // While a person types, the agent waits; the keys of another program do not count.
    let key = 38;
    for (keyboard, person) in [(&desk.program, false), (&desk.hardware, true)] {
        sleep(Duration::from_secs(3));
        input(keyboard, KEY_PRESS_EVENT, key, (0, 0));
        input(keyboard, KEY_RELEASE_EVENT, key, (0, 0));
        let asked = desk.move_window();
        sleep(Duration::from_millis(1200));
        assert_eq!(desk.card().is_none(), person);
        let [approve, _] = desk.open_card();
        click(&desk.hardware, approve);
        assert!(done(asked).ok);
        desk.no_card();
    }

    // The display goes away: the open question ends, and so do later ones, without a yes.
    let asked = desk.move_window();
    desk.open_card();
    drop(inner_server);
    assert!(!done(asked).ok);
    assert!(!done(desk.move_window()).ok);

    // The icon is on the session bus and is still there, so its menu still pauses and stops.
    desk.choose("Pause agent");
    let held = desk.move_window();
    waits(&held);
    desk.choose("Stop all agent work");
    assert!(!done(held).ok);
    assert!(broker.process.0.try_wait().unwrap().is_none());
}

/// The middle of the card's blue button, on a screen where nothing else is that blue.
fn usual_button(screen: &RustConnection) -> Option<(i16, i16)> {
    let (width, height) = (1280u16, 800u16);
    let root = screen.setup().roots[0].root;
    let all = screen.get_image(ImageFormat::Z_PIXMAP, root, 0, 0, width, height, !0);
    let pixels = all.unwrap().reply().unwrap().data;
    let blue = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, pixel)| {
            let [blue, green, red] = [pixel[0], pixel[1], pixel[2]].map(i32::from);
            (red - 0x2a).abs() < 24 && (green - 0x73).abs() < 24 && (blue - 0xd2).abs() < 24
        });
    let places: Vec<_> = blue
        .map(|(at, _)| {
            (
                (at % usize::from(width)) as i32,
                (at / usize::from(width)) as i32,
            )
        })
        .collect();
    // The logo at the top is blue too, and much smaller.
    if places.len() < 2000 {
        return None;
    }
    let lowest = places.iter().map(|(_, y)| *y).max()?;
    let row: Vec<_> = places.iter().filter(|(_, y)| *y == lowest - 4).collect();
    let (left, right) = (row.first()?.0, row.last()?.0);
    Some((((left + right) / 2) as i16, (lowest - 8) as i16))
}

#[test]
#[ignore = "needs Xvfb, kwin_wayland and dbus-daemon"]
fn a_person_answers_on_plasma() {
    // KWin in a window of an X server: input sent to that server is a person's mouse here.
    let (_outer, outer) = server("Xvfb", &["-screen", "0", "1280x800x24"], None);
    let (_bus, address) = start(
        "dbus-daemon",
        &["--session", "--nofork", "--print-address"],
        None,
    );
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let runtime = private(&folder.join("run"));
    // A copy has no file capabilities, which a container may refuse to start.
    let kwin = folder.join("kwin_wayland");
    std::fs::copy("/usr/bin/kwin_wayland", &kwin).unwrap();
    let _desktop = Running(
        Command::new(&kwin)
            .args([
                "--x11-display",
                &outer,
                "--width",
                "1280",
                "--height",
                "800",
            ])
            .args(["--socket", "wayland-test"])
            .env("HOME", private(&folder.join("home")))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for("KWin", || {
        runtime.join("wayland-test").exists().then_some(())
    });
    let broker = Broker::start(&folder, &address, ("WAYLAND_DISPLAY", "wayland-test"));
    let screen = x11rb::connect(Some(&outer)).unwrap().0;

    // The first button approves, and the one next to it declines.
    for (beside, approved) in [(0, true), (204, false)] {
        let asked = move_window(&broker.socket);
        wait_for("the card", || usual_button(&screen));
        sleep(ARMED_AFTER);
        let (x, y) = usual_button(&screen).expect("the card stays");
        click(&screen, (x + beside, y));
        assert_eq!(done(asked).ok, approved);
        wait_for("the end of the card", || {
            usual_button(&screen).is_none().then_some(())
        });
    }

    // While a person uses the mouse, the agent waits.
    sleep(Duration::from_secs(4));
    input(&screen, MOTION_NOTIFY_EVENT, 0, (30, 30));
    input(&screen, MOTION_NOTIFY_EVENT, 0, (60, 60));
    let asked = move_window(&broker.socket);
    sleep(Duration::from_millis(1200));
    assert_eq!(usual_button(&screen), None);
    let place = wait_for("the card", || usual_button(&screen));

    // Dragged by the space between its text and its buttons. The mouse of a nested desktop only
    // tells where it is.
    let grip = (place.0, place.1 - 30);
    input(&screen, MOTION_NOTIFY_EVENT, 0, grip);
    input(&screen, BUTTON_PRESS_EVENT, 1, grip);
    for step in 1..=10 {
        let at = (grip.0 + 10 * step, grip.1 + 5 * step);
        input(&screen, MOTION_NOTIFY_EVENT, 0, at);
    }
    input(
        &screen,
        BUTTON_RELEASE_EVENT,
        1,
        (grip.0 + 100, grip.1 + 50),
    );
    sleep(ARMED_AFTER);
    let dragged = usual_button(&screen).expect("the card stays");
    let moved = (dragged.0 - place.0, dragged.1 - place.1);
    assert!(
        (85..=101).contains(&moved.0) && (40..=51).contains(&moved.1),
        "{moved:?}"
    );
    click(&screen, dragged);
    assert!(done(asked).ok);
}
