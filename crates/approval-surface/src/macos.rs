//! The card on macOS. Compiled and started in CI, but not yet used by a person at a real
//! Mac; `docs/approval-surface.md` has the steps for that.
//!
//! The card is a borderless, non-activating panel: it cannot become the key window, so the
//! keyboard stays with the program the person is using. It has no controls, so the
//! accessibility interface offers nothing to press.
//!
//! macOS records in each event which process posted it, and zero for hardware. Clicks another
//! program posted are rejected on that record. Apple does not document it as a protection, so
//! the surface reports [`ClickProof::Reported`].
//!
//! AppKit only works on the program's main thread; see [`with_desktop`].
use crate::{
    Appearance, CardContent, ClickProof, DesktopEvent, IconImage, Indicator, STOP_SHORTCUT,
    card::{Click, Point, Press},
    model::Model,
    text::Fonts,
    tray::Status,
    tray_macos::Tray,
};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained, runtime::AnyObject,
};
use objc2_app_kit::{
    NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType,
    NSColor, NSEvent, NSEventModifierFlags, NSEventType, NSPanel, NSScreen, NSStatusWindowLevel,
    NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CFData, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGEvent, CGEventField,
    CGEventSource, CGEventSourceStateID, CGEventType, CGImage, CGImageAlphaInfo,
};
use objc2_foundation::{NSObjectProtocol, NSProcessInfo, NSRect};
use objc2_quartz_core::CATransaction;
use semwright_types::{Error, Result};
use std::{
    cell::RefCell,
    ffi::c_void,
    sync::mpsc,
    time::{Duration, Instant},
};

type Events = Box<dyn Fn(DesktopEvent) + Send>;
type Job = Box<dyn FnOnce(&mut Ui) + Send>;

/// How often the system is asked when the person last used the keyboard or mouse.
const ACTIVITY_INTERVAL: Duration = Duration::from_millis(250);
/// Activity this soon after Semwright's own input is not taken for a person's.
const OWN_INPUT_WINDOW: Duration = Duration::from_millis(600);

/// The surface, used from any thread. The card itself lives on the main thread.
pub struct Desktop {
    shortcut: bool,
}

/// Run `body` on its own thread while this one, which must be the main thread, runs AppKit.
/// Returns what `body` returned. `body` gets an error instead of a surface when there is no
/// screen to show a card on.
pub fn with_desktop<T: Send + 'static>(
    events: impl Fn(DesktopEvent) + Send + 'static,
    body: impl FnOnce(Result<Desktop>) -> T + Send + 'static,
) -> std::thread::Result<T> {
    let started = start(Box::new(events));
    let shown = started.is_ok();
    let (done, finished) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        // Also when `body` panics, or the main thread would wait forever.
        struct End(mpsc::Sender<()>);
        impl Drop for End {
            fn drop(&mut self) {
                let _ = self.0.send(());
                DispatchQueue::main().exec_async(|| {
                    if let Some(mtm) = MainThreadMarker::new() {
                        end(mtm);
                    }
                });
            }
        }
        let _end = End(done);
        body(started)
    });
    if let (true, Some(mtm)) = (shown, MainThreadMarker::new()) {
        // A body that ended at once has already asked to stop, and `run` handles that first.
        NSApplication::sharedApplication(mtm).run();
        UI.with(|ui| ui.borrow_mut().take());
    }
    let _ = finished.recv();
    worker.join()
}

/// Leave AppKit's loop. It notices only after handling an event, so send it one.
fn end(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    app.stop(None);
    let nudge = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined,
        CGPoint::ZERO,
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        0,
        0,
        0,
    );
    if let Some(nudge) = nudge {
        app.postEvent_atStart(&nudge, true);
    }
}

fn start(events: Events) -> Result<Desktop> {
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| Error::unavailable("The approval card needs the main thread"))?;
    if NSScreen::screens(mtm).is_empty() {
        return Err(Error::unavailable(
            "The approval card needs a screen in this login session",
        ));
    }
    let model = Model::new(Fonts::new()?);
    let app = NSApplication::sharedApplication(mtm);
    // No Dock icon and no menu bar of its own.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let shortcut = register_stop_shortcut();
    let ui = Ui::new(mtm, events, model, Tray::new(mtm, shortcut));
    UI.with(|slot| *slot.borrow_mut() = Some(ui));
    watch_activity();
    Ok(Desktop { shortcut })
}

thread_local! {
    /// Only ever set on the main thread.
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Run `job` with the card. Nothing inside it may call back into AppKit in a way that sends
/// this view events; a job that finds the card busy is skipped.
pub(crate) fn with_ui(job: impl FnOnce(&mut Ui)) {
    UI.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut()
            && let Some(ui) = slot.as_mut()
        {
            job(ui);
        }
    });
}

impl Desktop {
    /// Whether the global stop shortcut was registered; another program may already own it.
    pub fn shortcut_registered(&self) -> bool {
        self.shortcut
    }

    /// What macOS lets the card prove about a click.
    pub fn click_proof(&self) -> ClickProof {
        ClickProof::Reported
    }

    pub fn reports_person_input(&self) -> bool {
        true
    }

    /// Whether the menu bar has the status icon, and with it the menu to pause and stop. macOS
    /// hides icons it has no room for, and does not say so.
    pub fn status_icon_placed(&self) -> bool {
        true
    }

    /// What the status icon says and shows.
    pub fn set_status(&self, summary: &str, indicator: Indicator, paused: bool) {
        let status = Status {
            summary: summary.to_owned(),
            indicator,
            paused,
        };
        self.send(Box::new(move |ui| ui.tray.set(&status)));
    }

    /// How the person presses the stop shortcut, or `None` when another program owns it.
    pub fn shortcut(&self) -> Option<String> {
        self.shortcut
            .then(|| STOP_SHORTCUT.replace("Alt", "Option"))
    }

    /// For the desktops that have to be asked. Here the shortcut is registered from the start.
    pub fn request_shortcut(&self) {}

    fn send(&self, job: Job) {
        DispatchQueue::main().exec_async(move || with_ui(job));
    }

    /// Show a card in the center of the screen, or where the person last dragged one,
    /// replacing any card shown. `waiting` is how many more questions are queued behind it.
    pub fn show_card(&self, id: u64, content: CardContent, waiting: usize) {
        self.send(Box::new(move |ui| {
            ui.model.show(id, content, waiting);
            ui.place();
        }));
    }

    /// The program's icon, once it has been read.
    pub fn set_icon(&self, id: u64, icon: IconImage) {
        self.send(Box::new(move |ui| {
            ui.model.set_icon(id, icon);
            ui.draw();
        }));
    }

    pub fn set_waiting(&self, id: u64, waiting: usize) {
        self.send(Box::new(move |ui| {
            ui.model.set_waiting(id, waiting);
            ui.draw();
        }));
    }

    /// Hide the card if it is still the one shown.
    pub fn hide_card(&self, id: u64) {
        self.send(Box::new(move |ui| {
            if ui.model.shows(id) {
                ui.model.hide();
                ui.panel.orderOut(None);
            }
        }));
    }

    /// Semwright is about to send keyboard or mouse input of its own, which right after this is
    /// not reported as a person's.
    pub fn own_input(&self) {
        self.send(Box::new(|ui| ui.own_input = Some(Instant::now())));
    }
}

pub(crate) struct Ui {
    mtm: MainThreadMarker,
    events: Events,
    model: Model,
    tray: Tray,
    panel: Retained<NSPanel>,
    view: Retained<CardView>,
    /// Pixels for each point, on the screen the card is on.
    scale: f64,
    /// The top-left corner where the person last dragged a card, with y going up.
    moved_to: Option<CGPoint>,
    own_input: Option<Instant>,
    /// Counts redraw timers, so only the newest one acts.
    timer: u64,
}

impl Ui {
    fn new(mtm: MainThreadMarker, events: Events, model: Model, tray: Tray) -> Self {
        let frame = CGRect::new(CGPoint::ZERO, CGSize::new(1.0, 1.0));
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: the panel is owned by a `Retained`, so closing must not release it as well.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setFloatingPanel(true);
        panel.setLevel(NSStatusWindowLevel);
        panel.setHidesOnDeactivate(false);
        panel.setBecomesKeyOnlyIfNeeded(true);
        panel.setHasShadow(true);
        panel.setAcceptsMouseMovedEvents(true);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        let view = CardView::new(mtm, frame);
        view.setWantsLayer(true);
        // Round, like the system's own dialogs. The shadow follows what is drawn.
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        if let Some(layer) = view.layer() {
            layer.setCornerRadius(10.0);
            layer.setMasksToBounds(true);
        }
        panel.setContentView(Some(&view));
        Self {
            mtm,
            events,
            model,
            tray,
            panel,
            view,
            scale: 1.0,
            moved_to: None,
            own_input: None,
            timer: 0,
        }
    }

    pub fn emit(&self, event: DesktopEvent) {
        (self.events)(event);
    }

    /// The screen that holds `corner`, or the one with the keyboard focus.
    fn screen(&self, corner: Option<CGPoint>) -> Option<Retained<NSScreen>> {
        let screens = NSScreen::screens(self.mtm);
        corner
            .and_then(|corner| screens.iter().find(|screen| holds(screen.frame(), corner)))
            .or_else(|| NSScreen::mainScreen(self.mtm))
            .or_else(|| screens.iter().next())
    }

    /// Lay the card out and show it: in the center of the screen, where the person last dragged
    /// a card, or where this one already is.
    fn place(&mut self) {
        let corner = self.moved_to.or_else(|| {
            self.model.visible().then(|| {
                let frame = self.panel.frame();
                CGPoint::new(frame.origin.x, frame.origin.y + frame.size.height)
            })
        });
        let Some(screen) = self.screen(corner) else {
            return;
        };
        self.scale = screen.backingScaleFactor().max(1.0);
        let work = screen.visibleFrame();
        let room = (
            (work.size.width * self.scale) as i32,
            (work.size.height * self.scale) as i32,
        );
        let Some(size) = self.model.arrange(self.scale as f32, room) else {
            return;
        };
        let size = CGSize::new(
            f64::from(size.0) / self.scale,
            f64::from(size.1) / self.scale,
        );
        let frame = placed(size, corner, work);
        self.panel.setFrame_display(frame, false);
        self.model.set_appearance(self.appearance());
        self.draw();
        // Shows the panel without making this program active.
        self.panel.orderFrontRegardless();
        CATransaction::flush();
        // The shadow follows the drawn corners, and the size may have changed.
        self.panel.invalidateShadow();
        // Events carry the same clock: the time since the computer started.
        let shown = uptime();
        if let Some(card) = &mut self.model.card {
            card.shown(shown);
        }
    }

    fn appearance(&self) -> Appearance {
        let app = NSApplication::sharedApplication(self.mtm);
        // SAFETY: a constant string AppKit defines.
        let dark = unsafe { NSAppearanceNameDarkAqua };
        if app.effectiveAppearance().name().isEqualToString(dark) {
            Appearance::Dark
        } else {
            Appearance::Light
        }
    }

    fn draw(&mut self) {
        if !self.model.visible() {
            return;
        }
        self.model.draw();
        if let (Some(frame), Some(layer)) = (&self.model.frame, self.view.layer())
            && let Some(image) = image(frame, false)
        {
            layer.setContentsScale(self.scale);
            let contents: &AnyObject = image.as_ref();
            // SAFETY: a CGImage is one of the types a layer accepts as its contents.
            unsafe { layer.setContents(Some(contents)) };
        }
        self.schedule();
    }

    /// Draw again when the buttons arm or the countdown moves.
    fn schedule(&mut self) {
        self.timer += 1;
        let timer = self.timer;
        if let Some(wait) = self.model.next_change() {
            after(wait, move || {
                with_ui(|ui| {
                    if ui.timer != timer {
                        return;
                    }
                    if ui.model.outdated() {
                        ui.draw();
                    } else {
                        ui.schedule();
                    }
                });
            });
        }
    }

    /// The pointer on the card, in its pixels.
    fn point(&self, event: &NSEvent) -> Point {
        let at = event.locationInWindow();
        let height = self.panel.frame().size.height;
        Point {
            x: (at.x * self.scale).floor() as i32,
            y: ((height - at.y) * self.scale).floor() as i32,
        }
    }

    fn click(&self, event: &NSEvent) -> Click {
        // Another window can cover the card; a click there is not a click on it.
        let on_top = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(
            NSEvent::mouseLocation(),
            0,
            self.mtm,
        ) == self.panel.windowNumber();
        Click {
            at: Duration::try_from_secs_f64(event.timestamp()).unwrap_or_default(),
            person: on_top && from_hardware(event),
            point: self.point(event),
        }
    }

    fn pressed(&mut self, event: &NSEvent) {
        let click = self.click(event);
        if let Some(card) = &mut self.model.card {
            card.press(click);
        }
        self.draw();
    }

    fn released(&mut self, event: &NSEvent) {
        let click = self.click(event);
        let Some(card) = &mut self.model.card else {
            return;
        };
        match card.release(click) {
            Some(Press::Button(button)) => {
                let card = card.id;
                (self.events)(DesktopEvent::Pressed { card, button });
            }
            // The buttons may move, so they wait again after this.
            Some(Press::Toggle) => {
                card.content.details_open = !card.content.details_open;
                self.place();
                return;
            }
            None => {}
        }
        self.draw();
    }

    fn dragged(&mut self) {
        let Some(grip) = self.model.card.as_ref().and_then(|card| card.grip) else {
            return;
        };
        let mouse = NSEvent::mouseLocation();
        let corner = CGPoint::new(
            mouse.x - f64::from(grip.x) / self.scale,
            mouse.y + f64::from(grip.y) / self.scale,
        );
        self.panel.setFrameTopLeftPoint(corner);
        self.moved_to = Some(corner);
    }

    fn hovered(&mut self, event: Option<&NSEvent>) {
        let point = event.map(|event| self.point(event));
        if self
            .model
            .card
            .as_mut()
            .is_some_and(|card| card.hover(point))
        {
            self.draw();
        }
    }

    fn scrolled(&mut self, event: &NSEvent) {
        let turn = event.scrollingDeltaY();
        let steps = if turn < 0.0 { 1 } else { -1 };
        if turn != 0.0
            && self
                .model
                .card
                .as_mut()
                .is_some_and(|card| card.scroll_by(steps))
        {
            self.draw();
        }
    }
}

fn holds(frame: NSRect, point: CGPoint) -> bool {
    point.x >= frame.origin.x
        && point.x < frame.origin.x + frame.size.width
        && point.y > frame.origin.y
        && point.y <= frame.origin.y + frame.size.height
}

/// Where a card of `size` goes in `work`, with y going up: its top-left corner at `corner`, or
/// centered, moved as needed to be inside. The top-left corner wins if it does not fit.
fn placed(size: CGSize, corner: Option<CGPoint>, work: NSRect) -> NSRect {
    let top = work.origin.y + work.size.height;
    let corner = corner.unwrap_or_else(|| {
        CGPoint::new(
            work.origin.x + ((work.size.width - size.width) / 2.0).round(),
            top - ((work.size.height - size.height) / 2.0).round(),
        )
    });
    let x = corner
        .x
        .min(work.origin.x + work.size.width - size.width)
        .max(work.origin.x);
    let y = corner.y.max(work.origin.y + size.height).min(top);
    CGRect::new(CGPoint::new(x, y - size.height), size)
}

fn uptime() -> Duration {
    Duration::try_from_secs_f64(NSProcessInfo::processInfo().systemUptime()).unwrap_or_default()
}

/// Whether macOS recorded the event as coming from an input device: no process posted it, and
/// it belongs to the hardware's own event state.
fn from_hardware(event: &NSEvent) -> bool {
    let Some(event) = event.CGEvent() else {
        return false;
    };
    let field = |field| CGEvent::integer_value_field(Some(&event), field);
    field(CGEventField::EventSourceUnixProcessID) == 0
        && field(CGEventField::EventSourceStateID)
            == i64::from(CGEventSourceStateID::HIDSystemState.0)
}

/// The picture as an image the system can show. `clear` keeps what is transparent in it.
pub(crate) fn image(frame: &tiny_skia::Pixmap, clear: bool) -> Option<CFRetained<CGImage>> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let data = CFData::from_bytes(frame.data());
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    let colors = CGColorSpace::new_device_rgb()?;
    let alpha = if clear {
        CGImageAlphaInfo::PremultipliedLast
    } else {
        CGImageAlphaInfo::NoneSkipLast
    };
    // SAFETY: the provider holds `height` rows of `width` RGBA pixels, and no decode array is
    // passed.
    unsafe {
        CGImage::new(
            width,
            height,
            8,
            32,
            width * 4,
            Some(&colors),
            CGBitmapInfo(alpha.0),
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

fn after(wait: Duration, job: impl FnOnce() + Send + 'static) {
    if let Ok(when) = DispatchTime::try_from(wait) {
        let _ = DispatchQueue::main().after(when, job);
    }
}

/// Report the person's keyboard and mouse use. macOS answers when the hardware last sent each
/// kind of event without any permission, and never says which key it was.
fn watch_activity() {
    with_ui(|ui| {
        let since = [
            CGEventType::KeyDown,
            CGEventType::LeftMouseDown,
            CGEventType::RightMouseDown,
            CGEventType::OtherMouseDown,
            CGEventType::ScrollWheel,
        ]
        .into_iter()
        .map(|kind| {
            CGEventSource::seconds_since_last_event_type(CGEventSourceStateID::HIDSystemState, kind)
        })
        .fold(f64::INFINITY, f64::min);
        let own = ui
            .own_input
            .is_some_and(|at| at.elapsed() < OWN_INPUT_WINDOW);
        let mouse = NSEvent::mouseLocation();
        let on_card = ui.model.visible() && holds(ui.panel.frame(), mouse);
        if since < ACTIVITY_INTERVAL.as_secs_f64() && !own && !on_card {
            (ui.events)(DesktopEvent::PersonInput);
        }
    });
    after(ACTIVITY_INTERVAL, watch_activity);
}

struct Tracking(RefCell<Option<Retained<NSTrackingArea>>>);

define_class!(
    // SAFETY: NSView has no subclassing requirements beyond running on the main thread, and
    // this class does not implement `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Tracking]
    struct CardView;

    // SAFETY: NSObjectProtocol has no requirements.
    unsafe impl NSObjectProtocol for CardView {}

    impl CardView {
        // SAFETY: each method has the signature AppKit declares for it.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            // The program is never active, so every click is a first one.
            true
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            with_ui(|ui| ui.pressed(event));
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            with_ui(|ui| ui.released(event));
        }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, _event: &NSEvent) {
            with_ui(|ui| ui.dragged());
        }
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            with_ui(|ui| ui.hovered(Some(event)));
        }
        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            with_ui(|ui| ui.hovered(None));
        }
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            with_ui(|ui| ui.scrolled(event));
        }
        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            // SAFETY: calls the method this one replaces.
            unsafe { msg_send![super(self), updateTrackingAreas] }
            self.track();
        }
    }
);

impl CardView {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Tracking(RefCell::new(None)));
        // SAFETY: NSView's designated initializer.
        unsafe { msg_send![super(view), initWithFrame: frame] }
    }

    /// Ask for mouse movement over the whole view, also while the program is not active.
    fn track(&self) {
        // SAFETY: the owner is this view, which removes the area before it goes away, and there
        // is no user info.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                self.bounds(),
                NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(self),
                None,
            )
        };
        if let Some(old) = self.ivars().0.borrow_mut().replace(area.clone()) {
            self.removeTrackingArea(&old);
        }
        self.addTrackingArea(&area);
    }
}

/// The system's hot key interface, which needs no permission. It belongs to Carbon, whose
/// event functions Apple still ships for 64-bit programs.
mod carbon {
    use std::ffi::c_void;

    #[repr(C)]
    pub struct EventTypeSpec {
        pub class: u32,
        pub kind: u32,
    }
    #[repr(C)]
    pub struct EventHotKeyId {
        pub signature: u32,
        pub id: u32,
    }
    pub type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        pub fn GetApplicationEventTarget() -> *mut c_void;
        pub fn InstallEventHandler(
            target: *mut c_void,
            handler: Handler,
            count: usize,
            types: *const EventTypeSpec,
            data: *mut c_void,
            installed: *mut *mut c_void,
        ) -> i32;
        pub fn RegisterEventHotKey(
            key: u32,
            modifiers: u32,
            id: EventHotKeyId,
            target: *mut c_void,
            options: u32,
            registered: *mut *mut c_void,
        ) -> i32;
    }
}

extern "C" fn stop_pressed(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
    with_ui(|ui| (ui.events)(DesktopEvent::Stop));
    0
}

/// Take Control+Option+Shift+S, the Mac's spelling of [`crate::STOP_SHORTCUT`]. It lasts as
/// long as the program.
fn register_stop_shortcut() -> bool {
    const KEYBOARD_CLASS: u32 = u32::from_be_bytes(*b"keyb");
    const HOT_KEY_PRESSED: u32 = 5;
    const KEY_S: u32 = 1;
    const SHIFT: u32 = 1 << 9;
    const OPTION: u32 = 1 << 11;
    const CONTROL: u32 = 1 << 12;
    let pressed = carbon::EventTypeSpec {
        class: KEYBOARD_CLASS,
        kind: HOT_KEY_PRESSED,
    };
    let id = carbon::EventHotKeyId {
        signature: u32::from_be_bytes(*b"SEMW"),
        id: 1,
    };
    let mut reference: *mut c_void = std::ptr::null_mut();
    // SAFETY: called on the main thread with one event type, a handler that lives as long as
    // the program, and valid places for the results.
    unsafe {
        let target = carbon::GetApplicationEventTarget();
        carbon::InstallEventHandler(
            target,
            stop_pressed,
            1,
            &pressed,
            std::ptr::null_mut(),
            &mut reference,
        ) == 0
            && carbon::RegisterEventHotKey(
                KEY_S,
                SHIFT | OPTION | CONTROL,
                id,
                target,
                0,
                &mut reference,
            ) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_stay_on_the_screen() {
        let work = CGRect::new(CGPoint::new(0.0, 80.0), CGSize::new(1440.0, 780.0));
        let size = CGSize::new(440.0, 300.0);
        let centered = placed(size, None, work);
        assert_eq!((centered.origin.x, centered.origin.y), (500.0, 320.0));
        for (corner, origin) in [
            ((100.0, 700.0), (100.0, 400.0)),
            ((-50.0, 2000.0), (0.0, 560.0)),
            ((1400.0, 90.0), (1000.0, 80.0)),
        ] {
            let kept = placed(size, Some(CGPoint::new(corner.0, corner.1)), work);
            assert_eq!((kept.origin.x, kept.origin.y), origin);
        }
    }

    #[test]
    fn a_picture_becomes_an_image_of_the_same_size() {
        let picture = tiny_skia::Pixmap::new(12, 7).unwrap();
        let image = image(&picture, false).unwrap();
        assert_eq!(CGImage::width(Some(&image)), 12);
        assert_eq!(CGImage::height(Some(&image)), 7);
    }
}
