//! The card in a macOS login session, without a person: it opens, stays out of the way of the
//! active program, ignores clicks a program posts, and closes. A person's click can only be
//! checked by hand; `docs/approval-surface.md` has the steps.
//!
//! Skipped where there is no screen. With `SEMWRIGHT_CARD_PICTURES=<folder>` it also saves a
//! picture of the screen there, if macOS allows it.
#[cfg(target_os = "macos")]
mod mac {
    use dispatch2::DispatchQueue;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSScreen};
    use objc2_core_foundation::{CGPoint, CGRect};
    use objc2_core_graphics::{
        CGEvent, CGEventTapLocation, CGEventType, CGMouseButton, CGPreflightPostEventAccess,
    };
    use semwright_approval_surface::{
        CardContent, ClickProof, Desktop, DesktopEvent, Indicator, with_desktop,
    };
    use std::{
        sync::mpsc::{Receiver, channel},
        thread::sleep,
        time::{Duration, Instant},
    };

    /// What AppKit says about this program: its visible windows, the height of the first
    /// screen, and whether it took the focus.
    struct Seen {
        cards: Vec<CGRect>,
        screen: f64,
        focused: bool,
    }

    fn look() -> Seen {
        let (sender, seen) = channel();
        DispatchQueue::main().exec_async(move || {
            let mtm = MainThreadMarker::new().unwrap();
            let app = NSApplication::sharedApplication(mtm);
            let cards = app
                .windows()
                .iter()
                .filter(|window| window.isVisible())
                .map(|window| window.frame())
                // The status icon is in a window too.
                .filter(|frame| frame.size.width > 200.0)
                .collect();
            let _ = sender.send(Seen {
                cards,
                screen: NSScreen::screens(mtm)
                    .iter()
                    .next()
                    .map_or(0.0, |screen| screen.frame().size.height),
                focused: app.isActive() || app.keyWindow().is_some(),
            });
        });
        seen.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    fn wait_for_cards(count: usize) -> Seen {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let seen = look();
            if seen.cards.len() == count {
                return seen;
            }
            assert!(Instant::now() < until, "{} cards", seen.cards.len());
            sleep(Duration::from_millis(50));
        }
    }

    fn forge_click(at: CGPoint) {
        for kind in [
            CGEventType::MouseMoved,
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
        ] {
            let event = CGEvent::new_mouse_event(None, kind, at, CGMouseButton::Left);
            CGEvent::post(CGEventTapLocation::HIDEventTap, event.as_deref());
            sleep(Duration::from_millis(80));
        }
    }

    fn check(desktop: &Desktop, events: &Receiver<DesktopEvent>) {
        assert_eq!(desktop.click_proof(), ClickProof::Reported);
        println!("stop shortcut: {:?}", desktop.shortcut());
        assert!(desktop.status_icon_placed());
        for (indicator, paused) in [
            (Indicator::Idle, false),
            (Indicator::Working, false),
            (Indicator::Paused, true),
            (Indicator::Waiting, false),
        ] {
            desktop.set_status("Semwright: checking", indicator, paused);
        }
        desktop.show_card(
            1,
            CardContent {
                heading: "Look at Notes?".into(),
                lead: "The agent wants to read the buttons and text in this program.".into(),
                program: Some("Notes".into()),
                buttons: vec!["Approve once".into(), "Decline".into()],
                primary: Some(0),
                decline: Some(1),
                expires_in: Some(Duration::from_secs(300)),
                ..Default::default()
            },
            0,
        );
        let seen = wait_for_cards(1);
        let card = seen.cards[0];
        assert!((card.size.width - 440.0).abs() < 1.0, "{card:?}");
        assert!(!seen.focused);
        // Past the wait before the buttons work.
        sleep(Duration::from_secs(1));
        if let Some(folder) = std::env::var_os("SEMWRIGHT_CARD_PICTURES") {
            let picture = std::path::Path::new(&folder).join("macos-screen.png");
            let saved = std::process::Command::new("/usr/sbin/screencapture")
                .arg("-x")
                .arg(picture)
                .status();
            println!("picture of the screen: {saved:?}");
        }
        println!("may post clicks: {}", CGPreflightPostEventAccess());
        for side in [0.25, 0.75] {
            // Quartz counts down from the top of the first screen, AppKit up from its bottom.
            forge_click(CGPoint::new(
                card.origin.x + card.size.width * side,
                seen.screen - card.origin.y - 30.0,
            ));
        }
        let answers: Vec<_> = events
            .try_iter()
            .filter(|event| matches!(event, DesktopEvent::Pressed { .. }))
            .collect();
        assert_eq!(answers, []);
        assert!(!look().focused);
        // Another card's number leaves this one open.
        desktop.hide_card(2);
        assert_eq!(look().cards.len(), 1);
        desktop.hide_card(1);
        wait_for_cards(0);
    }

    pub fn run() {
        let (sender, events) = channel();
        let send = move |event| {
            let _ = sender.send(event);
        };
        let outcome = with_desktop(send, move |desktop| match desktop {
            Ok(desktop) => {
                check(&desktop, &events);
                println!("macos_display: passed");
            }
            Err(error) => println!("macos_display: SKIPPED, {error}"),
        });
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    mac::run();
}
