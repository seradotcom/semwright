//! The status icon in the Mac's menu bar, with the menu to pause and stop.
//!
//! macOS lets programs with the accessibility permission choose menu items, so a choice here is
//! not proof of a person, which the caller has to allow for before it lets "Resume" undo a pause.
use crate::{
    DesktopEvent, STOP_SHORTCUT, draw,
    macos::{image, with_ui},
    tray::{STOP_LABEL, Status, pause_label},
};
use objc2::{
    AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, Sel},
    sel,
};
use objc2_app_kit::{NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSObjectProtocol, NSString};

/// As large as the menu bar wants, whatever its height.
const VARIABLE_LENGTH: f64 = -1.0;
/// The icon's side in points, and its pixels, enough for the sharpest screens.
const SIDE: f64 = 18.0;
const PIXELS: i32 = 54;

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this class does not implement
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct Choices;

    // SAFETY: NSObjectProtocol has no requirements.
    unsafe impl NSObjectProtocol for Choices {}

    impl Choices {
        // SAFETY: an action takes the item that sent it and returns nothing.
        #[unsafe(method(pauseAgent:))]
        fn pause_agent(&self, _item: &NSMenuItem) {
            with_ui(|ui| ui.emit(DesktopEvent::Pause));
        }
        // SAFETY: as above.
        #[unsafe(method(resumeAgent:))]
        fn resume_agent(&self, _item: &NSMenuItem) {
            with_ui(|ui| ui.emit(DesktopEvent::Resume));
        }
        // SAFETY: as above.
        #[unsafe(method(stopAll:))]
        fn stop_all(&self, _item: &NSMenuItem) {
            with_ui(|ui| ui.emit(DesktopEvent::Stop));
        }
    }
);

/// What the item that pauses or resumes does, matching [`pause_label`].
fn pause_action(paused: bool) -> Sel {
    if paused {
        sel!(resumeAgent:)
    } else {
        sel!(pauseAgent:)
    }
}

/// Dropping it takes the icon out of the menu bar.
pub(crate) struct Tray {
    mtm: MainThreadMarker,
    item: Retained<NSStatusItem>,
    summary: Retained<NSMenuItem>,
    pause: Retained<NSMenuItem>,
    /// Menu items do not keep their target alive.
    _choices: Retained<Choices>,
}

impl Tray {
    pub fn new(mtm: MainThreadMarker, shortcut: bool) -> Self {
        // SAFETY: NSObject's initializer.
        let choices: Retained<Choices> =
            unsafe { msg_send![super(Choices::alloc(mtm).set_ivars(())), init] };
        let entry = |label: &str, action: Option<Sel>| {
            // SAFETY: the actions are methods of `Choices` with an action's signature, and the
            // target outlives the items: both go away with this value.
            unsafe {
                let entry = NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(label),
                    action,
                    &NSString::from_str(""),
                );
                entry.setTarget(Some(&choices));
                entry
            }
        };
        let summary = entry("", None);
        summary.setEnabled(false);
        let pause = entry(pause_label(false), Some(pause_action(false)));
        let stop = if shortcut {
            format!("{STOP_LABEL} ({STOP_SHORTCUT})").replace("Alt", "Option")
        } else {
            STOP_LABEL.to_owned()
        };
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        menu.addItem(&summary);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&pause);
        menu.addItem(&entry(&stop, Some(sel!(stopAll:))));
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(VARIABLE_LENGTH);
        item.setMenu(Some(&menu));
        let tray = Self {
            mtm,
            item,
            summary,
            pause,
            _choices: choices,
        };
        tray.set(&Status::default());
        tray
    }

    pub fn set(&self, status: &Status) {
        let summary = NSString::from_str(&status.summary);
        self.summary.setTitle(&summary);
        self.pause
            .setTitle(&NSString::from_str(pause_label(status.paused)));
        // SAFETY: both actions are methods of `Choices`, the item's target, with an action's
        // signature.
        unsafe { self.pause.setAction(Some(pause_action(status.paused))) };
        let Some(button) = self.item.button(self.mtm) else {
            return;
        };
        button.setToolTip(Some(&summary));
        let picture = draw::status_icon(PIXELS, status.indicator, true);
        if let Some(picture) = picture.and_then(|picture| image(&picture, true)) {
            let size = CGSize::new(SIDE, SIDE);
            let picture = NSImage::initWithCGImage_size(NSImage::alloc(), &picture, size);
            // The menu bar colors it to suit its background.
            picture.setTemplate(true);
            picture.setAccessibilityDescription(Some(&summary));
            button.setImage(Some(&picture));
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}
