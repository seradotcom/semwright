//! Show the approval card to a person and print what it reports, to check it by hand on a real
//! screen. `docs/approval-surface.md` has the steps.
//!
//! `cargo run -p semwright-approval-surface --example card_check`
//!
//! On macOS, `-- --forge` also clicks by itself wherever the pointer is, every three seconds,
//! the way another program would. Those clicks must not answer.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod check {
    use semwright_approval_surface::{CardContent, Desktop, DesktopEvent, Indicator};
    use std::{
        sync::mpsc::{Receiver, RecvTimeoutError},
        time::{Duration, Instant},
    };

    const OPEN_FOR: Duration = Duration::from_secs(120);

    fn questions() -> [CardContent; 3] {
        let buttons = |names: [&str; 3]| names.map(String::from).to_vec();
        [
            CardContent {
                heading: "Let the agent work in Notes?".into(),
                lead: "It could look at this program, press its buttons and type in it.".into(),
                notes: "Until Notes closes or the task ends.".into(),
                program: Some("Notes".into()),
                buttons: buttons(["For this task", "Only look", "Decline"]),
                primary: Some(0),
                ..Default::default()
            },
            CardContent {
                heading: "Press \"Delete\" in Files?".into(),
                lead: "The agent wants to press this button once.".into(),
                warning: Some("Cannot be undone".into()),
                details: "command: ui.invoke\ncontrol: Delete (button)\nprogram: Files".into(),
                program: Some("Files".into()),
                buttons: vec!["Approve once".into(), "Decline".into()],
                ..Default::default()
            },
            CardContent {
                heading: "Read many settings?".into(),
                lead: "Open the details and scroll them.".into(),
                details: (1..=60)
                    .map(|line| format!("setting {line}: value {line}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                buttons: vec!["Approve once".into(), "Decline".into()],
                primary: Some(0),
                ..Default::default()
            },
        ]
    }

    pub fn run(desktop: &Desktop, events: &Receiver<DesktopEvent>) {
        println!("click proof: {:?}", desktop.click_proof());
        // On Wayland this may open a window of the desktop's own.
        desktop.request_shortcut();
        if desktop.shortcut().is_none() {
            std::thread::sleep(Duration::from_secs(1));
        }
        println!("stop shortcut: {:?}", desktop.shortcut());
        println!("status icon: {}", desktop.status_icon_placed());
        let mut paused = false;
        let status = |paused: bool, waiting: usize| {
            let (state, indicator) = if paused {
                ("Paused", Indicator::Paused)
            } else {
                ("Agent working", Indicator::Waiting)
            };
            let summary = format!("Semwright: {state}, {waiting} approvals waiting");
            desktop.set_status(&summary, indicator, paused);
        };
        println!("notices a person: {}", desktop.reports_person_input());
        let questions = questions();
        let last = questions.len() - 1;
        for (index, mut question) in questions.into_iter().enumerate() {
            let id = index as u64 + 1;
            let buttons = question.buttons.clone();
            question.decline = Some(buttons.len() - 1);
            question.expires_in = Some(OPEN_FOR);
            println!("card {id}: shown");
            desktop.show_card(id, question, last - index);
            status(paused, last - index + 1);
            let ends = Instant::now() + OPEN_FOR;
            loop {
                match events.recv_timeout(ends.saturating_duration_since(Instant::now())) {
                    Ok(DesktopEvent::Pressed { card, button }) if card == id => {
                        println!("card {id}: {}", buttons[button]);
                        break;
                    }
                    Ok(DesktopEvent::Pressed { .. }) => {}
                    Ok(DesktopEvent::Stop) => println!("stop pressed"),
                    Ok(DesktopEvent::Closed) => return println!("the display was lost"),
                    Ok(event @ (DesktopEvent::Pause | DesktopEvent::Resume)) => {
                        paused = event == DesktopEvent::Pause;
                        println!("{}", if paused { "paused" } else { "resumed" });
                        status(paused, last - index + 1);
                    }
                    Ok(DesktopEvent::PersonInput) => println!("a person used the computer"),
                    Err(RecvTimeoutError::Timeout) => {
                        println!("card {id}: no answer");
                        break;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            desktop.hide_card(id);
        }
    }
}

#[cfg(target_os = "macos")]
fn forge() {
    use objc2_core_graphics::{
        CGEvent, CGEventTapLocation, CGEventType, CGMouseButton, CGPreflightPostEventAccess,
        CGRequestPostEventAccess,
    };
    use std::time::Duration;
    if !CGPreflightPostEventAccess() {
        CGRequestPostEventAccess();
        println!("forged clicks need Accessibility permission for this terminal; start again");
        return;
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(3));
            let at = CGEvent::location(CGEvent::new(None).as_deref());
            for kind in [CGEventType::LeftMouseDown, CGEventType::LeftMouseUp] {
                let event = CGEvent::new_mouse_event(None, kind, at, CGMouseButton::Left);
                CGEvent::post(CGEventTapLocation::HIDEventTap, event.as_deref());
                std::thread::sleep(Duration::from_millis(60));
            }
            println!("forged click at {:.0}, {:.0}", at.x, at.y);
        }
    });
}

#[cfg(target_os = "macos")]
fn main() {
    if std::env::args().any(|argument| argument == "--forge") {
        forge();
    }
    let (sender, events) = std::sync::mpsc::channel();
    let send = move |event| {
        let _ = sender.send(event);
    };
    let ended = semwright_approval_surface::with_desktop(send, move |desktop| match desktop {
        Ok(desktop) => check::run(&desktop, &events),
        Err(error) => println!("no card: {error}"),
    });
    assert!(ended.is_ok(), "the check stopped early");
}

#[cfg(target_os = "linux")]
fn main() {
    let (sender, events) = std::sync::mpsc::channel();
    let send = move |event| {
        let _ = sender.send(event);
    };
    match semwright_approval_surface::Desktop::start(send) {
        Ok(desktop) => check::run(&desktop, &events),
        Err(error) => println!("no card: {error}"),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {
    println!("this system has its own card");
}
