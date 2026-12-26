//! The card on a real Wayland desktop without a screen. Run with sway and foot installed:
//! `cargo test -p semwright-approval-surface --test wayland_display -- --ignored`
//!
//! The clicks come from a virtual pointer, which is also why the surface reports
//! `ClickProof::None`: the desktop does not tell them from a mouse.
#![cfg(target_os = "linux")]
use semwright_approval_surface::{CardContent, ClickProof, Desktop, DesktopEvent, Display};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread::sleep,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_pointer::ButtonState,
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

const SCREEN: (u32, u32) = (1280, 800);

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(program: &str, arguments: &[&str], folder: &Path, display: Option<&str>) -> Running {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env("XDG_RUNTIME_DIR", folder)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env_remove("DISPLAY")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match display {
        Some(display) => command.env("WAYLAND_DISPLAY", display),
        None => command.env_remove("WAYLAND_DISPLAY"),
    };
    Running(command.spawn().unwrap())
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if let Some(value) = ready() {
            return value;
        }
        sleep(Duration::from_millis(30));
    }
    panic!("{what} did not appear");
}

fn named(folder: &Path, start: &str) -> Option<String> {
    std::fs::read_dir(folder)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .find(|name| name.starts_with(start) && !name.ends_with(".lock"))
}

struct Client;

impl Dispatch<WlRegistry, GlobalListContents> for Client {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Client: ignore WlSeat);
delegate_noop!(Client: ZwlrVirtualPointerManagerV1);
delegate_noop!(Client: ZwlrVirtualPointerV1);

struct Pointer {
    queue: EventQueue<Client>,
    pointer: ZwlrVirtualPointerV1,
    started: Instant,
}

impl Pointer {
    fn new() -> Self {
        let connection = Connection::connect_to_env().unwrap();
        let (globals, queue) = registry_queue_init::<Client>(&connection).unwrap();
        let handle = queue.handle();
        let manager: ZwlrVirtualPointerManagerV1 = globals.bind(&handle, 1..=2, ()).unwrap();
        Self {
            pointer: manager.create_virtual_pointer(None, &handle, ()),
            queue,
            started: Instant::now(),
        }
    }
    fn send(&mut self, act: impl FnOnce(&ZwlrVirtualPointerV1, u32)) {
        act(&self.pointer, self.started.elapsed().as_millis() as u32);
        self.pointer.frame();
        self.queue.roundtrip(&mut Client).unwrap();
        sleep(Duration::from_millis(60));
    }
    fn go(&mut self, (x, y): (u32, u32)) {
        self.send(|pointer, time| pointer.motion_absolute(time, x, y, SCREEN.0, SCREEN.1));
    }
    fn button(&mut self, state: ButtonState) {
        self.send(|pointer, time| pointer.button(time, 0x110, state));
    }
    fn click(&mut self, at: (u32, u32)) {
        self.go(at);
        self.button(ButtonState::Pressed);
        self.button(ButtonState::Released);
    }
}

fn presses(events: &Receiver<DesktopEvent>) -> Vec<DesktopEvent> {
    sleep(Duration::from_millis(150));
    events
        .try_iter()
        .filter(|event| *event != DesktopEvent::PersonInput)
        .collect()
}

#[test]
#[ignore = "needs sway and foot"]
fn the_card_is_answered_and_dragged_without_taking_focus() {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path();
    let config = folder.join("config");
    let (width, height) = SCREEN;
    std::fs::write(
        &config,
        format!("output * resolution {width}x{height}\nxwayland disable\n"),
    )
    .unwrap();
    let _desktop = run("sway", &["-c", config.to_str().unwrap()], folder, None);
    let display = wait_for("the desktop", || named(folder, "wayland-"));
    let control = wait_for("its control socket", || named(folder, "sway-ipc"));
    let control = folder.join(control);
    // SAFETY: this is the only test in this program, and no other thread is running yet.
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", folder);
        std::env::set_var("WAYLAND_DISPLAY", &display);
    }
    let ask = |what: &str| {
        let answer = Command::new("swaymsg")
            .arg("-s")
            .arg(&control)
            .args(["-r", "-t", what])
            .output()
            .unwrap();
        String::from_utf8(answer.stdout).unwrap()
    };
    let _editor = run("foot", &["--app-id=editor"], folder, Some(&display));
    wait_for("another program's window", || {
        ask("get_tree").contains("\"editor\"").then_some(())
    });
    // The seat's record names the window with the keyboard focus.
    let focus = || {
        let seats = ask("get_seats");
        let line = seats.lines().find(|line| line.contains("\"focus\""));
        line.map(str::to_owned).unwrap()
    };
    let focused = focus();
    assert!(!focused.contains(": 0"), "{focused}");

    let (sender, events) = channel();
    let desktop = Desktop::start_on(Display::Session, move |event| {
        let _ = sender.send(event);
    })
    .unwrap();
    assert_eq!(desktop.click_proof(), ClickProof::None);
    assert!(desktop.reports_person_input());

    let mut pointer = Pointer::new();
    sleep(Duration::from_millis(400));
    // Someone using the computer is noticed; Semwright's own input is not taken for them.
    pointer.go((20, 20));
    sleep(Duration::from_millis(100));
    assert!(events.try_iter().any(|e| e == DesktopEvent::PersonInput));
    sleep(Duration::from_millis(900));
    let _ = events.try_iter().count();
    desktop.own_input(true);
    desktop.own_input(false);
    pointer.go((30, 30));
    sleep(Duration::from_millis(900));
    assert_eq!(events.try_iter().collect::<Vec<_>>(), []);

    let content = CardContent {
        heading: "Look at Files?".into(),
        lead: "The agent wants to read the buttons and text in this program.".into(),
        program: Some("Files".into()),
        buttons: vec!["Approve once".into(), "Decline".into()],
        primary: Some(0),
        decline: Some(1),
        expires_in: Some(Duration::from_secs(300)),
        ..Default::default()
    };
    desktop.show_card(7, content, 1);
    sleep(Duration::from_millis(250));
    if let Some(picture) = std::env::var_os("SEMWRIGHT_CARD_PICTURES") {
        let picture = Path::new(&picture).join("sway.png");
        Command::new("grim").arg(picture).status().unwrap();
    }
    // The card is centered and 440 wide; its buttons are in the lower part.
    let (middle, row) = (width / 2, find_row(&mut pointer, &events));
    let (approve, decline) = ((middle - 110, row), (middle + 110, row));
    pointer.click(decline);
    assert_eq!(
        presses(&events),
        [DesktopEvent::Pressed { card: 7, button: 1 }]
    );
    pointer.click(approve);
    assert_eq!(
        presses(&events),
        [DesktopEvent::Pressed { card: 7, button: 0 }]
    );
    assert_eq!(focus(), focused);

    // Dragged by its header, the buttons come along.
    let header = (middle, height - row - 20);
    pointer.go(header);
    pointer.button(ButtonState::Pressed);
    for step in 1..=10 {
        pointer.go((header.0 - 20 * step, header.1 - 5 * step));
    }
    pointer.button(ButtonState::Released);
    pointer.click(decline);
    assert_eq!(presses(&events), []);
    pointer.click((decline.0 - 200, decline.1 - 50));
    assert_eq!(
        presses(&events),
        [DesktopEvent::Pressed { card: 7, button: 1 }]
    );
    assert_eq!(focus(), focused);

    // The only screen goes away and another comes: the card waits, and opens there.
    let tell = |what: &[&str]| {
        let done = Command::new("swaymsg")
            .arg("-s")
            .arg(&control)
            .args(what)
            .output()
            .unwrap();
        assert!(done.status.success(), "{what:?}");
    };
    tell(&["output", "HEADLESS-1", "unplug"]);
    sleep(Duration::from_millis(500));
    assert!(desktop.alive());
    tell(&["create_output"]);
    sleep(Duration::from_millis(1200));
    let approve = (approve.0 - 200, approve.1 - 50);
    pointer.click(approve);
    assert_eq!(
        presses(&events),
        [DesktopEvent::Pressed { card: 7, button: 0 }]
    );
    desktop.hide_card(7);
    pointer.click(approve);
    assert_eq!(presses(&events), []);
}

/// The row of the buttons, by clicking down the middle of the first one until it answers.
/// Every click before the card is armed is ignored, which the first one checks.
fn find_row(pointer: &mut Pointer, events: &Receiver<DesktopEvent>) -> u32 {
    let middle = SCREEN.1 / 2;
    let row = |step: u32| middle + 40 + step * 14;
    pointer.click((SCREEN.0 / 2 - 110, row(2)));
    assert_eq!(presses(events), [], "answered before it could be read");
    sleep(Duration::from_millis(800));
    for step in 0..12 {
        pointer.click((SCREEN.0 / 2 - 110, row(step)));
        if !presses(events).is_empty() {
            return row(step);
        }
    }
    panic!("no button answered");
}
