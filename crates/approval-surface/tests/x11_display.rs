//! The card on a real X server. Run with Xvfb and Xephyr installed:
//! `cargo test -p semwright-approval-surface --test x11_display -- --ignored`
//!
//! Xephyr is an X server shown in a window of another one. Input sent to the outer server
//! reaches the inner one as its own mouse and keyboard, like hardware; input sent to the inner
//! server through XTEST is what a program would forge there.
#![cfg(target_os = "linux")]
use semwright_approval_surface::{CardContent, ClickProof, Desktop, DesktopEvent, Display};
use std::{
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread::sleep,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{xproto::*, xtest::ConnectionExt as _},
    rust_connection::RustConnection,
};

struct Server {
    process: Child,
    display: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// Start an X server that picks a free display and reports it.
fn server(program: &str, arguments: &[&str], outer: Option<&str>) -> Server {
    let (mut reader, writer) = std::io::pipe().unwrap();
    let writer: OwnedFd = writer.into();
    // The server inherits this copy as its descriptor to report on.
    // SAFETY: duplicates a descriptor this function owns, without close-on-exec.
    let inherited = unsafe { OwnedFd::from_raw_fd(libc::dup(writer.as_raw_fd())) };
    let mut command = Command::new(program);
    command
        .arg("-displayfd")
        .arg(inherited.as_raw_fd().to_string())
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(outer) = outer {
        command.env("DISPLAY", outer);
    }
    let process = command.spawn().unwrap();
    drop((writer, inherited));
    let mut number = String::new();
    let mut byte = [0];
    while reader.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {
        number.push(byte[0].into());
    }
    assert!(!number.is_empty(), "{program} did not start");
    Server {
        process,
        display: format!(":{number}"),
    }
}

fn input(client: &RustConnection, kind: u8, detail: u8, x: i16, y: i16) {
    client
        .xtest_fake_input(kind, detail, 0, x11rb::NONE, x, y, 0)
        .unwrap()
        .check()
        .unwrap();
    client.sync();
    sleep(Duration::from_millis(60));
}

trait Sync {
    fn sync(&self);
}
impl Sync for RustConnection {
    fn sync(&self) {
        self.get_input_focus().unwrap().reply().unwrap();
    }
}

fn click(client: &RustConnection, (x, y): (i16, i16)) {
    input(client, MOTION_NOTIFY_EVENT, 0, x, y);
    input(client, BUTTON_PRESS_EVENT, 1, x, y);
    input(client, BUTTON_RELEASE_EVENT, 1, x, y);
}

fn presses(events: &Receiver<DesktopEvent>) -> Vec<DesktopEvent> {
    sleep(Duration::from_millis(150));
    events
        .try_iter()
        .filter(|event| *event != DesktopEvent::PersonInput)
        .collect()
}

/// The card's place on the inner display, once it is on screen.
fn card_place(client: &RustConnection) -> (Window, i16, i16, u16, u16) {
    let root = client.setup().roots[0].root;
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        for window in client.query_tree(root).unwrap().reply().unwrap().children {
            let looks = client.get_window_attributes(window).unwrap().reply();
            let place = client.get_geometry(window).unwrap().reply();
            if let (Ok(looks), Ok(place)) = (looks, place)
                && looks.override_redirect
                && looks.map_state == MapState::VIEWABLE
                && place.width > 200
            {
                return (window, place.x, place.y, place.width, place.height);
            }
        }
        sleep(Duration::from_millis(20));
    }
    panic!("no card appeared");
}

fn question() -> CardContent {
    CardContent {
        heading: "Look at Files?".into(),
        lead: "The agent wants to read the buttons and text in this program.".into(),
        program: Some("Files".into()),
        buttons: vec!["Approve once".into(), "Decline".into()],
        primary: Some(0),
        ..Default::default()
    }
}

#[test]
#[ignore = "needs Xvfb and Xephyr"]
fn only_input_from_a_device_answers_and_focus_never_moves() {
    let outer = server("Xvfb", &["-screen", "0", "1280x800x24"], None);
    let inner = server(
        "Xephyr",
        &["-screen", "1280x800x24", "-no-host-grab"],
        Some(&outer.display),
    );
    let (hardware, _) = x11rb::connect(Some(&outer.display)).unwrap();
    let (program, _) = x11rb::connect(Some(&inner.display)).unwrap();

    // Another program's window holds the keyboard focus throughout.
    let root = program.setup().roots[0].root;
    let editor = program.generate_id().unwrap();
    program
        .create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            editor,
            root,
            0,
            0,
            300,
            200,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .unwrap();
    program.map_window(editor).unwrap();
    program.sync();
    program
        .set_input_focus(InputFocus::PARENT, editor, x11rb::CURRENT_TIME)
        .unwrap();
    let focused = || program.get_input_focus().unwrap().reply().unwrap().focus;
    assert_eq!(focused(), editor);

    let (sender, events) = channel();
    let desktop = Desktop::start_on(Display::X11(inner.display.clone()), move |event| {
        let _ = sender.send(event);
    })
    .unwrap();
    assert_eq!(desktop.click_proof(), ClickProof::Device);
    assert!(desktop.shortcut_registered());

    desktop.show_card(7, question(), 0);
    let (window, x, y, width, height) = card_place(&program);
    // Centered, with both buttons in the last row.
    assert!((i32::from(x) * 2 + i32::from(width) - 1280).abs() <= 1);
    let row = y + height as i16 - 30;
    let approve = (x + width as i16 / 4, row);
    let decline = (x + width as i16 * 3 / 4, row);

    // Too early: the person could not have read it.
    click(&hardware, approve);
    assert_eq!(presses(&events), []);
    sleep(Duration::from_millis(800));

    // Forged on the card's own server, where another program would.
    click(&program, approve);
    click(&program, decline);
    assert_eq!(presses(&events), []);
    // A forged release does not finish a real press. The server may keep the person's own
    // release to itself after that, so the button answers once or not at all, never twice.
    input(&hardware, MOTION_NOTIFY_EVENT, 0, approve.0, approve.1);
    input(&hardware, BUTTON_PRESS_EVENT, 1, approve.0, approve.1);
    input(&program, BUTTON_RELEASE_EVENT, 1, approve.0, approve.1);
    input(&hardware, BUTTON_RELEASE_EVENT, 1, approve.0, approve.1);
    let mixed = presses(&events);
    assert!(mixed.len() <= 1, "{mixed:?}");
    // A core button event posted straight to the window.
    let posted = ButtonPressEvent {
        response_type: BUTTON_PRESS_EVENT,
        detail: 1,
        sequence: 0,
        time: x11rb::CURRENT_TIME,
        root,
        event: window,
        child: x11rb::NONE,
        root_x: approve.0,
        root_y: approve.1,
        event_x: approve.0 - x,
        event_y: approve.1 - y,
        state: KeyButMask::default(),
        same_screen: true,
    };
    program
        .send_event(false, window, EventMask::NO_EVENT, posted)
        .unwrap();
    program.sync();
    assert_eq!(presses(&events), []);
    assert_eq!(focused(), editor);

    click(&hardware, decline);
    assert_eq!(
        presses(&events),
        [DesktopEvent::Pressed { card: 7, button: 1 }]
    );
    click(&hardware, approve);
    assert_eq!(
        presses(&events),
        [DesktopEvent::Pressed { card: 7, button: 0 }]
    );
    assert_eq!(focused(), editor);

    // Dragged by its header; the next card appears where this one was left.
    let header = (x + width as i16 / 2, y + 20);
    input(&hardware, MOTION_NOTIFY_EVENT, 0, header.0, header.1);
    input(&hardware, BUTTON_PRESS_EVENT, 1, header.0, header.1);
    input(
        &hardware,
        MOTION_NOTIFY_EVENT,
        0,
        header.0 - 100,
        header.1 - 50,
    );
    input(
        &hardware,
        BUTTON_RELEASE_EVENT,
        1,
        header.0 - 100,
        header.1 - 50,
    );
    let dragged = card_place(&program);
    assert_eq!((dragged.1, dragged.2), (x - 100, y - 50));
    desktop.hide_card(7);
    desktop.show_card(8, question(), 1);
    sleep(Duration::from_millis(200));
    let next = card_place(&program);
    assert_eq!((next.1, next.2), (x - 100, y - 50));
    assert_eq!(presses(&events), []);
    assert_eq!(focused(), editor);
}

#[test]
#[ignore = "needs Xvfb and Xephyr"]
fn the_shortcut_stops_and_only_real_input_reports_a_person() {
    let outer = server("Xvfb", &["-screen", "0", "1280x800x24"], None);
    let inner = server(
        "Xephyr",
        &["-screen", "1280x800x24", "-no-host-grab"],
        Some(&outer.display),
    );
    let (hardware, _) = x11rb::connect(Some(&outer.display)).unwrap();
    let (program, _) = x11rb::connect(Some(&inner.display)).unwrap();
    let (sender, events) = channel();
    let desktop = Desktop::start_on(Display::X11(inner.display.clone()), move |event| {
        let _ = sender.send(event);
    })
    .unwrap();
    assert!(desktop.shortcut_registered());
    // A second surface cannot take the shortcut, and says so.
    let second = Desktop::start_on(Display::X11(inner.display.clone()), |_| {}).unwrap();
    assert!(!second.shortcut_registered());
    drop(second);

    click(&program, (20, 20));
    sleep(Duration::from_millis(150));
    assert_eq!(events.try_iter().collect::<Vec<_>>(), []);
    click(&hardware, (20, 20));
    sleep(Duration::from_millis(150));
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        [DesktopEvent::PersonInput]
    );

    // Ctrl+Alt+Shift+S, by the usual evdev key codes.
    let keys = [37, 64, 50, 39];
    for key in keys {
        input(&hardware, KEY_PRESS_EVENT, key, 0, 0);
    }
    for key in keys.iter().rev() {
        input(&hardware, KEY_RELEASE_EVENT, *key, 0, 0);
    }
    assert_eq!(presses(&events), [DesktopEvent::Stop]);
}
